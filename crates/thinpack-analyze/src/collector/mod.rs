//! Per-module AST and semantic extraction of specifiers, assets, static
//! directories, worker entries, and warnings.

mod assets;
mod ecosystem;
mod fs_probes;
mod require_calls;
mod workers;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use oxc_ast::ast::{
    Argument, ArrowFunctionExpression, AssignmentExpression, AssignmentOperator, AssignmentTarget,
    BindingPattern, CallExpression, ComputedMemberExpression, ConditionalExpression,
    ExportAllDeclaration, ExportFromDeclaration, Expression, FormalParameters, IdentifierReference,
    IfStatement, ImportDeclaration, ImportExpression, ImportMeta, LogicalExpression, NewExpression,
    ObjectExpression, ObjectProperty, Program, PropertyKey, StaticMemberExpression, StringLiteral,
    TryStatement, UnaryExpression, UnaryOperator, VariableDeclarator,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{IsGlobalReference, Semantic, SemanticBuilder, SymbolId};
use oxc_span::Span;
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{FileSystem, Format, Resolver};

use crate::cache::{ModuleCache, ModuleSyntax, ScratchAllocator};
use crate::{
    ParsedModule, Reach, Specifiers, StaticDir, Usage, WalkOutput, Warning, ast_util, cache,
    constants, discovery, encoding_labels, js_string, manifest, pkg_util, record_static_dir,
    require, semantic_util, static_path,
};

static MODULE_LOAD_MATCHER: LazyLock<AhoCorasick> = LazyLock::new(|| {
    AhoCorasick::new(["require", "import", "getBuiltinModule"])
        .expect("static module-load matcher builds")
});

static DISCOVERY_MATCHER: LazyLock<AhoCorasick> = LazyLock::new(|| {
    AhoCorasick::new([
        "commandDir",
        "require-directory",
        "node-gyp-build",
        "node-pre-gyp",
        "require-addon",
        "'bindings'",
        "\"bindings\"",
    ])
    .expect("static package-discovery matcher builds")
});

static ASSET_CALL_MATCHER: LazyLock<AhoCorasick> = LazyLock::new(|| {
    AhoCorasick::new(["readFile", "createReadStream", "readdir"])
        .expect("static asset-call matcher builds")
});

static CAPABILITY_GLOBAL_MATCHER: LazyLock<AhoCorasick> = LazyLock::new(|| {
    let patterns: Vec<&str> = thinpack_caps::MODULES
        .iter()
        .flat_map(|module| module.globals.iter().copied())
        .chain(["globalThis", "TextDecoder"])
        .collect();
    AhoCorasick::new(patterns).expect("static capability-global matcher builds")
});

static FULL_NODES_MATCHER: LazyLock<AhoCorasick> = LazyLock::new(|| {
    // BroadcastChannel, MessageChannel and MessagePort select worker_threads as globals.
    AhoCorasick::new([
        "worker_threads",
        "Worker",
        "BroadcastChannel",
        "MessageChannel",
        "MessagePort",
        "Function",
        "createRequire",
        ".resolve",
        "import.meta",
        "eval",
    ])
    .expect("static full-nodes matcher builds")
});

/// Per-pass shared lookup resources passed into single-module collection.
#[derive(Clone, Copy)]
pub(crate) struct CollectContext<'a> {
    pub(crate) fs: &'a dyn FileSystem,
    pub(crate) resolver: &'a Resolver<'a>,
    pub(crate) custom_conditions: &'a [String],
    pub(crate) modules: &'a ModuleCache,
    pub(crate) target: crate::TargetPlatform,
}

#[derive(Clone, Copy)]
struct CallTriggers {
    discovery: bool,
    assets: bool,
    module_paths: bool,
}

fn needs_specifier_collection(module_loads: bool, triggers: CallTriggers, source: &str) -> bool {
    module_loads
        || triggers.assets
        || triggers.module_paths
        || triggers.discovery
        || CAPABILITY_GLOBAL_MATCHER.is_match(source)
}

const fn has_ident_or_string_escape(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut index = 0;
    while index + 1 < bytes.len() {
        if bytes[index] == b'\\' {
            match bytes[index + 1] {
                b'u' | b'x' | b'\n' | b'\r' | b'0'..=b'7' => return true,
                // Skip escaped backslashes so `\\u` does not look like `\u`.
                b'\\' => index += 2,
                _ => index += 1,
            }
        } else {
            index += 1;
        }
    }
    false
}

#[expect(
    clippy::too_many_lines,
    reason = "collector setup assembles all lexical analysis tables in one place"
)]
pub(crate) fn collect_specifiers_isolated(
    (program, detected): ModuleSyntax<'_>,
    path: &Path,
    context: CollectContext<'_>,
    scratch: &ScratchAllocator,
    output: &mut WalkOutput,
) -> (ParsedModule, Option<FxHashSet<String>>) {
    let CollectContext {
        fs,
        resolver,
        custom_conditions,
        modules,
        target,
    } = context;
    let source = program.source_text;
    // Escaped identifiers and string literals can hide any of the trigger names.
    let escaped = has_ident_or_string_escape(source);
    let module_loads = escaped || MODULE_LOAD_MATCHER.is_match(source);
    let asset_calls = escaped || ASSET_CALL_MATCHER.is_match(source);
    let module_paths = escaped || source.contains("__dirname") || source.contains("import.meta");
    let discovery_calls = escaped || DISCOVERY_MATCHER.is_match(source);
    let call_triggers = CallTriggers {
        discovery: discovery_calls,
        assets: asset_calls,
        module_paths,
    };

    if !needs_specifier_collection(module_loads, call_triggers, source) {
        return (
            StaticSpecifiers::collect(&program, detected, path, resolver, &mut output.data_files),
            Some(FxHashSet::default()),
        );
    }

    let full_nodes =
        discovery_calls || needs_full_nodes(&program, escaped, asset_calls || module_paths);
    let builder = SemanticBuilder::new();
    let builder = if full_nodes {
        builder.with_build_nodes(true)
    } else {
        builder
    };
    let semantic = builder.build(&program).semantic;
    let require_exports = if full_nodes && (escaped || cache::may_export_require_wrapper(source)) {
        Some(require::exported_require_wrappers(&program, &semantic))
    } else {
        Some(FxHashSet::default())
    };
    let late_import_bindings =
        if full_nodes && module_loads && (escaped || source.contains("Function")) {
            require::late_import_bindings(&semantic)
        } else {
            FxHashMap::default()
        };
    let late_import_factories = late_import_bindings
        .values()
        .map(|late_import| late_import.span)
        .collect();
    let full_loads = full_nodes && module_loads;
    let (require_bindings, module_wrapper_requires, parameter_specifiers) = if full_loads {
        let loads = require::analyze_loads(&semantic);
        (
            loads.require_bindings,
            loads.module_wrapper_requires,
            loads.parameter_specifiers,
        )
    } else {
        (
            FxHashSet::default(),
            FxHashMap::default(),
            FxHashMap::default(),
        )
    };
    let lazy_require_bindings = if full_loads && (escaped || source.contains("import-lazy")) {
        require::lazy_require_bindings(&semantic)
    } else {
        FxHashSet::default()
    };
    let require_addon = discovery_calls
        && (escaped || source.contains("require-addon"))
        && discovery::assigns_require_addon(&semantic);
    let path_properties = if module_paths {
        let context = static_path::PathContext {
            resolver: Some(resolver),
            fs: Some(fs),
            module: Some(path),
            modules: Some(modules),
            scratch: Some(scratch),
            custom_conditions,
        };
        assets::collect_path_properties(
            &program,
            path.parent().unwrap_or_else(|| Path::new("/")),
            &semantic,
            context,
        )
    } else {
        FxHashMap::default()
    };
    let mut collector = SpecifierCollector {
        path,
        program: &program,
        specifiers: BTreeMap::new(),
        try_depth: 0,
        conditional_depth: 0,
        function_depth: 0,
        catch_depth: 0,
        semantic: &semantic,
        require_bindings,
        module_wrapper_requires,
        lazy_require_bindings,
        require_addon,
        named_imports: None,
        late_import_bindings,
        late_import_factories,
        manifest_bindings: FxHashMap::default(),
        importer_url_stable: Cell::new(
            (!module_loads || !source.contains("import")).then_some(true),
        ),
        full_nodes,
        module_loads: match (module_loads, full_nodes) {
            (false, _) => ModuleLoads::None,
            (true, false) => ModuleLoads::Literal,
            (true, true) => ModuleLoads::Full,
        },
        call_triggers,
        worker_threads: false,
        worker_candidates: FxHashMap::default(),
        parameter_specifiers,
        constants: None,
        constant_dependencies: None,
        path_properties,
        mutated_paths: FxHashSet::default(),
        mutated_symbols: FxHashSet::default(),
        pending_missing_assets: Vec::new(),
        pending_unrooted_assets: Vec::new(),
        modules,
        scratch,
        warnings: &mut output.warnings,
        missing_assets: &mut output.missing_assets,
        data_files: &mut output.data_files,
        global_modules: &mut output.global_modules,
        static_dirs: BTreeMap::new(),
        guarded_dirs: BTreeMap::new(),
        bin_selections: BTreeMap::new(),
        fs,
        resolver,
        custom_conditions,
        target,
    };
    collector.visit_program(&program);
    collector.finalize_asset_warnings();
    if full_nodes {
        collector.record_worker_modules(escaped);
    }
    (
        ParsedModule {
            specifiers: collector.specifiers,
            detected,
            static_dirs: collector.static_dirs,
            guarded_dirs: collector.guarded_dirs,
            bin_selections: collector.bin_selections,
        },
        require_exports,
    )
}

struct StaticSpecifiers<'s> {
    path: &'s Path,
    resolver: &'s Resolver<'s>,
    specifiers: Specifiers,
    data_files: &'s mut BTreeSet<PathBuf>,
}

impl<'s> StaticSpecifiers<'s> {
    fn collect(
        program: &Program<'_>,
        detected: Option<Format>,
        path: &'s Path,
        resolver: &'s Resolver<'s>,
        data_files: &'s mut BTreeSet<PathBuf>,
    ) -> ParsedModule {
        let mut collector = Self {
            path,
            resolver,
            specifiers: BTreeMap::new(),
            data_files,
        };
        collector.visit_program(program);
        ParsedModule {
            specifiers: collector.specifiers,
            detected,
            static_dirs: BTreeMap::new(),
            guarded_dirs: BTreeMap::new(),
            bin_selections: BTreeMap::new(),
        }
    }

    fn add(&mut self, literal: &StringLiteral<'_>) {
        self.specifiers.insert(
            (js_string(literal.value), true),
            Usage {
                optional: false,
                resolve_only: false,
                conditional: false,
                deferred: false,
            },
        );
    }
}

impl<'a> VisitJs<'a> for StaticSpecifiers<'_> {
    fn visit_import_declaration(&mut self, declaration: &ImportDeclaration<'a>) {
        self.add(&declaration.source);
        walk_js::walk_import_declaration(self, declaration);
    }

    fn visit_export_from_declaration(&mut self, declaration: &ExportFromDeclaration<'a>) {
        self.add(&declaration.source);
        walk_js::walk_export_from_declaration(self, declaration);
    }

    fn visit_export_all_declaration(&mut self, declaration: &ExportAllDeclaration<'a>) {
        self.add(&declaration.source);
        walk_js::walk_export_all_declaration(self, declaration);
    }

    fn visit_string_literal(&mut self, literal: &StringLiteral<'a>) {
        self.data_files.extend(assets::sibling_declaration(
            self.path,
            self.resolver,
            literal,
        ));
    }
}

fn needs_full_nodes(program: &Program<'_>, escaped: bool, asset_calls: bool) -> bool {
    if escaped
        || asset_calls
        || FULL_NODES_MATCHER.is_match(program.source_text)
        || program.source_text.contains("import-lazy")
    {
        return true;
    }
    let mut check = NodeRequirements::default();
    check.visit_program(program);
    check.full_nodes
}

fn literal_module_argument<'a, 'e>(argument: &'e Argument<'a>) -> Option<&'e StringLiteral<'a>> {
    match argument.as_expression()?.without_parentheses() {
        Expression::StringLiteral(literal) => Some(literal),
        _ => None,
    }
}

#[derive(Default)]
struct NodeRequirements {
    full_nodes: bool,
}

impl<'a> VisitJs<'a> for NodeRequirements {
    fn visit_expression(&mut self, expression: &Expression<'a>) {
        if !self.full_nodes {
            walk_js::walk_expression(self, expression);
        }
    }

    fn visit_import_declaration(&mut self, declaration: &ImportDeclaration<'a>) {
        self.full_nodes |= declaration.source.value.as_str() == Some("pino");
        walk_js::walk_import_declaration(self, declaration);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if require_calls::factory_relative_argument(call).is_some() {
            self.full_nodes = true;
            return;
        }
        if call
            .arguments
            .first()
            .and_then(literal_module_argument)
            .and_then(|literal| literal.value.as_str())
            == Some("pino")
        {
            self.full_nodes = true;
        }
        let callee = call.callee.without_parentheses();
        let name = match callee {
            Expression::Identifier(identifier) => identifier.name.as_str(),
            Expression::StaticMemberExpression(member) => member.property.name.as_str(),
            _ => "",
        };
        if matches!(name, "require" | "import" | "getBuiltinModule")
            && call
                .arguments
                .first()
                .is_some_and(|argument| literal_module_argument(argument).is_none())
        {
            self.full_nodes = true;
        } else if matches!(callee, Expression::Identifier(_))
            && matches!(name, "require" | "module")
        {
            self.visit_arguments(&call.arguments);
        } else {
            walk_js::walk_call_expression(self, call);
        }
    }

    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        self.full_nodes |= matches!(identifier.name.as_str(), "require" | "module");
    }

    fn visit_formal_parameters(&mut self, parameters: &FormalParameters<'a>) {
        if parameters.items.iter().any(|parameter| {
            matches!(
                &parameter.pattern,
                BindingPattern::BindingIdentifier(binding) if binding.name == "require"
            )
        }) {
            self.full_nodes = true;
            return;
        }
        walk_js::walk_formal_parameters(self, parameters);
    }

    fn visit_import_expression(&mut self, expression: &ImportExpression<'a>) {
        self.full_nodes |= !matches!(expression.source, Expression::StringLiteral(_));
        walk_js::walk_import_expression(self, expression);
    }

    fn visit_import_meta(&mut self, _meta: &ImportMeta) {
        self.full_nodes = true;
    }
}

/// A raw module path rendered as a resolver specifier. A drive-less absolute
/// path (`/app` on Windows) renders with backslashes but is still a POSIX payload
/// path, so keep the leading `/` the resolver's absolute check expects.
fn path_specifier(path: &Path) -> String {
    if path.has_root() && !path.is_absolute() {
        path.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    } else {
        path.to_string_lossy().into_owned()
    }
}

/// The global an expression names, either bare or through `globalThis`.
fn global_name<'a>(expression: &'a Expression<'_>) -> Option<&'a str> {
    match expression {
        Expression::Identifier(identifier) => Some(identifier.name.as_str()),
        Expression::StaticMemberExpression(member) => match &member.object {
            Expression::Identifier(object) if object.name == "globalThis" => {
                Some(member.property.name.as_str())
            }
            _ => None,
        },
        _ => None,
    }
}

fn text_decoder_global_name(name: &str) -> Option<&'static str> {
    match name {
        "TextDecoder" => Some("TextDecoder"),
        "TextDecoderStream" => Some("TextDecoderStream"),
        _ => None,
    }
}

fn text_decoder_callee(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> Option<&'static str> {
    match expression.without_parentheses() {
        Expression::Identifier(identifier)
            if identifier.is_global_reference(semantic.scoping()) =>
        {
            text_decoder_global_name(identifier.name.as_str())
        }
        Expression::StaticMemberExpression(member) => match member.object.without_parentheses() {
            Expression::Identifier(object)
                if object.name == "globalThis"
                    && object.is_global_reference(semantic.scoping()) =>
            {
                text_decoder_global_name(member.property.name.as_str())
            }
            _ => None,
        },
        _ => None,
    }
}

fn is_undefined_expr(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(identifier) => {
            identifier.name == "undefined" && identifier.is_global_reference(semantic.scoping())
        }
        Expression::UnaryExpression(unary) => unary.operator == UnaryOperator::Void,
        _ => false,
    }
}

enum ModuleLoads {
    None,
    Literal,
    Full,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent module edge properties"
)]
struct ModuleLoadTarget<'a> {
    name: &'a str,
    member: &'a str,
    is_import: bool,
    optional: bool,
    resolve_only: bool,
    package_local: bool,
}

impl<'a> ModuleLoadTarget<'a> {
    const fn require(name: &'a str) -> Self {
        Self {
            name,
            member: "",
            is_import: false,
            optional: false,
            resolve_only: false,
            package_local: true,
        }
    }
}

struct SpecifierCollector<'a, 's> {
    path: &'s Path,
    program: &'s Program<'a>,
    specifiers: Specifiers,
    try_depth: usize,
    conditional_depth: usize,
    function_depth: usize,
    catch_depth: usize,
    semantic: &'s Semantic<'a>,
    require_bindings: FxHashSet<SymbolId>,
    /// Dependency maps of browserify-style module wrappers, keyed by their
    /// local `require` parameter.
    module_wrapper_requires: FxHashMap<SymbolId, &'a ObjectExpression<'a>>,
    /// Bindings created by `require('import-lazy')(require)`.
    lazy_require_bindings: FxHashSet<SymbolId>,
    /// Whether this module installs `require.addon` from `require-addon`.
    require_addon: bool,
    named_imports: Option<FxHashMap<SymbolId, (&'a str, &'a str)>>,
    late_import_bindings: FxHashMap<SymbolId, require::LateImport>,
    /// The constructor expressions that belong to a stable late-import binding.
    late_import_factories: FxHashSet<Span>,
    /// Bindings assigned by `require.resolve`/`import.meta.resolve` to a literal
    /// package manifest.
    manifest_bindings: FxHashMap<SymbolId, FxHashSet<String>>,
    /// Lazily proven once per module: whether no `import.meta` use can change the
    /// module URL.
    importer_url_stable: Cell<Option<bool>>,
    /// Whether this collection pass built semantic nodes for the module.
    full_nodes: bool,
    module_loads: ModuleLoads,
    call_triggers: CallTriggers,
    /// Whether this module loads `worker_threads`; a computed `__dirname` path to
    /// an existing JavaScript file may then be the worker it starts.
    worker_threads: bool,
    worker_candidates: FxHashMap<PathBuf, bool>,
    /// Parameters of same-file functions and methods used as module specifiers,
    /// with the argument every direct call passes for them.
    parameter_specifiers: FxHashMap<SymbolId, require::ParameterArguments<'a>>,
    /// Literal properties of this module and its direct relative dependencies.
    constants: Option<constants::Constants>,
    constant_dependencies: Option<FxHashSet<PathBuf>>,
    /// Rooted paths assigned to static member properties such as
    /// `this.path_app = path.join(__dirname, '..')`.
    path_properties: FxHashMap<String, Vec<PathBuf>>,
    /// Paths written, created, or deleted by `fs` calls in this module.
    mutated_paths: FxHashSet<assets::MutatedPath>,
    /// Stable local bindings passed to mutating `fs` calls in this module.
    mutated_symbols: FxHashSet<SymbolId>,
    pending_missing_assets: Vec<assets::MissingAsset>,
    pending_unrooted_assets: Vec<assets::UnrootedAsset>,
    modules: &'s ModuleCache,
    scratch: &'s ScratchAllocator,
    warnings: &'s mut Vec<Warning>,
    missing_assets: &'s mut Vec<(PathBuf, PathBuf)>,
    data_files: &'s mut BTreeSet<PathBuf>,
    global_modules: &'s mut BTreeSet<String>,
    static_dirs: BTreeMap<PathBuf, StaticDir>,
    guarded_dirs: BTreeMap<PathBuf, StaticDir>,
    bin_selections: BTreeMap<String, BTreeSet<String>>,
    fs: &'s dyn FileSystem,
    resolver: &'s Resolver<'s>,
    custom_conditions: &'s [String],
    target: crate::TargetPlatform,
}

impl SpecifierCollector<'_, '_> {
    fn path_context(&self) -> static_path::PathContext<'_> {
        static_path::PathContext {
            resolver: Some(self.resolver),
            fs: Some(self.fs),
            module: Some(self.path),
            modules: Some(self.modules),
            scratch: Some(self.scratch),
            custom_conditions: self.custom_conditions,
        }
    }

    fn add_specifier(&mut self, specifier: String, is_import: bool) {
        self.add(specifier, is_import, self.try_depth > 0, false);
    }

    fn record_platform_optional_packages(&mut self) -> Vec<String> {
        let Some(root) = pkg_util::module_package_root(self.path, self.resolver) else {
            return Vec::new();
        };
        let manifest_path = root.join("package.json");
        let Ok(Some(bytes)) = self.resolver.manifest_bytes(&manifest_path) else {
            return Vec::new();
        };
        let Some(parsed) = manifest::parse(&bytes) else {
            return Vec::new();
        };
        let mut included = Vec::new();
        for name in parsed.optional_dependencies {
            if !manifest::optional_dependency_matches_target(&name, self.target) {
                continue;
            }
            let Some(package_root) =
                pkg_util::resolve_package_root(&name, self.path, self.resolver)
            else {
                continue;
            };
            if let Ok(Some(dep_bytes)) = self
                .resolver
                .manifest_bytes(&package_root.join("package.json"))
                && !manifest::matches_target_bytes(&dep_bytes, self.target)
            {
                continue;
            }
            record_static_dir(
                &mut self.guarded_dirs,
                package_root,
                StaticDir::runtime_package(),
            );
            included.push(name);
        }
        included
    }

    fn record_package_fallback(&mut self) -> Option<PathBuf> {
        let root = pkg_util::package_fallback_root(self.path, self.resolver)?;
        // Fallback files are included for completeness, not because this
        // package definitely loads them. Treat their dependency graph as
        // optional so a dead file in a third-party package cannot fail packing.
        record_static_dir(
            &mut self.guarded_dirs,
            root.clone(),
            StaticDir::runtime_package(),
        );
        Some(root)
    }

    /// Warn about a computed load the analyzer cannot follow. Inside an installed
    /// dependency package, include that package's shipped runtime files so default
    /// packing stays complete without explicit include roots.
    fn warn_unanalyzed_load(
        &mut self,
        summary: String,
        hint: crate::WarningHint,
        strict: bool,
        package_local: bool,
    ) {
        let fallback = package_local
            .then(|| self.record_package_fallback())
            .flatten();
        let warning = match fallback {
            Some(root) => Warning::new(
                format!(
                    "{summary}; including the runtime files of package {} automatically",
                    root.display()
                ),
                strict,
            ),
            None => Warning::with_hint(summary, strict, hint),
        };
        self.warnings.push(warning);
    }

    fn add(&mut self, specifier: String, is_import: bool, optional: bool, resolve_only: bool) {
        if matches!(specifier.as_str(), "worker_threads" | "node:worker_threads") {
            self.worker_threads = true;
        }
        let conditional = self.conditional_depth > 0;
        let deferred = self.function_depth > 0 || self.catch_depth > 0;
        self.specifiers
            .entry((specifier, is_import))
            .and_modify(|existing| {
                // A load in any reference makes the file a module; an unguarded
                // reference makes the edge required.
                existing.optional &= optional;
                existing.resolve_only &= resolve_only;
                existing.conditional &= conditional;
                existing.deferred &= deferred;
            })
            .or_insert(Usage {
                optional,
                resolve_only,
                conditional,
                deferred,
            });
    }

    fn add_builtins(&mut self, builtins: &[&str]) {
        for builtin in builtins {
            self.add_specifier((*builtin).to_owned(), false);
        }
    }

    /// A static reference to a global selects the capability that owns it, so the
    /// whole shared closure follows the reference instead of a local call name.
    fn add_global(&mut self, name: &str) {
        if let Some(module) = thinpack_caps::module_for_global(name) {
            self.global_modules.insert(module.name.to_owned());
            self.add_builtins(module.builtins);
        }
    }

    fn add_global_reference(&mut self, identifier: &IdentifierReference<'_>) {
        if identifier.name == "stripTypeScriptTypes" {
            self.select_ts_strip();
        }
        if identifier.is_global_reference(self.semantic.scoping()) {
            let name = identifier.name.as_str();
            if text_decoder_global_name(name).is_some() {
                self.select_encoding();
            }
            self.add_global(name);
        }
    }

    fn select_ts_strip(&mut self) {
        self.global_modules.insert("ts_strip".to_owned());
    }

    fn select_encoding(&mut self) {
        self.global_modules.insert("encoding".to_owned());
    }

    fn is_builtin_text_decoder_call(&self, expression: &NewExpression<'_>) -> bool {
        let Some(first) = expression.arguments.first() else {
            return true;
        };
        let Some(arg) = first.as_expression() else {
            return false;
        };
        if is_undefined_expr(arg, self.semantic) {
            return true;
        }
        let label = if self.full_nodes {
            semantic_util::static_string(arg, self.semantic)
        } else {
            ast_util::literal_string(arg).map(str::to_owned)
        };
        label.is_some_and(|label| encoding_labels::is_builtin_text_encoding(&label))
    }
}

impl<'a> VisitJs<'a> for SpecifierCollector<'a, '_> {
    fn visit_import_declaration(&mut self, declaration: &ImportDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        if declaration.specifiers.as_ref().is_some_and(|specifiers| {
            specifiers.iter().any(|specifier| {
                matches!(
                    specifier,
                    oxc_ast::ast::ImportDeclarationSpecifier::ImportSpecifier(specifier)
                        if specifier.imported.name() == "stripTypeScriptTypes"
                )
            })
        }) {
            self.select_ts_strip();
        }
        walk_js::walk_import_declaration(self, declaration);
    }

    fn visit_export_from_declaration(&mut self, declaration: &ExportFromDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        walk_js::walk_export_from_declaration(self, declaration);
    }

    fn visit_export_all_declaration(&mut self, declaration: &ExportAllDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        walk_js::walk_export_all_declaration(self, declaration);
    }

    fn visit_import_expression(&mut self, expression: &ImportExpression<'a>) {
        let source = &expression.source;
        if let Expression::StringLiteral(literal) = source {
            self.add_specifier(js_string(literal.value), true);
        } else {
            self.record_bin_selection(source);
            let optional = self.try_depth > 0;
            let mut complete = require::specifiers(source, self.semantic, |specifier| {
                self.add(specifier, true, optional, false);
            }) || self.add_constant_module_path(source, true, optional, false);
            if !complete {
                complete =
                    self.add_constant_specifiers(source, true, optional, false, &mut Vec::new());
            }
            let reach = if optional {
                Reach::Optional
            } else {
                Reach::Required
            };
            let static_module_dir = self.add_static_module_dir(source, reach);
            let parameter =
                !complete && self.add_parameter_specifiers(Some(source), true, optional, false);
            if !complete && !static_module_dir && !parameter {
                self.warn_unanalyzed_load(
                    format!(
                        "{}: `import(...)` with a non-literal argument cannot be analyzed",
                        self.path.display()
                    ),
                    crate::WarningHint::IncludeDynamicFiles,
                    true,
                    require::is_package_local_target(source, self.semantic),
                );
            }
        }
        walk_js::walk_import_expression(self, expression);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if self.call_triggers.assets {
            self.record_mutated_fs_path(call);
            self.static_asset(call);
            self.static_directory(call);
        }
        if self.call_triggers.module_paths {
            self.static_argument_assets(call);
            self.static_file_url_asset(call);
            self.record_fs_probe(call);
        }
        if self.call_triggers.discovery {
            self.record_discovery_call(call);
        }
        self.imported_require_builtin(call);
        match self.module_loads {
            ModuleLoads::None => {}
            ModuleLoads::Literal => self.literal_require_call(call),
            ModuleLoads::Full => {
                self.dynamic_function(call.span, &call.callee, &call.arguments);
                self.late_import_call(call);
                self.lazy_require_call(call);
                self.require_call(call);
                self.record_pino_transport(call);
                self.record_factory_relative_path(call);
            }
        }
        walk_js::walk_call_expression(self, call);
    }

    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        self.add_global_reference(identifier);
        walk_js::walk_identifier_reference(self, identifier);
    }

    fn visit_string_literal(&mut self, literal: &StringLiteral<'a>) {
        self.data_files.extend(assets::sibling_declaration(
            self.path,
            self.resolver,
            literal,
        ));
        walk_js::walk_string_literal(self, literal);
    }

    fn visit_static_member_expression(&mut self, member: &StaticMemberExpression<'a>) {
        if member.property.name == "stripTypeScriptTypes" {
            self.select_ts_strip();
        }
        if let Expression::Identifier(object) = &member.object
            && object.name == "globalThis"
            && object.is_global_reference(self.semantic.scoping())
        {
            let name = member.property.name.as_str();
            if text_decoder_global_name(name).is_some() {
                self.select_encoding();
            }
            self.add_global(name);
        }
        if self.full_nodes
            && let Expression::StaticMemberExpression(bin) = member.object.without_parentheses()
            && bin.property.name == "bin"
        {
            self.record_bin_read(&bin.object, member.property.name.as_str());
        }
        walk_js::walk_static_member_expression(self, member);
    }

    fn visit_computed_member_expression(&mut self, member: &ComputedMemberExpression<'a>) {
        if self.full_nodes
            && let Expression::StaticMemberExpression(bin) = member.object.without_parentheses()
            && bin.property.name == "bin"
            && let Some(name) = semantic_util::static_string(&member.expression, self.semantic)
        {
            self.record_bin_read(&bin.object, &name);
        }
        walk_js::walk_computed_member_expression(self, member);
    }

    fn visit_binding_property(&mut self, property: &oxc_ast::ast::BindingProperty<'a>) {
        if ast_util::property_key(&property.key) == Some("stripTypeScriptTypes") {
            self.select_ts_strip();
        }
        walk_js::walk_binding_property(self, property);
    }

    fn visit_assignment_expression(&mut self, assignment: &AssignmentExpression<'a>) {
        self.record_package_root(&assignment.right);
        if self.full_nodes
            && assignment.operator == AssignmentOperator::Assign
            && let AssignmentTarget::AssignmentTargetIdentifier(identifier) = &assignment.left
            && let Some(symbol) =
                semantic_util::referenced_symbol(identifier, self.semantic.scoping())
            && let Some(specifiers) = self.manifest_specifiers(&assignment.right)
        {
            self.manifest_bindings
                .entry(symbol)
                .or_default()
                .extend(specifiers);
        }
        if self.call_triggers.module_paths && assignment.operator == AssignmentOperator::Assign {
            if assignment.left.as_member_expression().is_some() {
                self.record_module_url_asset(&assignment.right);
            }
            self.record_static_value_file(&assignment.right);
        }
        walk_js::walk_assignment_expression(self, assignment);
    }

    fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
        if let Some(Expression::Identifier(init)) = declarator.init.as_ref()
            && init.name == "globalThis"
            && init.is_global_reference(self.semantic.scoping())
            && let BindingPattern::ObjectPattern(pattern) = &declarator.id
        {
            for property in &pattern.properties {
                if let PropertyKey::StaticIdentifier(key) = &property.key {
                    let name = key.name.as_str();
                    if text_decoder_global_name(name).is_some() {
                        self.select_encoding();
                    }
                    self.add_global(name);
                }
            }
        }
        if self.full_nodes
            && let Some(symbol) = declarator
                .id
                .get_binding_identifier()
                .and_then(|identifier| identifier.symbol_id.get())
            && let Some(init) = declarator.init.as_ref()
            && let Some(specifiers) = self.manifest_specifiers(init)
        {
            self.manifest_bindings
                .entry(symbol)
                .or_default()
                .extend(specifiers);
        }
        if self.call_triggers.module_paths
            && let Some(symbol) = declarator
                .id
                .get_binding_identifier()
                .and_then(|identifier| identifier.symbol_id.get())
            && let Some(init) = semantic_util::initializer(symbol, self.semantic)
        {
            self.record_module_url_asset(init);
            if !semantic_util::is_exported(symbol, self.semantic) {
                self.record_static_value_file(init);
            }
        }
        walk_js::walk_variable_declarator(self, declarator);
    }

    fn visit_object_property(&mut self, property: &ObjectProperty<'a>) {
        if self.call_triggers.module_paths {
            self.record_module_url_asset(&property.value);
        }
        walk_js::walk_object_property(self, property);
    }

    fn visit_function_body(&mut self, body: &oxc_ast::ast::FunctionBody<'a>) {
        self.function_depth += 1;
        walk_js::walk_function_body(self, body);
        self.function_depth -= 1;
    }

    fn visit_arrow_function_expression(&mut self, function: &ArrowFunctionExpression<'a>) {
        self.function_depth += 1;
        walk_js::walk_arrow_function_expression(self, function);
        self.function_depth -= 1;
    }

    fn visit_catch_clause(&mut self, clause: &oxc_ast::ast::CatchClause<'a>) {
        self.catch_depth += 1;
        walk_js::walk_catch_clause(self, clause);
        self.catch_depth -= 1;
    }

    fn visit_try_statement(&mut self, statement: &TryStatement<'a>) {
        // Only the `try` block is guarded: a throw from the handler or the finalizer
        // is not caught by this statement.
        self.try_depth += 1;
        self.visit_block_statement(&statement.block);
        self.try_depth -= 1;
        if let Some(handler) = &statement.handler {
            self.visit_catch_clause(handler);
        }
        if let Some(finalizer) = &statement.finalizer {
            self.visit_block_statement(finalizer);
        }
    }

    fn visit_if_statement(&mut self, statement: &IfStatement<'a>) {
        // The test always runs; only the selected branch is conditional.
        self.visit_expression(&statement.test);
        self.conditional_depth += 1;
        self.visit_statement(&statement.consequent);
        if let Some(alternate) = &statement.alternate {
            self.visit_statement(alternate);
        }
        self.conditional_depth -= 1;
    }

    fn visit_conditional_expression(&mut self, expression: &ConditionalExpression<'a>) {
        self.visit_expression(&expression.test);
        self.conditional_depth += 1;
        self.visit_expression(&expression.consequent);
        self.visit_expression(&expression.alternate);
        self.conditional_depth -= 1;
    }

    fn visit_logical_expression(&mut self, expression: &LogicalExpression<'a>) {
        self.visit_expression(&expression.left);
        self.conditional_depth += 1;
        self.visit_expression(&expression.right);
        self.conditional_depth -= 1;
    }

    fn visit_unary_expression(&mut self, expression: &UnaryExpression<'a>) {
        if expression.operator == UnaryOperator::Typeof
            && let Some(name) = text_decoder_callee(&expression.argument, self.semantic)
        {
            self.add_global(name);
            return;
        }
        walk_js::walk_unary_expression(self, expression);
    }

    fn visit_new_expression(&mut self, expression: &NewExpression<'a>) {
        if let Some(name) = text_decoder_callee(&expression.callee, self.semantic) {
            self.add_global(name);
            if !self.is_builtin_text_decoder_call(expression) {
                self.select_encoding();
            }
            self.visit_arguments(&expression.arguments);
            return;
        }
        if matches!(self.module_loads, ModuleLoads::Full) {
            self.dynamic_function(expression.span, &expression.callee, &expression.arguments);
        }
        walk_js::walk_new_expression(self, expression);
    }
}
