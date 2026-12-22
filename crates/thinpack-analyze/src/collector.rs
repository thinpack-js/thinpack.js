//! Per-module AST and semantic extraction of specifiers, assets, static
//! directories, worker entries, and warnings.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, ArrowFunctionExpression, AssignmentExpression, AssignmentOperator, AssignmentTarget,
    BindingPattern, CallExpression, ComputedMemberExpression, ConditionalExpression,
    ExportAllDeclaration, ExportFromDeclaration, Expression, ForOfStatement, ForStatementLeft,
    FormalParameters, IdentifierReference, IfStatement, ImportDeclaration, ImportExpression,
    ImportMeta, LogicalExpression, NewExpression, ObjectExpression, ObjectProperty,
    ObjectPropertyKind, Program, PropertyKey, StaticMemberExpression, StringLiteral, TryStatement,
    UnaryExpression, UnaryOperator, VariableDeclarator,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{IsGlobalReference, NodeId, ScopeId, Semantic, SemanticBuilder, SymbolId};
use oxc_span::{GetSpan, Span};
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{Conditions, FileSystem, Format, Resolver};

use crate::cache::{ModuleCache, ModuleSyntax, ScratchAllocator};
use crate::{
    ParsedModule, Reach, Specifiers, StaticDir, Usage, WalkOutput, Warning, ast_util, cache,
    constants, discovery, encoding_labels, js_string, manifest, pkg_util, prebuild,
    record_static_dir, require, semantic_util, static_path, worker,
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
        collect_path_properties(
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
        modules,
        scratch,
        warnings: &mut output.warnings,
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
        self.data_files
            .extend(sibling_declaration(self.path, self.resolver, literal));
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

/// `require("wrapper")("../lib/cli.js", ...)` calls a factory with a relative
/// module path. CLI wrappers such as `standard` pass their real entry to a
/// version guard this way, so the wrapper cannot see the imported file itself.
fn factory_relative_argument<'a>(call: &'a CallExpression<'a>) -> Option<&'a StringLiteral<'a>> {
    let Expression::CallExpression(require_call) = call.callee.without_parentheses() else {
        return None;
    };
    let Expression::Identifier(identifier) = require_call.callee.without_parentheses() else {
        return None;
    };
    if identifier.name != "require" {
        return None;
    }
    let module_argument = require_call
        .arguments
        .first()?
        .as_expression()?
        .without_parentheses();
    if !matches!(module_argument, Expression::StringLiteral(_)) {
        return None;
    }
    let Expression::StringLiteral(literal) = call
        .arguments
        .first()?
        .as_expression()?
        .without_parentheses()
    else {
        return None;
    };
    let specifier = literal.value.as_str()?;
    (specifier.starts_with("./") || specifier.starts_with("../")).then_some(literal)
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
        if factory_relative_argument(call).is_some() {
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

/// The path expression a module load names, unwrapping `pathToFileURL(...)`.
fn module_target<'a>(expression: &'a Expression<'a>) -> &'a Expression<'a> {
    let Expression::CallExpression(call) = expression.without_parentheses() else {
        return expression;
    };
    let is_path_to_file_url = matches!(
        ast_util::call_callee(&call.callee),
        Expression::Identifier(identifier) if identifier.name == "pathToFileURL"
    ) || matches!(
        ast_util::call_callee(&call.callee),
        Expression::StaticMemberExpression(member) if member.property.name == "pathToFileURL"
    );
    if is_path_to_file_url
        && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
    {
        return argument.without_parentheses();
    }
    expression
}

/// The package directory a `bindings` call resolves from: the first ancestor
/// of the calling file with a `package.json` or `node_modules` entry, matching
/// the package's `getRoot` walk.
fn bindings_package_root(file: &Path, resolver: &Resolver<'_>) -> Option<PathBuf> {
    let mut directory = file.parent()?;
    loop {
        if resolver.is_file(&directory.join("package.json"))
            || resolver.is_dir(&directory.join("node_modules"))
        {
            return Some(directory.to_path_buf());
        }
        let parent = directory.parent()?;
        if parent == directory {
            return None;
        }
        directory = parent;
    }
}

/// The package directory a `require-addon` call resolves a relative specifier
/// from, given the `parentURL` file path it passes.
fn require_addon_directory(specifier: &str, parent: &Path) -> Option<PathBuf> {
    let directory = parent.parent()?;
    let relative = specifier.trim_end_matches('/');
    if !matches!(relative, "." | "..")
        && !relative.starts_with("./")
        && !relative.starts_with("../")
    {
        return None;
    }
    if relative.contains(['\\', '%', '?', '#']) {
        return None;
    }
    Some(thinpack_resolve::normalize(&directory.join(relative)))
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

#[derive(Default)]
struct DirectoryOptions {
    recurse: Option<bool>,
    extensions: Option<Vec<String>>,
}

fn directory_options(expression: Option<&Expression<'_>>) -> DirectoryOptions {
    let Some(Expression::ObjectExpression(object)) =
        expression.map(Expression::without_parentheses)
    else {
        return DirectoryOptions::default();
    };
    let mut options = DirectoryOptions::default();
    for entry in &object.properties {
        let ObjectPropertyKind::ObjectProperty(property) = entry else {
            continue;
        };
        if property.key.is_computed() {
            continue;
        }
        let Some(key) = ast_util::property_key(&property.key) else {
            continue;
        };
        match key {
            "recurse" => {
                if let Expression::BooleanLiteral(literal) = property.value.without_parentheses() {
                    options.recurse = Some(literal.value);
                }
            }
            "extensions" => {
                options.extensions = string_array(&property.value).map(|extensions| {
                    extensions
                        .into_iter()
                        .filter_map(|extension| {
                            let extension = extension
                                .strip_prefix('.')
                                .unwrap_or(&extension)
                                .to_ascii_lowercase();
                            matches!(
                                extension.as_str(),
                                "js" | "cjs" | "mjs" | "json" | "ts" | "cts" | "mts" | "tsx"
                            )
                            .then_some(extension)
                        })
                        .collect()
                });
            }
            _ => {}
        }
    }
    options
}

fn string_array(expression: &Expression<'_>) -> Option<Vec<String>> {
    let Expression::ArrayExpression(array) = expression.without_parentheses() else {
        return None;
    };
    array
        .elements
        .iter()
        .map(|element| {
            let Expression::StringLiteral(literal) = element.as_expression()?.without_parentheses()
            else {
                return None;
            };
            literal.value.as_str().map(str::to_owned)
        })
        .collect()
}

fn path_matches_extensions(path: &Path, extensions: &[String]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extensions
                .iter()
                .any(|candidate| candidate.eq_ignore_ascii_case(extension))
        })
}

/// Whether `call` reads an asset through `readFile`, `readFileSync`, or
/// `createReadStream` on any receiver. Direct reads keep their long-standing
/// receiver-independent behavior; only inference needs a proven `fs` binding.
fn is_direct_asset_read(call: &CallExpression<'_>) -> bool {
    let Some(member) = call.callee.as_member_expression() else {
        return false;
    };
    matches!(
        member
            .static_property_name()
            .and_then(oxc_str::JSStr::as_str),
        Some("readFile" | "readFileSync" | "createReadStream")
    )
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

fn collect_path_properties(
    program: &Program<'_>,
    base: &Path,
    semantic: &Semantic<'_>,
    context: static_path::PathContext<'_>,
) -> FxHashMap<String, Vec<PathBuf>> {
    struct Collector<'a, 's> {
        base: &'s Path,
        semantic: &'s Semantic<'a>,
        context: static_path::PathContext<'s>,
        values: BTreeMap<String, BTreeSet<PathBuf>>,
    }
    impl<'a> VisitJs<'a> for Collector<'a, '_> {
        fn visit_assignment_expression(&mut self, assignment: &AssignmentExpression<'a>) {
            if let AssignmentTarget::StaticMemberExpression(member) = &assignment.left
                && let Some(path) = static_path::evaluate_rooted(
                    &assignment.right,
                    self.base,
                    self.semantic,
                    self.context,
                )
            {
                self.values
                    .entry(member.property.name.to_string())
                    .or_default()
                    .insert(path);
            }
            walk_js::walk_assignment_expression(self, assignment);
        }

        fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
            if let Some(binding) = declarator.id.get_binding_identifier()
                && let Some(symbol) = binding.symbol_id.get()
                && let Some(init) = semantic_util::initializer(symbol, self.semantic)
                && let Some(path) =
                    static_path::evaluate_rooted(init, self.base, self.semantic, self.context)
            {
                self.values
                    .entry(binding.name.to_string())
                    .or_default()
                    .insert(path);
            }
            walk_js::walk_variable_declarator(self, declarator);
        }
    }
    let mut collector = Collector {
        base,
        semantic,
        context,
        values: BTreeMap::new(),
    };
    collector.visit_program(program);
    collector
        .values
        .into_iter()
        .map(|(property, paths)| (property, paths.into_iter().collect()))
        .collect()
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

/// Whether the call itself only combines path components. Its arguments are
/// inputs to a path expression, not paths handed to another function.
fn is_path_composition(call: &CallExpression<'_>) -> bool {
    let callee = match ast_util::call_callee(&call.callee) {
        Expression::Identifier(identifier) => identifier.name.as_str(),
        Expression::StaticMemberExpression(member) => member.property.name.as_str(),
        _ => return false,
    };
    matches!(callee, "join" | "resolve" | "dirname")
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
    modules: &'s ModuleCache,
    scratch: &'s ScratchAllocator,
    warnings: &'s mut Vec<Warning>,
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

impl<'a> SpecifierCollector<'a, '_> {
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

    /// The installed package root of this module when it lives under `node_modules`.
    fn package_fallback_root(&self) -> Option<PathBuf> {
        pkg_util::package_fallback_root(self.path, self.resolver)
    }

    /// The package root containing this module, including an application
    /// package outside `node_modules`.
    fn module_package_root(&self) -> Option<PathBuf> {
        pkg_util::module_package_root(self.path, self.resolver)
    }

    fn package_boundary(&self) -> PathBuf {
        pkg_util::package_boundary(self.path, self.resolver)
    }

    fn resolve_package_root(&self, name: &str) -> Option<PathBuf> {
        pkg_util::resolve_package_root(name, self.path, self.resolver)
    }

    fn record_platform_optional_packages(&mut self) -> Vec<String> {
        let Some(root) = self.module_package_root() else {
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
            let Some(package_root) = self.resolve_package_root(&name) else {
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
        let root = self.package_fallback_root()?;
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
    /// packing stays complete without `--include`.
    fn warn_unanalyzed_load(
        &mut self,
        summary: &str,
        hint: &str,
        strict: bool,
        package_local: bool,
    ) {
        let fallback = package_local
            .then(|| self.record_package_fallback())
            .flatten();
        let message = fallback.map_or_else(
            || format!("{summary}; {hint}"),
            |root| {
                format!(
                    "{summary}; including the runtime files of package {} automatically",
                    root.display()
                )
            },
        );
        self.warnings.push(Warning { message, strict });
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

    fn is_require_binding(&self, identifier: &IdentifierReference<'_>) -> bool {
        require::is_require_binding(identifier, self.semantic.scoping(), &self.require_bindings)
    }

    fn imported_require_builtin(&mut self, call: &CallExpression<'_>) {
        let builtin = if self.full_nodes {
            let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
                return;
            };
            semantic_util::static_string(argument, self.semantic)
        } else {
            call.arguments
                .first()
                .and_then(literal_module_argument)
                .and_then(|literal| literal.value.as_str().map(str::to_owned))
        };
        let Some(builtin) = builtin else {
            return;
        };
        let builtin = builtin.as_str();
        if thinpack_caps::module_for_specifier(builtin).is_none() {
            return;
        }
        let Some(identifier) = call.callee.without_parentheses().get_identifier_reference() else {
            return;
        };
        let Some(symbol) = semantic_util::referenced_symbol(identifier, self.semantic.scoping())
        else {
            return;
        };
        let Some(&(specifier, name)) = self
            .named_imports
            .get_or_insert_with(|| ast_util::named_imports(self.program))
            .get(&symbol)
        else {
            return;
        };
        let Some(producer) = constants::dependency_file(specifier, self.path, self.resolver) else {
            return;
        };
        if self.modules.exports_require_wrapper(
            &producer,
            name,
            self.fs,
            self.resolver,
            self.scratch,
        ) {
            self.add_specifier(builtin.to_owned(), false);
        }
    }

    fn literal_require_call(&mut self, call: &CallExpression<'_>) {
        let Some(literal) = call.arguments.first().and_then(literal_module_argument) else {
            return;
        };
        match call.callee.without_parentheses() {
            Expression::Identifier(identifier) if self.is_require_binding(identifier) => {
                self.add_specifier(js_string(literal.value), false);
            }
            Expression::StaticMemberExpression(member)
                if member.property.name == "getBuiltinModule"
                    && matches!(&member.object, Expression::Identifier(object) if object.name == "process") =>
            {
                self.add(js_string(literal.value), false, true, false);
            }
            _ => {}
        }
    }

    /// Whether this module's `import.meta.url` provably stays its own URL. The
    /// proof scans the module once and is cached for the remaining calls.
    fn importer_url_is_stable(&self) -> bool {
        self.importer_url_stable.get().unwrap_or_else(|| {
            let stable = semantic_util::importer_url_is_stable(self.semantic);
            self.importer_url_stable.set(Some(stable));
            stable
        })
    }

    /// A call through a stable `Function`-built import factory names its target the
    /// same way `import(...)` does.
    fn late_import_call(&mut self, call: &CallExpression<'_>) {
        let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
            return;
        };
        let Some(symbol) = semantic_util::referenced_symbol(identifier, self.semantic.scoping())
        else {
            return;
        };
        let Some(argument_index) = self
            .late_import_bindings
            .get(&symbol)
            .map(|late_import| late_import.argument)
        else {
            return;
        };
        let complete = call
            .arguments
            .get(argument_index)
            .and_then(Argument::as_expression)
            .is_some_and(|argument| {
                require::specifiers(argument, self.semantic, |specifier| {
                    self.add(specifier, true, self.try_depth > 0, false);
                })
            });
        if !complete {
            if let Some(argument) = call
                .arguments
                .get(argument_index)
                .and_then(Argument::as_expression)
            {
                self.record_bin_selection(argument);
            }
            self.warn_unanalyzed_load(
                &format!(
                    "{}: a `Function`-built import with a non-literal argument cannot be analyzed",
                    self.path.display()
                ),
                "add computed local files with `--include <path>` (relative to the project root)",
                true,
                true,
            );
        }
    }

    fn lazy_require_call(&mut self, call: &CallExpression<'_>) {
        let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
            return;
        };
        let Some(symbol) = semantic_util::referenced_symbol(identifier, self.semantic.scoping())
        else {
            return;
        };
        if !self.lazy_require_bindings.contains(&symbol) {
            return;
        }
        let expression = call.arguments.first().and_then(Argument::as_expression);
        let complete = expression.is_some_and(|argument| {
            require::specifiers(argument, self.semantic, |specifier| {
                self.add(specifier, false, self.try_depth > 0, false);
            })
        });
        if !complete {
            self.warn_unanalyzed_load(
                &format!(
                    "{}: `import-lazy(...)` with a non-literal argument cannot be analyzed",
                    self.path.display()
                ),
                "Add required built-ins with `--with <module>`, and computed local files with `--include <path>` (relative to the project root)",
                true,
                false,
            );
        }
    }

    /// Follow a literal require through a browserify-style module wrapper's
    /// local `require` parameter when its dependency map forwards the specifier
    /// to the host module's require.
    fn module_wrapper_require_call(&mut self, call: &CallExpression<'_>) {
        let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
            return;
        };
        let Some(symbol) = semantic_util::referenced_symbol(identifier, self.semantic.scoping())
        else {
            return;
        };
        let Some(dependencies) = self.module_wrapper_requires.get(&symbol).copied() else {
            return;
        };
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let Some(specifier) = semantic_util::static_string(argument, self.semantic) else {
            return;
        };
        if !require::module_wrapper_external_specifier(dependencies, &specifier, self.semantic) {
            return;
        }
        self.add_specifier(specifier, false);
    }

    fn require_call(&mut self, call: &CallExpression<'a>) {
        let Some(target) = self.module_load_target(&call.callee) else {
            self.module_wrapper_require_call(call);
            return;
        };
        let ModuleLoadTarget {
            name: target,
            member,
            is_import,
            optional,
            resolve_only,
            package_local,
        } = target;

        let Some(argument) = call.arguments.first() else {
            return;
        };
        let expression = argument.as_expression();
        let optional = optional || self.try_depth > 0;
        let mut resolved = Vec::new();
        let mut complete = expression.is_some_and(|argument| {
            if resolve_only
                && let Some(specifier) = semantic_util::static_string(argument, self.semantic)
                && specifier.ends_with("/package.json")
            {
                resolved.push(specifier.clone());
                self.add(specifier, is_import, optional, true);
                return true;
            }
            require::specifiers(argument, self.semantic, |specifier| {
                if resolve_only {
                    resolved.push(specifier.clone());
                }
                self.add(specifier, is_import, optional, resolve_only);
            }) || self.add_constant_module_path(argument, is_import, optional, resolve_only)
        });
        if !complete && let Some(argument) = expression {
            complete = self.add_constant_specifiers(
                argument,
                is_import,
                optional,
                resolve_only,
                &mut resolved,
            );
        }
        if complete && resolve_only {
            self.record_manifest_binding(call, &resolved);
        }
        let static_module_dir = !optional
            && !resolve_only
            && expression
                .is_some_and(|argument| self.add_static_module_dir(argument, Reach::Required));
        let parameter_specifier = !complete
            && self.add_parameter_specifiers(expression, is_import, optional, resolve_only);
        if !complete && !static_module_dir && !parameter_specifier {
            let platform_packages = if resolve_only && expression.is_some() {
                self.record_platform_optional_packages()
            } else {
                Vec::new()
            };
            if let Some(argument) = expression.filter(|_| !resolve_only) {
                self.record_bin_selection(argument);
            }
            if platform_packages.is_empty() {
                self.warn_unanalyzed_load(
                    &format!(
                        "{}: `{target}{member}(...)` with a non-literal argument cannot be analyzed",
                        self.path.display()
                    ),
                    "Add required built-ins with `--with <module>`, and computed local files with `--include <path>` (relative to the project root)",
                    true,
                    package_local
                        && expression.is_some_and(|argument| {
                            require::is_package_local_target(argument, self.semantic)
                        }),
                );
            } else {
                self.warnings.push(Warning {
                    message: format!(
                        "{}: `{target}{member}(...)` with a non-literal argument cannot be analyzed; including matching platform optional package(s) {} automatically",
                        self.path.display(),
                        platform_packages.join(", ")
                    ),
                    strict: false,
                });
            }
        }
    }

    /// The module-load form of `callee`, its member suffix and whether it
    /// resolves as an import, throws when missing, or only locates its target.
    fn module_load_target(&mut self, callee: &Expression<'a>) -> Option<ModuleLoadTarget<'a>> {
        use require::ModuleLoadCallee;

        let target = require::module_load_callee(callee, self.semantic, |identifier| {
            self.is_require_binding(identifier)
        })?;
        Some(match target {
            ModuleLoadCallee::Require(name) => ModuleLoadTarget::require(name),
            ModuleLoadCallee::RequireResolve(name) => ModuleLoadTarget {
                member: ".resolve",
                resolve_only: true,
                ..ModuleLoadTarget::require(name)
            },
            ModuleLoadCallee::ImportMetaResolve => ModuleLoadTarget {
                name: "import.meta",
                member: ".resolve",
                is_import: true,
                resolve_only: true,
                ..ModuleLoadTarget::require("import.meta")
            },
            ModuleLoadCallee::ModuleRequire => ModuleLoadTarget {
                name: "module",
                member: ".require",
                ..ModuleLoadTarget::require("module")
            },
            ModuleLoadCallee::GetBuiltinModule => ModuleLoadTarget {
                name: "process",
                member: ".getBuiltinModule",
                optional: true,
                package_local: false,
                ..ModuleLoadTarget::require("process")
            },
            ModuleLoadCallee::CreateRequire => {
                if !self.stable_create_require("createRequire(import.meta.url)") {
                    return None;
                }
                ModuleLoadTarget::require("createRequire(import.meta.url)")
            }
            ModuleLoadCallee::CreateRequireResolve => {
                if !self.stable_create_require("createRequire(import.meta.url).resolve") {
                    return None;
                }
                ModuleLoadTarget {
                    member: ".resolve",
                    resolve_only: true,
                    ..ModuleLoadTarget::require("createRequire(import.meta.url)")
                }
            }
        })
    }

    fn stable_create_require(&mut self, call: &str) -> bool {
        if self.importer_url_is_stable() {
            return true;
        }
        self.warn_unanalyzed_load(
            &format!(
                "{}: `{call}(...)` may use a changed URL because this module also uses `import.meta`",
                self.path.display()
            ),
            "add computed local files with `--include <path>` (relative to the project root)",
            true,
            true,
        );
        false
    }

    fn record_factory_relative_path(&mut self, call: &CallExpression<'_>) {
        let Some(literal) = factory_relative_argument(call) else {
            return;
        };
        let Expression::CallExpression(require_call) = call.callee.without_parentheses() else {
            return;
        };
        let Expression::Identifier(identifier) = require_call.callee.without_parentheses() else {
            return;
        };
        if !self.is_require_binding(identifier) {
            return;
        }
        let Some(specifier) = literal.value.as_str() else {
            return;
        };
        let Some(root) = self.package_fallback_root() else {
            return;
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let path = thinpack_resolve::normalize(&base.join(specifier));
        if path == root
            || !path.starts_with(&root)
            || !self.resolver.is_file(&path)
            || !thinpack_resolve::is_javascript(&path)
        {
            return;
        }
        self.add(path_specifier(&path), true, self.try_depth > 0, false);
    }

    fn record_manifest_binding(&mut self, call: &CallExpression<'_>, specifiers: &[String]) {
        if specifiers.is_empty() {
            return;
        }
        let Some(symbol) = self.manifest_binding_symbol(call.node_id.get()) else {
            return;
        };
        self.manifest_bindings
            .entry(symbol)
            .or_default()
            .extend(specifiers.iter().cloned());
    }

    /// The binding a resolved package path is assigned to, directly or through
    /// `path.dirname(...)`, such as `const manifest = require.resolve(...)` or
    /// `dir = dirname(require.resolve(...))`.
    fn manifest_binding_symbol(&self, node_id: NodeId) -> Option<SymbolId> {
        let nodes = self.semantic.nodes();
        let mut node_id = node_id;
        loop {
            match nodes.parent_kind(node_id) {
                AstKind::VariableDeclarator(declaration) => {
                    return declaration
                        .id
                        .get_binding_identifier()
                        .and_then(|identifier| identifier.symbol_id.get());
                }
                AstKind::AssignmentExpression(assignment)
                    if assignment.operator == AssignmentOperator::Assign =>
                {
                    let AssignmentTarget::AssignmentTargetIdentifier(identifier) = &assignment.left
                    else {
                        return None;
                    };
                    return semantic_util::referenced_symbol(identifier, self.semantic.scoping());
                }
                AstKind::CallExpression(call)
                    if static_path::is_path_helper_call(call, self.semantic, "dirname") =>
                {
                    node_id = call.node_id.get();
                }
                _ => return None,
            }
        }
    }

    /// The package-manifest specifiers a path or parsed manifest expression
    /// derives from, following bindings recorded in `manifest_bindings`.
    fn manifest_specifiers(&self, expression: &Expression<'a>) -> Option<Vec<String>> {
        match expression.without_parentheses() {
            Expression::Identifier(identifier) => {
                let symbol = semantic_util::referenced_symbol(identifier, self.semantic.scoping())?;
                let specifiers = self.manifest_bindings.get(&symbol)?;
                Some(specifiers.iter().cloned().collect())
            }
            Expression::CallExpression(call)
                if static_path::is_path_helper_call(call, self.semantic, "join") =>
            {
                let arguments = call
                    .arguments
                    .iter()
                    .map(Argument::as_expression)
                    .collect::<Option<Vec<_>>>()?;
                let (last, prefix) = arguments.split_last()?;
                if semantic_util::static_string(last, self.semantic).as_deref()
                    != Some("package.json")
                {
                    return None;
                }
                let [base] = prefix else {
                    return None;
                };
                self.manifest_specifiers(base)
            }
            Expression::CallExpression(call) => self.parsed_manifest_specifiers(call),
            Expression::TemplateLiteral(template) if template.expressions.len() == 1 => {
                let prefix = template.quasis.first()?.value.cooked?.as_str()?;
                let suffix = template.quasis.last()?.value.cooked?.as_str()?;
                if !prefix.is_empty() || !(suffix == "/package.json" || suffix == "\\package.json")
                {
                    return None;
                }
                self.manifest_specifiers(&template.expressions[0])
            }
            _ => None,
        }
    }

    /// The package specifiers of a manifest parsed from a package's
    /// `package.json`, as in `JSON.parse(readFileSync(join(dir, "package.json")))`.
    fn parsed_manifest_specifiers(&self, call: &CallExpression<'a>) -> Option<Vec<String>> {
        let Expression::StaticMemberExpression(parse) = call.callee.without_parentheses() else {
            return None;
        };
        if parse.property.name != "parse"
            || !matches!(
                parse.object.without_parentheses(),
                Expression::Identifier(object)
                    if object.name == "JSON"
                        && object.is_global_reference(self.semantic.scoping())
            )
        {
            return None;
        }
        let Expression::CallExpression(reader) = call
            .arguments
            .first()?
            .as_expression()?
            .without_parentheses()
        else {
            return None;
        };
        if !self.is_fs_call(reader, &["readFileSync", "readFile"], &[]) {
            return None;
        }
        let path = reader.arguments.first()?.as_expression()?;
        self.manifest_specifiers(path)
    }

    fn record_bin_read(&mut self, object: &Expression<'a>, name: &str) {
        let selected = require::selected_bin(object, name, self.semantic, &self.manifest_bindings);
        for (manifest, bin) in selected {
            self.bin_selections.entry(manifest).or_default().insert(bin);
        }
    }

    fn record_bin_selection(&mut self, expression: &Expression<'_>) {
        let selected = require::selected_bins(expression, self.semantic, &self.manifest_bindings);
        for (manifest, bin) in selected {
            self.bin_selections.entry(manifest).or_default().insert(bin);
        }
    }

    /// `new Function(...)`/`Function(...)` hides imports from the analyzer. Warn only
    /// when a literal body actually mentions `require`/`import`, so ordinary dynamic
    /// expressions stay quiet. A body that is only `return import(<parameter>)` is a
    /// late-import factory instead; its stable binding and direct calls are analyzed
    /// separately, and any other form keeps a strict warning.
    fn dynamic_function(
        &mut self,
        span: Span,
        callee: &Expression<'_>,
        arguments: &[Argument<'_>],
    ) {
        if require::late_import(callee, arguments, self.semantic).is_some() {
            if !self.late_import_factories.contains(&span) {
                self.warn_unanalyzed_load(
                    &format!(
                        "{}: a `Function`-built import is not confined to direct calls in this module",
                        self.path.display()
                    ),
                    "add the files it loads with `--include <path>` (relative to the project root)",
                    true,
                    true,
                );
            }
            return;
        }
        if global_name(callee).is_none_or(|name| name != "Function") {
            return;
        }
        let body = arguments
            .iter()
            .filter_map(Argument::as_expression)
            .filter_map(|expression| match expression {
                Expression::StringLiteral(literal) => Some(js_string(literal.value)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !body.contains("require(") && !body.contains("import(") {
            return;
        }
        self.warn_unanalyzed_load(
            &format!(
                "{}: code built with `Function` is not analyzed",
                self.path.display()
            ),
            "add the files it loads with `--include <path>` (relative to the project root)",
            false,
            true,
        );
    }

    /// Record a package-relative asset read through `fs.readFileSync`, `readFile`,
    /// `fs.promises.readFile`, or `createReadStream` when the path is built from
    /// `__dirname`. This is the `errorhandler` case: a runtime asset that no import
    /// reaches. A direct read keeps its receiver-independent behavior; the promise
    /// API and same-file function inference need a proven `fs` binding.
    fn static_asset(&mut self, call: &CallExpression<'a>) {
        let fs_call = self.is_fs_call(
            call,
            &["readFile", "readFileSync", "createReadStream"],
            &["readFile"],
        );
        if !fs_call && !is_direct_asset_read(call) {
            return;
        }
        if let Some(path) = self.static_path_argument(call) {
            self.record_asset(path);
            return;
        }
        if self.record_constant_paths(call, |collector, path| {
            if collector.resolver.is_file(&path) {
                collector.data_files.insert(path);
                true
            } else {
                false
            }
        }) {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        if let Some(directory) = self.computed_directory(argument, None)
            && self.record_computed_directory(directory)
        {
            return;
        }
        if !fs_call {
            return;
        }
        for path in self.function_asset_paths(call.node_id.get(), argument) {
            self.record_asset(path);
        }
        for directory in self.function_directory_paths(call.node_id.get(), argument) {
            self.record_computed_directory(directory);
        }
    }

    fn record_constant_paths(
        &mut self,
        call: &CallExpression<'_>,
        mut record: impl FnMut(&mut Self, PathBuf) -> bool,
    ) -> bool {
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return false;
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let properties = static_path::unresolved_member_properties(argument, base, self.semantic);
        let mut found = false;
        let mut unrooted = false;
        for property in properties {
            let path_values = self.path_property_values(&property);
            if !path_values.is_empty() {
                for path in path_values {
                    match static_path::evaluate_with_path_member(
                        argument,
                        base,
                        self.semantic,
                        &property,
                        &path,
                        self.path_context(),
                    ) {
                        static_path::PathEvaluation::Rooted(path) => found |= record(self, path),
                        static_path::PathEvaluation::Unrooted => unrooted = true,
                        static_path::PathEvaluation::Unknown => {}
                    }
                }
                continue;
            }
            for value in self.constant_values(&property) {
                match static_path::evaluate_with_member(
                    argument,
                    base,
                    self.semantic,
                    &property,
                    &value,
                    self.path_context(),
                ) {
                    static_path::PathEvaluation::Rooted(path) => found |= record(self, path),
                    static_path::PathEvaluation::Unrooted => unrooted = true,
                    static_path::PathEvaluation::Unknown => {}
                }
            }
        }
        if unrooted {
            self.warn_working_directory_asset(argument);
        }
        found
    }

    fn path_property_values(&self, property: &str) -> Vec<PathBuf> {
        self.path_properties
            .get(property)
            .cloned()
            .unwrap_or_default()
    }

    fn constants(&mut self) -> &constants::Constants {
        self.constants
            .get_or_insert_with(|| constants::Constants::collect(self.program, self.semantic))
    }

    fn local_constant_values(&mut self, property: &str) -> Vec<String> {
        self.constants()
            .local
            .get(property)
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }

    /// Local values take precedence over literals in direct dependencies.
    fn constant_values(&mut self, property: &str) -> Vec<String> {
        let local = self.local_constant_values(property);
        if !local.is_empty() {
            return local;
        }
        let path = self.path;
        let resolver = self.resolver;
        if self.constant_dependencies.is_none() {
            self.constant_dependencies = Some(
                self.constants()
                    .specifiers
                    .iter()
                    .filter_map(|specifier| constants::dependency_file(specifier, path, resolver))
                    .collect(),
            );
        }
        let mut values = BTreeSet::new();
        for dependency in self.constant_dependencies.iter().flatten() {
            let module = self
                .modules
                .constants(dependency, self.fs, self.resolver, self.scratch);
            if let Some(found) = module.get(property) {
                values.extend(found.iter().cloned());
            }
        }
        values.into_iter().collect()
    }

    /// The paths a read or directory scan reaches through stable same-file
    /// functions. Each direct call supplies argument expressions for one
    /// evaluation, and nested calls resolve caller parameters in the same
    /// module, so alternatives stay distinct instead of becoming a guessed
    /// union.
    fn function_asset_paths(&mut self, node_id: NodeId, argument: &Expression<'a>) -> Vec<PathBuf> {
        let calls = self.call_path_bindings(node_id, 4);
        if calls.is_empty() {
            return Vec::new();
        }
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let context = self.path_context();
        let importer_url_stable = self.importer_url_is_stable();
        let mut unrooted = false;
        let paths = calls
            .into_iter()
            .filter_map(|bindings| {
                match static_path::evaluate_with_bindings(
                    argument,
                    base,
                    self.semantic,
                    &bindings,
                    importer_url_stable,
                    context,
                ) {
                    static_path::PathEvaluation::Rooted(path) => Some(path),
                    static_path::PathEvaluation::Unrooted => {
                        unrooted = true;
                        None
                    }
                    static_path::PathEvaluation::Unknown => None,
                }
            })
            .collect();
        if unrooted {
            self.warn_working_directory_asset(argument);
        }
        paths
    }

    /// The computed directory prefixes a path reaches through a stable same-file
    /// function, one per direct call site.
    fn function_directory_paths(&self, node_id: NodeId, argument: &Expression<'a>) -> Vec<PathBuf> {
        let calls = self.call_path_bindings(node_id, 4);
        let mut directories = Vec::new();
        for bindings in calls {
            if let Some(directory) = self.computed_directory(argument, Some(&bindings))
                && !directories.contains(&directory)
            {
                directories.push(directory);
            }
        }
        directories
    }

    fn computed_directory(
        &self,
        argument: &Expression<'a>,
        bindings: Option<&FxHashMap<SymbolId, &'a Expression<'a>>>,
    ) -> Option<PathBuf> {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let context = self.path_context();
        let importer_url_stable = self.importer_url_is_stable();
        bindings.map_or_else(
            || {
                static_path::evaluate_directory(
                    argument,
                    base,
                    self.semantic,
                    importer_url_stable,
                    context,
                )
            },
            |bindings| {
                static_path::evaluate_directory_with_bindings(
                    argument,
                    base,
                    self.semantic,
                    bindings,
                    importer_url_stable,
                    context,
                )
            },
        )
    }

    fn call_path_bindings(
        &self,
        node_id: NodeId,
        depth: u8,
    ) -> Vec<FxHashMap<SymbolId, &'a Expression<'a>>> {
        let mut visiting = FxHashSet::default();
        self.call_path_bindings_at(node_id, depth, &mut visiting, true)
    }

    fn call_path_bindings_at(
        &self,
        node_id: NodeId,
        depth: u8,
        visiting: &mut FxHashSet<SymbolId>,
        strict: bool,
    ) -> Vec<FxHashMap<SymbolId, &'a Expression<'a>>> {
        let Some((symbol, parameters, scope)) = self.enclosing_function(node_id) else {
            return if strict {
                Vec::new()
            } else {
                vec![FxHashMap::default()]
            };
        };
        if depth == 0 || !visiting.insert(symbol) {
            return vec![FxHashMap::default()];
        }
        let result =
            match semantic_util::direct_call_bindings(symbol, parameters, scope, self.semantic) {
                None if strict => Vec::new(),
                None => vec![FxHashMap::default()],
                Some(calls) => {
                    let mut maps = Vec::new();
                    for (call_node, bindings) in calls {
                        let parent_maps = self.call_path_bindings_at(
                            call_node,
                            depth.saturating_sub(1),
                            visiting,
                            false,
                        );
                        for mut map in parent_maps {
                            for (parameter, argument) in &bindings {
                                map.entry(*parameter).or_insert(*argument);
                            }
                            maps.push(map);
                        }
                    }
                    maps
                }
            };
        visiting.remove(&symbol);
        result
    }

    /// The nearest function and its stable binding, if that function is declared
    /// in this module and cannot rewrite its parameters through `arguments`. An
    /// anonymous callback has no binding to enumerate.
    fn enclosing_function(
        &self,
        node_id: NodeId,
    ) -> Option<(SymbolId, &'a FormalParameters<'a>, Option<ScopeId>)> {
        let nodes = self.semantic.nodes();
        for ancestor in nodes.ancestors(node_id) {
            match ancestor.kind() {
                AstKind::Function(function) => {
                    if semantic_util::uses_arguments(ancestor.id(), self.semantic) {
                        return None;
                    }
                    let symbol = match nodes.parent_kind(ancestor.id()) {
                        AstKind::VariableDeclarator(declaration)
                            if declaration
                                .init
                                .as_ref()
                                .is_some_and(|init| init.span() == function.span) =>
                        {
                            declaration.id.get_binding_identifier()?.symbol_id.get()?
                        }
                        _ => function.id.as_ref()?.symbol_id.get()?,
                    };
                    return Some((symbol, &function.params, function.scope_id.get()));
                }
                AstKind::ArrowFunctionExpression(function) => {
                    let AstKind::VariableDeclarator(declaration) = nodes.parent_kind(ancestor.id())
                    else {
                        return None;
                    };
                    if declaration
                        .init
                        .as_ref()
                        .is_none_or(|init| init.span() != function.span)
                    {
                        return None;
                    }
                    let symbol = declaration.id.get_binding_identifier()?.symbol_id.get()?;
                    return Some((symbol, &function.params, function.scope_id.get()));
                }
                _ => {}
            }
        }
        None
    }

    /// Record a local file named by a literal `new URL('./asset', import.meta.url)`.
    /// A URL kept in a plain binding or object property can be selected at run
    /// time by a key the analyzer cannot see, as mudslide and baileys-core store
    /// their WASM locations; the relative URL literal still proves the file.
    /// Only a stable binding or a literal object property value is evaluated, so
    /// a reassigned binding or an unproved URL constructor stays unknown.
    fn record_module_url_asset(&mut self, expression: &Expression<'a>) {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let Some(path) = static_path::module_url_path(
            expression,
            base,
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        ) else {
            return;
        };
        if path != self.path && self.resolver.is_file(&path) {
            self.data_files.insert(path);
        }
    }

    fn record_asset(&mut self, path: PathBuf) {
        if self.resolver.is_file(&path) {
            self.data_files.insert(path);
        } else {
            self.warnings.push(Warning {
                message: format!(
                    "{}: static asset {} is missing; add it with --include or --asset",
                    self.path.display(),
                    path.display()
                ),
                strict: false,
            });
        }
    }

    /// Record the literal pino transport targets configured in a logger or
    /// transport call. Pino resolves these through `createRequire` at run time,
    /// so the analyzer adds each installed target as a module edge and warns
    /// when a literal target is not installed.
    fn record_pino_transport(&mut self, call: &CallExpression<'a>) {
        let callee = call.callee.without_parentheses();
        let mut targets = BTreeSet::new();
        if require::module_source(callee, self.semantic) == Some("pino") {
            for argument in call.arguments.iter().filter_map(Argument::as_expression) {
                collect_pino_logger_options(argument, &mut targets);
            }
        } else if let Expression::StaticMemberExpression(member) = callee
            && member.property.name == "transport"
            && require::module_source(&member.object, self.semantic) == Some("pino")
        {
            if let Some(argument) = call.arguments.first().and_then(Argument::as_expression) {
                collect_transport_config(argument, &mut targets);
            }
        } else {
            return;
        }
        let conditions = Conditions::with_custom(false, self.custom_conditions);
        for target in targets {
            if target == "pino/file" || target.starts_with("file://") {
                continue;
            }
            if self
                .resolver
                .resolve_path_with_conditions(&target, self.path, conditions)
                .is_ok()
            {
                self.add(target, false, self.try_depth > 0, false);
            } else {
                self.warnings.push(Warning {
                    message: format!(
                        "{}: pino transport target `{target}` is missing; install it or add it with --include <path>",
                        self.path.display()
                    ),
                    strict: false,
                });
            }
        }
    }

    /// Warn about a statically known asset path that Node resolves against
    /// `process.cwd()`. Packing does not know the runtime working directory, so
    /// anchoring it at the module directory would silently pack the wrong file.
    fn warn_working_directory_asset(&mut self, expression: &Expression<'_>) {
        let span = expression.span();
        let source = self.program.source_text;
        let snippet = source
            .get(span.start as usize..span.end as usize)
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let path = snippet.map_or_else(String::new, |text| format!(" `{text}`"));
        self.warnings.push(Warning {
            message: format!(
                "{}: static asset path{path} is relative to the process working directory (cwd) and cannot be analyzed; add it with --include <path> (relative to the project root)",
                self.path.display()
            ),
            strict: false,
        });
    }

    /// Record a require of one constant path expression rooted away from `cwd`,
    /// such as npm's `require(path.resolve(__dirname, 'cli/entry.js'))`. A path
    /// that depends on `cwd` is left to the dynamic warning.
    fn add_constant_module_path(
        &mut self,
        expression: &Expression<'_>,
        is_import: bool,
        optional: bool,
        resolve_only: bool,
    ) -> bool {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let target = module_target(expression);
        if let Some(path) = static_path::module_url_path(
            target,
            base,
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        ) {
            self.add(path_specifier(&path), is_import, optional, resolve_only);
            return true;
        }
        let Some(path) =
            static_path::evaluate_rooted(target, base, self.semantic, self.path_context())
        else {
            return false;
        };
        let specifier = path_specifier(&path);
        // A path that reads a constant carries a name-matched guess. Only a
        // resolvable target may become required; a stale value must not fail a
        // pack that used to succeed with a warning.
        let conditions = Conditions::with_custom(is_import, self.custom_conditions);
        if !static_path::unresolved_member_properties(target, base, self.semantic).is_empty()
            && !constants::resolves(&specifier, self.path, self.resolver, conditions)
        {
            return false;
        }
        self.add(specifier, is_import, optional, resolve_only);
        true
    }

    /// Add a module target whose specifier reads a constant from a plain object
    /// literal. Only values that resolve are added: a property can hold a
    /// description next to the module name, and that value is not a target.
    fn add_constant_specifiers(
        &mut self,
        argument: &Expression<'_>,
        is_import: bool,
        optional: bool,
        resolve_only: bool,
        resolved: &mut Vec<String>,
    ) -> bool {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let properties = static_path::unresolved_member_properties(argument, base, self.semantic);
        let semantic = self.semantic;
        let path = self.path;
        let conditions = Conditions::with_custom(is_import, self.custom_conditions);
        let mut added = false;
        for property in properties {
            // A module target must come from a stable binding in this module; a
            // dependency could mutate its exported object after the literal.
            for value in self.local_constant_values(&property) {
                require::specifiers_with_member(
                    argument,
                    semantic,
                    &property,
                    &value,
                    |specifier| {
                        if thinpack_caps::module_for_specifier(&specifier).is_some()
                            || constants::resolves(&specifier, path, self.resolver, conditions)
                        {
                            if resolve_only {
                                resolved.push(specifier.clone());
                            }
                            self.add(specifier, is_import, optional, resolve_only);
                            added = true;
                        }
                    },
                );
                // A bare member value is a module name, not a path below this
                // module. Only a computed path, or an absolute value, names a
                // file here.
                let bare_member = matches!(
                    argument.without_parentheses(),
                    Expression::StaticMemberExpression(_)
                );
                if (!bare_member || Path::new(&value).is_absolute())
                    && let Some(candidate) = static_path::evaluate_with_member(
                        argument,
                        base,
                        semantic,
                        &property,
                        &value,
                        self.path_context(),
                    )
                    .rooted()
                {
                    let specifier = path_specifier(&candidate);
                    // A constant is a name-matched guess; only a resolvable
                    // target may become required, or a stale value would fail
                    // a pack that used to succeed with a warning.
                    if constants::resolves(&specifier, path, self.resolver, conditions) {
                        if resolve_only {
                            resolved.push(specifier.clone());
                        }
                        self.add(specifier, is_import, optional, resolve_only);
                        added = true;
                    }
                }
            }
        }
        added
    }

    /// Add the module candidates a parameter carries from direct calls of its
    /// same-file function or method. Returns whether any candidate was added.
    fn add_parameter_specifiers(
        &mut self,
        expression: Option<&Expression<'_>>,
        is_import: bool,
        optional: bool,
        resolve_only: bool,
    ) -> bool {
        let Some(Expression::Identifier(identifier)) =
            expression.map(Expression::without_parentheses)
        else {
            return false;
        };
        let Some(symbol) = semantic_util::referenced_symbol(identifier, self.semantic.scoping())
        else {
            return false;
        };
        let Some(parameter) = self.parameter_specifiers.get(&symbol).cloned() else {
            return false;
        };
        let mut complete = !parameter.arguments.is_empty();
        for argument in parameter.arguments {
            if !require::specifiers(argument, self.semantic, |specifier| {
                self.add(specifier, is_import, optional, resolve_only);
            }) {
                complete = false;
                self.add_constant_module_path(argument, is_import, optional, resolve_only);
            }
        }
        complete && parameter.confined
    }

    /// Record a computed path stored in a static object property. pnpm builds
    /// `workerScriptPath: path.join(__dirname, "worker.js")` and its worker pool
    /// later passes the field to `Worker`; the property is the only static edge.
    fn worker_property(&mut self, property: &ObjectProperty<'_>) {
        if property.key.is_computed() || ast_util::property_key(&property.key).is_none() {
            return;
        }
        let value = property.value.without_parentheses();
        if matches!(
            value,
            Expression::CallExpression(_) | Expression::BinaryExpression(_)
        ) {
            self.record_worker_path(value, property.node_id.get());
        }
    }

    /// Record a static path passed to a `Worker`-named constructor. The callee
    /// may be a namespace member built by a lazy require, as in jest-worker.
    fn worker_static_argument(&mut self, call: &NewExpression<'_>) {
        if worker::constructor(call.callee.without_parentheses(), self.semantic)
            && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
        {
            self.record_worker_path(argument, call.node_id.get());
        }
    }

    fn record_worker_path(&mut self, expression: &Expression<'_>, node: NodeId) {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let path =
            static_path::evaluate_rooted(expression, base, self.semantic, self.path_context())
                .or_else(|| {
                    let returned = worker::method_return(expression, self.semantic)?;
                    static_path::evaluate_module_url(
                        returned,
                        self.path,
                        self.semantic,
                        self.importer_url_is_stable(),
                    )
                });
        let Some(path) = path else {
            return;
        };
        if thinpack_resolve::is_javascript(&path) && self.resolver.is_file(&path) {
            let optional = self.worker_is_guarded(node);
            self.worker_candidates
                .entry(path)
                .and_modify(|current| *current &= optional)
                .or_insert(optional);
        }
    }

    /// Add the worker candidates after the module's builtin references are known.
    fn record_worker_modules(&mut self, escaped: bool) {
        let check_threads = escaped || self.program.source_text.contains("threads");
        if self.worker_threads || check_threads {
            for node in self.semantic.nodes().iter() {
                match node.kind() {
                    AstKind::ObjectProperty(property) if self.worker_threads => {
                        self.worker_property(property);
                    }
                    AstKind::NewExpression(call) => {
                        if self.worker_threads {
                            self.worker_entry(call);
                            self.worker_static_argument(call);
                        }
                        if check_threads {
                            self.record_threads_worker_call(call);
                        }
                    }
                    _ => {}
                }
            }
        }
        for (path, optional) in std::mem::take(&mut self.worker_candidates) {
            self.add(path_specifier(&path), false, optional, false);
        }
    }

    /// Record a relative worker script passed to `new threads.Worker('./worker')`.
    /// The threads package resolves that path against the caller module at run
    /// time, so the literal argument names a module next to this call.
    fn record_threads_worker_call(&mut self, call: &NewExpression<'a>) {
        let callee = call.callee.without_parentheses();
        let is_threads_worker = match callee {
            Expression::StaticMemberExpression(member) if member.property.name == "Worker" => {
                require::module_source(&member.object, self.semantic) == Some("threads")
            }
            Expression::Identifier(_) => {
                semantic_util::named_import(callee, self.semantic, "Worker", &["threads"])
            }
            _ => false,
        };
        if !is_threads_worker {
            return;
        }
        let Some(argument) = call
            .arguments
            .first()
            .and_then(Argument::as_expression)
            .map(Expression::without_parentheses)
        else {
            return;
        };
        let resolved = if let Expression::StringLiteral(literal) = argument {
            let Some(specifier) = literal.value.as_str() else {
                return;
            };
            if !(specifier.starts_with("./") || specifier.starts_with("../")) {
                return;
            }
            let conditions = Conditions::with_custom(false, self.custom_conditions);
            match self
                .resolver
                .resolve_path_with_conditions(specifier, self.path, conditions)
            {
                Ok(path) => Some(path),
                Err(thinpack_resolve::Error::NotFound) => {
                    self.warnings.push(Warning {
                        message: format!(
                            "{}: threads worker script `{specifier}` is missing; add it with --include <path>",
                            self.path.display()
                        ),
                        strict: false,
                    });
                    None
                }
                Err(_) => None,
            }
        } else {
            let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
            static_path::evaluate_rooted(argument, base, self.semantic, self.path_context())
        };
        let Some(path) = resolved else {
            return;
        };
        if !thinpack_resolve::is_javascript(&path) || !self.resolver.is_file(&path) {
            return;
        }
        let optional = self.worker_is_guarded(call.node_id.get());
        self.worker_candidates
            .entry(path)
            .and_modify(|current| *current &= optional)
            .or_insert(optional);
    }

    fn worker_is_guarded(&self, node: NodeId) -> bool {
        let nodes = self.semantic.nodes();
        let span = nodes.kind(node).span();
        nodes.ancestors(node).any(|ancestor| {
            matches!(ancestor.kind(), AstKind::TryStatement(statement)
                if statement.block.span.contains_inclusive(span))
        })
    }

    /// Record the module a `new Worker(new URL(...))` call starts as a module
    /// edge, so the worker and everything it imports join the payload. The proof
    /// is the immutable `worker_threads.Worker` and `node:url` imports, the
    /// relative literal, and this module's own unchanged URL; a worker path the
    /// program computes stays a runtime value and still needs `--include`.
    fn worker_entry(&mut self, call: &NewExpression<'_>) {
        let Some(path) = worker::entry(call, self.semantic, self.path) else {
            return;
        };
        if !self.importer_url_is_stable() {
            return;
        }
        self.add(
            path_specifier(&path),
            true,
            self.worker_is_guarded(call.node_id.get()),
            false,
        );
    }

    /// Record the directory named by a computed module load when the loaded
    /// binding has a `path.join`/`path.resolve` assignment with a literal
    /// `__dirname` prefix and one final computed segment. The filter keeps only
    /// files with the literal suffix that segment appends, or JavaScript modules
    /// when it has none.
    fn add_static_module_dir(&mut self, expression: &Expression<'_>, reach: Reach) -> bool {
        let expression = module_target(expression);
        let values: Vec<&Expression<'_>> = match expression.without_parentheses() {
            Expression::Identifier(identifier) => {
                let Some(symbol) =
                    semantic_util::referenced_symbol(identifier, self.semantic.scoping())
                else {
                    return false;
                };
                semantic_util::assigned_values(symbol, self.semantic)
            }
            _ => vec![expression],
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let mut found = false;
        for value in values {
            let Some((directory, extension)) =
                static_path::module_directory(value, base, self.semantic)
            else {
                continue;
            };
            if reach == Reach::Optional
                && (extension.is_none()
                    || !matches!(value.without_parentheses(), Expression::CallExpression(_)))
            {
                continue;
            }
            if !self.resolver.is_dir(&directory) {
                continue;
            }
            let filter = extension.map_or_else(StaticDir::modules, |extension| {
                StaticDir::extensions([extension])
            });
            let dirs = match reach {
                Reach::Required => &mut self.static_dirs,
                Reach::Optional => &mut self.guarded_dirs,
            };
            record_static_dir(dirs, directory, filter);
            found = true;
        }
        found
    }

    /// Record a package-relative directory enumerated through `fs.readdir`,
    /// `fs.readdirSync`, or the promise API's `fs.promises.readdir`. The names
    /// they return are not known statically, but the directory is, so it can be
    /// packed like `--include <directory>`. Only a call on the `fs` module counts:
    /// another object's `readdir` does not enumerate files the payload carries.
    fn static_directory(&mut self, call: &CallExpression<'a>) {
        if !self.is_fs_call(call, &["readdir", "readdirSync"], &["readdir"]) {
            return;
        }
        if let Some(path) = self.static_path_argument(call) {
            self.record_directory(path);
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let mut found = false;
        for path in self.function_asset_paths(call.node_id.get(), argument) {
            found |= self.record_directory(path);
        }
        for directory in self.function_directory_paths(call.node_id.get(), argument) {
            found |= self.record_computed_directory(directory);
        }
        if found {
            return;
        }
        if let Some(directory) = self.computed_directory(argument, None)
            && self.record_computed_directory(directory)
        {
            return;
        }
        self.record_constant_paths(call, Self::record_directory);
    }

    fn record_directory(&mut self, path: PathBuf) -> bool {
        if !self.resolver.is_dir(&path) {
            return false;
        }
        let filter = if thinpack_resolve::is_under_node_modules(&path)
            && self.resolver.is_file(&path.join("package.json"))
        {
            StaticDir::package()
        } else {
            StaticDir::enumerated()
        };
        record_static_dir(&mut self.static_dirs, path, filter);
        true
    }

    /// Record a directory reached through a computed final path segment. Only
    /// paths inside the package (or module directory for app code) qualify; a
    /// dependency path that lands on the package root itself carries the whole
    /// runtime payload, matching an unanalyzed load in that package.
    fn record_computed_directory(&mut self, directory: PathBuf) -> bool {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let package_root = self.package_fallback_root();
        if package_root.as_deref() == Some(directory.as_path()) {
            let root = package_root.expect("the path was compared to the package root");
            record_static_dir(
                &mut self.guarded_dirs,
                root.clone(),
                StaticDir::runtime_assets(),
            );
            self.warnings.push(Warning {
                message: format!(
                    "{}: computed asset directory {} cannot be analyzed; including the runtime files of package {} automatically",
                    self.path.display(),
                    directory.display(),
                    root.display()
                ),
                strict: true,
            });
            return true;
        }
        let boundary = package_root.as_deref().unwrap_or(base);
        if directory == base || !directory.starts_with(boundary) {
            return false;
        }
        self.record_directory(directory)
    }

    /// Follow a static package-relative path handed to another function, often
    /// inside an options object. `help-me` receives `{ dir: path.join(__dirname,
    /// 'help') }` from pino-pretty and reads that directory through its own `fs`
    /// call, so the analyzer cannot see the asset otherwise. Only paths strictly
    /// below the module's directory (or, inside a dependency package, below that
    /// package root) are considered, and speculative arguments that do not
    /// evaluate to a rooted path stay quiet instead of being reported as cwd
    /// assets.
    fn static_argument_assets(&mut self, call: &CallExpression<'_>) {
        if is_path_composition(call) {
            // Arguments of `path.join`/`path.resolve` are components of the
            // path the call returns, not assets read by the callee. Scanning
            // them would record intermediate directories such as a package's
            // whole `docs/` directory from `join(getDocsPath(), 'guide.md')`.
            return;
        }
        if let Some(member) = call.callee.as_member_expression()
            && matches!(
                member
                    .static_property_name()
                    .and_then(oxc_str::JSStr::as_str),
                Some("readdir" | "readdirSync" | "readFile" | "readFileSync" | "createReadStream")
            )
        {
            // Only a proven `fs` binding owns these calls; an unrelated object's
            // method with the same name is not evidence about the payload.
            return;
        }
        let base = self
            .path
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf();
        let root = self.package_fallback_root().unwrap_or_else(|| base.clone());
        for argument in &call.arguments {
            if let Some(expression) = argument.as_expression() {
                self.record_static_argument_path(expression, &base, &root, 0);
            }
        }
    }

    fn record_static_argument_path(
        &mut self,
        expression: &Expression<'_>,
        base: &Path,
        root: &Path,
        depth: u8,
    ) {
        if depth > 4 {
            return;
        }
        let expression = expression.without_parentheses();
        match expression {
            Expression::ObjectExpression(object) => {
                for property in &object.properties {
                    if let ObjectPropertyKind::ObjectProperty(property) = property
                        && !property.key.is_computed()
                    {
                        self.record_static_argument_path(&property.value, base, root, depth + 1);
                    }
                }
                return;
            }
            Expression::ArrayExpression(array) => {
                for element in &array.elements {
                    if let Some(expression) = element.as_expression() {
                        self.record_static_argument_path(expression, base, root, depth + 1);
                    }
                }
                return;
            }
            Expression::CallExpression(_)
            | Expression::BinaryExpression(_)
            | Expression::LogicalExpression(_)
            | Expression::Identifier(_) => {}
            _ => return,
        }
        if !self.is_module_path_expression(expression, 0) {
            return;
        }
        let path = match static_path::evaluate(
            expression,
            base,
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        ) {
            static_path::PathEvaluation::Rooted(path) => path,
            // Argument scanning is speculative: any string concatenation or
            // call with a path-like helper name evaluates to an unrooted path,
            // so only a rooted result gives evidence of a shipped asset. Real
            // asset reads report cwd-relative paths themselves.
            static_path::PathEvaluation::Unrooted => return,
            static_path::PathEvaluation::Unknown => {
                let properties =
                    static_path::unresolved_member_properties(expression, base, self.semantic);
                let mut candidates = Vec::new();
                for property in properties {
                    for path in self.path_property_values(&property) {
                        if let static_path::PathEvaluation::Rooted(candidate) =
                            static_path::evaluate_with_path_member(
                                expression,
                                base,
                                self.semantic,
                                &property,
                                &path,
                                self.path_context(),
                            )
                        {
                            candidates.push(candidate);
                        }
                    }
                }
                for candidate in candidates {
                    self.record_static_argument_file(&candidate, base, root);
                }
                return;
            }
        };
        self.record_static_argument_file(&path, base, root);
    }

    fn record_static_argument_file(&mut self, path: &Path, base: &Path, root: &Path) {
        if path == base || path == root || !path.starts_with(root) {
            return;
        }
        if self.resolver.is_dir(path) {
            self.record_directory(path.to_path_buf());
        } else if self.resolver.is_file(path) {
            self.data_files.insert(path.to_path_buf());
        } else if let Some(target) = self.extensionless_target(path) {
            self.add_static_module_root(&target);
        }
    }

    /// `fileURLToPath(new URL("./config.json", import.meta.url))` names a local
    /// file without reading it in the same module; packages like `standard` pass
    /// the resulting path to an imported linter. Include an existing non-module
    /// file unless it is the module itself (`fileURLToPath(import.meta.url)`).
    fn static_file_url_asset(&mut self, call: &CallExpression<'_>) {
        if !semantic_util::named_import(
            &call.callee,
            self.semantic,
            "fileURLToPath",
            &["node:url", "url"],
        ) || call.arguments.len() != 1
        {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let base = self
            .path
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf();
        let root = self.package_fallback_root().unwrap_or_else(|| base.clone());
        let path = match static_path::evaluate(
            argument,
            &base,
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        ) {
            static_path::PathEvaluation::Rooted(path) => path,
            static_path::PathEvaluation::Unrooted => {
                self.warn_working_directory_asset(argument);
                return;
            }
            static_path::PathEvaluation::Unknown => return,
        };
        if path == self.path
            || path == root
            || !path.starts_with(&root)
            || !self.resolver.is_file(&path)
            || thinpack_resolve::is_javascript(&path)
        {
            return;
        }
        self.data_files.insert(path);
    }

    /// A filesystem probe of a literal path tail under an unknown base, such as
    /// `existsSync(join(candidate, "proto", "opentelemetry"))`, locates an asset
    /// directory the program walks toward at runtime. When the unknown base is a
    /// parameter whose callers pass a rooted module directory, probe matching
    /// ancestors of that directory and include the existing target directory.
    fn record_fs_probe(&mut self, call: &CallExpression<'a>) {
        if !self.is_fs_call(call, &["existsSync"], &[]) {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        if self.record_looped_fs_probe(call, argument) {
            return;
        }
        let Some(tail) = static_path::relative_path_tail(argument, self.semantic) else {
            return;
        };
        if tail.suffix.as_os_str().is_empty() {
            return;
        }
        let calls = self.call_path_bindings(call.node_id.get(), 4);
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let context = self.path_context();
        let importer_url_stable = self.importer_url_is_stable();
        let bases: BTreeSet<PathBuf> = calls
            .iter()
            .filter_map(|bindings| {
                let argument = bindings.get(&tail.base)?;
                match static_path::evaluate(
                    argument,
                    base,
                    self.semantic,
                    importer_url_stable,
                    context,
                ) {
                    static_path::PathEvaluation::Rooted(path) => Some(path),
                    static_path::PathEvaluation::Unrooted
                    | static_path::PathEvaluation::Unknown => None,
                }
            })
            .collect();
        for base in bases {
            self.record_probed_tail(&base, &tail.suffix);
        }
    }

    /// A probe of a loop variable over a static candidate array, such as
    /// `for (const c of candidates) if (existsSync(c)) return c` or
    /// `if (existsSync(resolve(c, "meta", "_journal.json"))) return c;`.
    /// Each candidate is evaluated independently so cwd or unknown alternatives
    /// stay ignored. An existing directory candidate is included as data, while
    /// an existing non-JavaScript file candidate also includes its asset
    /// directory when it lies strictly inside the package.
    fn record_looped_fs_probe(
        &mut self,
        call: &CallExpression<'a>,
        argument: &Expression<'a>,
    ) -> bool {
        let loops: Vec<&'a ForOfStatement<'a>> = self
            .semantic
            .nodes()
            .ancestors(call.node_id.get())
            .filter_map(|node| match node.kind() {
                AstKind::ForOfStatement(statement) => Some(statement),
                _ => None,
            })
            .collect();
        for statement in loops {
            let Some(symbol) = for_of_binding_symbol(statement) else {
                continue;
            };
            let scoping = self.semantic.scoping();
            if scoping.symbol_is_mutated(symbol)
                || !scoping.symbol_redeclarations(symbol).is_empty()
                || !self.expression_references_symbol(argument, symbol)
            {
                continue;
            }
            let Some(candidates) = self.static_candidate_array(&statement.right) else {
                continue;
            };
            let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
            let importer_url_stable = self.importer_url_is_stable();
            let mut probes = Vec::new();
            {
                let context = self.path_context();
                for candidate in candidates {
                    let static_path::PathEvaluation::Rooted(candidate_path) = static_path::evaluate(
                        candidate,
                        base,
                        self.semantic,
                        importer_url_stable,
                        context,
                    ) else {
                        continue;
                    };
                    let mut bindings = FxHashMap::default();
                    bindings.insert(symbol, candidate);
                    let static_path::PathEvaluation::Rooted(probe_path) =
                        static_path::evaluate_with_bindings(
                            argument,
                            base,
                            self.semantic,
                            &bindings,
                            importer_url_stable,
                            context,
                        )
                    else {
                        continue;
                    };
                    probes.push((candidate_path, probe_path));
                }
            }
            for (candidate_path, probe_path) in probes {
                self.record_candidate_probe(&candidate_path, &probe_path);
            }
            return true;
        }
        false
    }

    fn expression_references_symbol(&self, expression: &Expression<'a>, symbol: SymbolId) -> bool {
        let span = expression.span();
        self.semantic.symbol_references(symbol).any(|reference| {
            let reference_span = self
                .semantic
                .nodes()
                .get_node(reference.node_id())
                .kind()
                .span();
            span.contains_inclusive(reference_span)
        })
    }

    fn static_candidate_array(
        &self,
        expression: &'a Expression<'a>,
    ) -> Option<Vec<&'a Expression<'a>>> {
        let array = match expression.without_parentheses() {
            Expression::ArrayExpression(array) => array,
            Expression::Identifier(identifier) => {
                let symbol = semantic_util::referenced_symbol(identifier, self.semantic.scoping())?;
                let Expression::ArrayExpression(array) =
                    semantic_util::initializer(symbol, self.semantic)?
                else {
                    return None;
                };
                if self.semantic.symbol_references(symbol).any(|reference| {
                    reference.is_write() || reference.flags().is_member_write_target()
                }) {
                    return None;
                }
                array
            }
            _ => return None,
        };
        let candidates = array
            .elements
            .iter()
            .map(|element| element.as_expression())
            .collect::<Option<Vec<_>>>()?;
        (!candidates.is_empty()).then_some(candidates)
    }

    fn record_candidate_probe(&mut self, candidate: &Path, probe: &Path) {
        let boundary = self.package_boundary();
        if !candidate.starts_with(&boundary) || !probe.starts_with(&boundary) {
            return;
        }
        if !self.resolver.is_dir(probe) && !self.resolver.is_file(probe) {
            return;
        }
        if self.resolver.is_dir(candidate) {
            if candidate != boundary {
                self.record_directory(candidate.to_path_buf());
            }
            return;
        }
        if !self.resolver.is_file(candidate) {
            return;
        }
        self.data_files.insert(candidate.to_path_buf());
        if thinpack_resolve::is_javascript(candidate) {
            return;
        }
        let Some(parent) = candidate.parent() else {
            return;
        };
        if parent != boundary && parent.starts_with(&boundary) {
            self.record_directory(parent.to_path_buf());
        }
    }

    fn record_probed_tail(&mut self, base: &Path, suffix: &Path) {
        let boundary = self.package_boundary();
        if !base.starts_with(&boundary) {
            return;
        }
        let mut candidate = base.to_path_buf();
        loop {
            let probe = thinpack_resolve::normalize(&candidate.join(suffix));
            if probe != candidate && probe.starts_with(&boundary) {
                if self.resolver.is_dir(&probe) {
                    self.record_directory(probe);
                    return;
                }
                if self.resolver.is_file(&probe) {
                    self.data_files.insert(probe);
                    return;
                }
            }
            if candidate == boundary {
                break;
            }
            let Some(parent) = candidate.parent() else {
                break;
            };
            if parent == candidate || !parent.starts_with(&boundary) {
                break;
            }
            candidate = parent.to_path_buf();
        }
    }

    /// A rooted module-relative path stored in a binding that names an existing
    /// non-JavaScript payload file, such as a bundled helper executable spawned
    /// through another module. An extensionless binding resolves through Node's
    /// `.js`, `.json`, and `.node` order and joins the module graph as a root.
    fn record_static_value_file(&mut self, expression: &Expression<'a>) {
        if !self.is_module_path_expression(expression, 0) {
            return;
        }
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let root = self.package_boundary();
        let static_path::PathEvaluation::Rooted(path) = static_path::evaluate(
            expression,
            base,
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        ) else {
            return;
        };
        if path == base || path == root || !path.starts_with(&root) {
            return;
        }
        if self.resolver.is_file(&path) {
            if !thinpack_resolve::is_javascript(&path) {
                self.data_files.insert(path);
            }
            return;
        }
        let Some(target) = self.extensionless_target(&path) else {
            return;
        };
        self.add_static_module_root(&target);
    }

    /// Node's extension order for an extensionless executable or module target.
    fn extensionless_target(&self, path: &Path) -> Option<PathBuf> {
        if path.extension().is_some() {
            return None;
        }
        ["js", "json", "node"].into_iter().find_map(|extension| {
            let mut name = path.as_os_str().to_os_string();
            name.push(".");
            name.push(extension);
            let candidate = PathBuf::from(name);
            self.resolver.is_file(&candidate).then_some(candidate)
        })
    }

    fn add_static_module_root(&mut self, path: &Path) {
        self.add(path_specifier(path), false, self.try_depth > 0, false);
    }

    /// Whether an argument has the shape of a string path helper result or a
    /// binding to one. A `URL` object is a path-like value but not evidence that
    /// another function reads it as a file, so argument scanning skips `new
    /// URL(...)` bindings and leaves arbitrary call results to evaluation.
    fn is_module_path_expression(&self, expression: &Expression<'_>, depth: u8) -> bool {
        if depth > 8 {
            return false;
        }
        match expression.without_parentheses() {
            Expression::CallExpression(_) | Expression::BinaryExpression(_) => true,
            Expression::LogicalExpression(logical) => {
                self.is_module_path_expression(&logical.left, depth + 1)
                    || self.is_module_path_expression(&logical.right, depth + 1)
            }
            Expression::Identifier(identifier) => {
                if identifier.name == "__dirname" || identifier.name == "import.meta" {
                    return true;
                }
                let Some(symbol) =
                    semantic_util::referenced_symbol(identifier, self.semantic.scoping())
                else {
                    return false;
                };
                semantic_util::initializer(symbol, self.semantic).is_some_and(|initializer| {
                    self.is_module_path_expression(initializer, depth + 1)
                })
            }
            _ => false,
        }
    }

    /// A dependency package root obtained through
    /// `path.dirname(require.resolve("<package>"))` is a directory the program can
    /// enumerate for runtime assets (Node-RED scans its nodes package this way).
    /// Record that package root as data when the program stores it on an object
    /// property or binding; specific files and assembled paths still use the
    /// ordinary static-asset rules.
    fn record_package_root(&mut self, expression: &Expression<'a>) {
        let Some(root) = self.package_root_directory(expression) else {
            return;
        };
        self.record_directory(root);
    }

    fn package_root_directory(&self, expression: &Expression<'a>) -> Option<PathBuf> {
        let Expression::CallExpression(call) = expression.without_parentheses() else {
            return None;
        };
        let callee = match call.callee.without_parentheses() {
            Expression::Identifier(identifier) => identifier.name.as_str(),
            Expression::StaticMemberExpression(member) => member.property.name.as_str(),
            _ => return None,
        };
        if callee != "dirname" {
            return None;
        }
        let argument = call
            .arguments
            .first()?
            .as_expression()?
            .without_parentheses();
        let Expression::CallExpression(resolve) = argument else {
            return None;
        };
        let Expression::StaticMemberExpression(member) = resolve.callee.without_parentheses()
        else {
            return None;
        };
        if member.property.name != "resolve"
            || !require::is_runtime_require(&member.object, self.semantic)
        {
            return None;
        }
        let Expression::StringLiteral(specifier) = resolve
            .arguments
            .first()?
            .as_expression()?
            .without_parentheses()
        else {
            return None;
        };
        let specifier = specifier.value.as_str()?;
        if !pkg_util::is_package_specifier(specifier) || specifier.ends_with("/package.json") {
            return None;
        }
        let conditions = Conditions::with_custom(false, self.custom_conditions);
        let resolved = self
            .resolver
            .resolve_path_with_conditions(specifier, self.path, conditions)
            .ok()?;
        let root = resolved.parent()?.to_path_buf();
        (thinpack_resolve::is_under_node_modules(&root)
            && self.resolver.is_dir(&root)
            && self.resolver.is_file(&root.join("package.json")))
        .then_some(root)
    }

    fn record_discovery_call(&mut self, call: &CallExpression<'a>) {
        self.record_yargs_command_dir(call);
        self.record_require_directory(call);
        self.record_node_gyp_build(call);
        self.record_node_pre_gyp(call);
        self.record_bindings(call);
        self.record_require_addon(call);
    }

    /// yargs resolves a relative `commandDir` argument against the module that
    /// called it and loads direct `.js` files by default. Literal options can
    /// add extensions or recursion.
    fn record_yargs_command_dir(&mut self, call: &CallExpression<'a>) {
        if !discovery::is_yargs_command_dir(call, self.semantic) {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let Some(directory) = static_path::evaluate_from_base(
            argument,
            base,
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        ) else {
            return;
        };
        let options = directory_options(call.arguments.get(1).and_then(Argument::as_expression));
        let extensions = options.extensions.unwrap_or_else(|| vec!["js".to_owned()]);
        self.record_command_directory(
            directory,
            &extensions,
            options.recurse.unwrap_or(false),
            "yargs `commandDir(...)`",
        );
    }

    /// Direct require-directory calls take a relative directory and optional
    /// loader options; its defaults recurse and load `.js` and `.json` files.
    fn record_require_directory(&mut self, call: &CallExpression<'a>) {
        if !discovery::is_require_directory_call(call, self.semantic) {
            return;
        }
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let module_argument = call
            .arguments
            .first()
            .and_then(Argument::as_expression)
            .filter(|argument| self.is_commonjs_module(argument));
        let second = call.arguments.get(1).and_then(Argument::as_expression);
        let (path_argument, options_argument) = if module_argument.is_some()
            && second.is_some_and(|argument| {
                matches!(
                    argument.without_parentheses(),
                    Expression::ObjectExpression(_)
                )
            }) {
            (None, second)
        } else {
            (
                second,
                call.arguments.get(2).and_then(Argument::as_expression),
            )
        };
        let directory = match path_argument {
            Some(argument) => static_path::evaluate_from_base(
                argument,
                base,
                self.semantic,
                self.importer_url_is_stable(),
                self.path_context(),
            ),
            None => module_argument.map(|_| base.to_path_buf()),
        };
        let Some(directory) = directory else {
            return;
        };
        let options = directory_options(options_argument);
        let extensions = options
            .extensions
            .unwrap_or_else(|| vec!["js".to_owned(), "json".to_owned()]);
        self.record_command_directory(
            directory,
            &extensions,
            options.recurse.unwrap_or(true),
            "require-directory",
        );
    }

    fn is_commonjs_module(&self, expression: &Expression<'_>) -> bool {
        matches!(
            expression.without_parentheses(),
            Expression::Identifier(identifier)
                if identifier.name == "module"
                    && semantic_util::referenced_symbol(identifier, self.semantic.scoping()).is_none()
        )
    }

    fn record_command_directory(
        &mut self,
        directory: PathBuf,
        extensions: &[String],
        recurse: bool,
        description: &str,
    ) {
        if !self.resolver.is_dir(&directory) {
            if self.try_depth == 0 && self.conditional_depth == 0 {
                self.warnings.push(Warning {
                    message: format!(
                        "{}: {description} directory {} does not exist; the app must handle the error",
                        self.path.display(),
                        directory.display()
                    ),
                    strict: false,
                });
            }
            return;
        }
        if recurse {
            let dirs = if self.try_depth > 0 {
                &mut self.guarded_dirs
            } else {
                &mut self.static_dirs
            };
            let filter =
                StaticDir::extensions(extensions.iter().map(String::as_str)).case_insensitive();
            record_static_dir(dirs, directory, filter);
            return;
        }
        let Ok(entries) = self.fs.read_dir(&directory) else {
            return;
        };
        let optional = self.try_depth > 0;
        let mut files: Vec<PathBuf> = entries
            .into_iter()
            .filter(|path| self.resolver.is_file(path) && path_matches_extensions(path, extensions))
            .collect();
        files.sort();
        for path in files {
            self.add(path_specifier(&path), false, optional, false);
        }
    }

    /// `node-gyp-build` searches `build/Release`, `build/Debug`, and then
    /// `prebuilds/<platform>-<arch>` for the target runtime. Pack only the
    /// winning addon for this pack target and leave other platform binaries out.
    fn record_node_gyp_build(&mut self, call: &CallExpression<'a>) {
        if !discovery::is_node_gyp_build_call(call, self.semantic) {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let Some(root) =
            static_path::evaluate_rooted(argument, base, self.semantic, self.path_context())
        else {
            return;
        };
        if !self.resolver.is_dir(&root) {
            if self.try_depth == 0 && self.conditional_depth == 0 {
                self.warnings.push(Warning {
                    message: format!(
                        "{}: node-gyp-build directory {} does not exist; the app must handle the error or add it with `--include <path>`",
                        self.path.display(),
                        root.display()
                    ),
                    strict: false,
                });
            }
            return;
        }
        let optional = self.try_depth > 0;
        let mut selected = None;
        for directory in [root.join("build/Release"), root.join("build/Debug")] {
            if let Ok(entries) = self.fs.read_dir(&directory)
                && let Some(path) = prebuild::select_build_addon(&entries, self.target, self.fs)
            {
                selected = Some(path);
                break;
            }
        }
        let prebuilds = root.join("prebuilds");
        if selected.is_none()
            && let Ok(entries) = self.fs.read_dir(&prebuilds)
            && let Some(directory) = prebuild::select_prebuild_directory(&entries, self.target)
            && let Ok(files) = self.fs.read_dir(&directory)
        {
            selected = prebuild::select_prebuild_file(&files, self.target);
        }
        if let Some(path) = selected {
            self.add(path_specifier(&path), false, optional, false);
        } else if self.try_depth == 0 && self.conditional_depth == 0 {
            let (platform, arch) = (self.target.os, self.target.arch);
            let expected = prebuilds.join(format!("{platform}-{arch}"));
            self.warnings.push(Warning {
                message: format!(
                    "{}: node-gyp-build directory {} has no native addon for {platform}-{arch}; add {} with `--include <path>` or `--asset <path>`",
                    self.path.display(),
                    root.display(),
                    expected.display()
                ),
                strict: false,
            });
        }
    }

    /// `node-pre-gyp` (`@mapbox/node-pre-gyp`) locates a native addon from the
    /// `"binary"` field of a package's `package.json` or under `lib/binding/`.
    /// Pack only the target-compatible addon.
    fn record_node_pre_gyp(&mut self, call: &CallExpression<'a>) {
        if !discovery::is_node_pre_gyp_find_call(call, self.semantic) {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let Some(target_path) =
            static_path::evaluate_rooted(argument, base, self.semantic, self.path_context())
        else {
            return;
        };
        let (root, manifest_path) = if target_path
            .file_name()
            .is_some_and(|name| name == "package.json")
        {
            let Some(root) = target_path.parent() else {
                return;
            };
            (root.to_path_buf(), target_path)
        } else {
            let manifest_path = target_path.join("package.json");
            (target_path, manifest_path)
        };
        let Ok(Some(bytes)) = self.resolver.manifest_bytes(&manifest_path) else {
            return;
        };
        let Some(parsed) = manifest::parse(&bytes) else {
            return;
        };
        let optional = self.try_depth > 0;
        if let Some(path) =
            prebuild::select_node_pre_gyp_addon(&root, parsed.binary.as_ref(), self.target, self.fs)
        {
            self.add(path_specifier(&path), false, optional, false);
        } else if self.try_depth == 0 && self.conditional_depth == 0 {
            let (platform, arch) = (self.target.os, self.target.arch);
            self.warnings.push(Warning {
                message: format!(
                    "{}: node-pre-gyp package {} has no native addon for {platform}-{arch}; add it with `--include <path>` or `--asset <path>`",
                    self.path.display(),
                    root.display(),
                ),
                strict: false,
            });
        }
    }

    /// `bindings` searches the calling package's build directories and
    /// node-pre-gyp layouts for a named `.node` file. Pack only the first
    /// target-compatible addon.
    fn record_bindings(&mut self, call: &CallExpression<'a>) {
        if !discovery::is_bindings_call(call, self.semantic) {
            return;
        }
        let Some(binding) = call
            .arguments
            .first()
            .and_then(Argument::as_expression)
            .and_then(|argument| semantic_util::static_string(argument, self.semantic))
        else {
            return;
        };
        let Some(root) = bindings_package_root(self.path, self.resolver) else {
            return;
        };
        let optional = self.try_depth > 0;
        if let Some(path) = prebuild::select_bindings_addon(&root, &binding, self.target, self.fs) {
            self.add(path_specifier(&path), false, optional, false);
        } else if self.try_depth == 0 && self.conditional_depth == 0 {
            let (platform, arch) = (self.target.os, self.target.arch);
            self.warnings.push(Warning {
                message: format!(
                    "{}: bindings package {} has no native addon `{binding}` for {platform}-{arch}; add it with `--include <path>` or `--asset <path>`",
                    self.path.display(),
                    root.display(),
                ),
                strict: false,
            });
        }
    }

    /// `require-addon` / `bare-addon-resolve` search a package's
    /// `prebuilds/<platform>-<arch>` directory for the package-named addon.
    /// Pack only the prebuild selected for the target runtime.
    fn record_require_addon(&mut self, call: &CallExpression<'a>) {
        if !discovery::is_require_addon_call(call, self.semantic, self.require_addon) {
            return;
        }
        let Some(specifier) = call
            .arguments
            .first()
            .and_then(Argument::as_expression)
            .and_then(|argument| semantic_util::static_string(argument, self.semantic))
        else {
            return;
        };
        let Some(parent) = call.arguments.get(1).and_then(Argument::as_expression) else {
            return;
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let Some(parent) = static_path::evaluate(
            parent,
            base,
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        )
        .rooted() else {
            return;
        };
        let Some(root) = require_addon_directory(&specifier, &parent) else {
            return;
        };
        let manifest_path = root.join("package.json");
        if !self.resolver.is_file(&manifest_path) {
            return;
        }
        let Ok(Some(bytes)) = self.resolver.manifest_bytes(&manifest_path) else {
            return;
        };
        let Some((package, version)) = manifest::package_identity(&bytes) else {
            return;
        };
        let optional = self.try_depth > 0;
        if let Some(path) = prebuild::select_require_addon_prebuild(
            &root,
            &package,
            version.as_deref(),
            self.target,
            self.fs,
        ) {
            self.add(path_specifier(&path), false, optional, false);
        } else if self.try_depth == 0 && self.conditional_depth == 0 {
            let (platform, arch) = (self.target.os, self.target.arch);
            let expected = root.join("prebuilds").join(format!("{platform}-{arch}"));
            self.warnings.push(Warning {
                message: format!(
                    "{}: require-addon package {} has no native addon for {platform}-{arch}; add {} with `--include <path>` or `--asset <path>`",
                    self.path.display(),
                    root.display(),
                    expected.display()
                ),
                strict: false,
            });
        }
    }

    /// Whether `call` invokes a requested operation through a proven `fs`
    /// binding, including named imports and aliases.
    fn is_fs_call(&self, call: &CallExpression<'_>, direct: &[&str], promises: &[&str]) -> bool {
        let callee = ast_util::call_callee(&call.callee);
        let Some(member) = callee.as_member_expression() else {
            return direct.iter().any(|name| {
                require::named_binding(callee, self.semantic, name, &["fs", "node:fs"])
            }) || promises.iter().any(|name| {
                require::named_binding(
                    callee,
                    self.semantic,
                    name,
                    &["fs/promises", "node:fs/promises"],
                )
            });
        };
        let Some(property) = member
            .static_property_name()
            .and_then(oxc_str::JSStr::as_str)
        else {
            return false;
        };
        if direct.contains(&property) && self.is_fs_module(member.object(), false) {
            return true;
        }
        if !promises.contains(&property) {
            return false;
        }
        if let Expression::StaticMemberExpression(promise_namespace) =
            member.object().without_parentheses()
            && promise_namespace.property.name == "promises"
            && self.is_fs_module(&promise_namespace.object, false)
        {
            return true;
        }
        self.is_fs_module(member.object(), true)
    }

    /// Whether `expression` is the `fs` module (or `fs/promises` when allowed),
    /// including TypeScript's default-interop wrapper around it.
    fn is_fs_module(&self, expression: &Expression<'_>, allow_promises: bool) -> bool {
        let Some(source) = require::module_source(expression, self.semantic) else {
            return false;
        };
        match source {
            "fs" | "node:fs" => true,
            "fs/promises" | "node:fs/promises" => allow_promises,
            _ => false,
        }
    }

    fn static_path_argument(&mut self, call: &CallExpression<'_>) -> Option<PathBuf> {
        let expression = call.arguments.first().and_then(Argument::as_expression)?;
        let evaluation = static_path::evaluate(
            expression,
            self.path.parent().unwrap_or_else(|| Path::new("/")),
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        );
        match evaluation {
            static_path::PathEvaluation::Rooted(path) => Some(path),
            static_path::PathEvaluation::Unrooted => {
                self.warn_working_directory_asset(expression);
                None
            }
            static_path::PathEvaluation::Unknown => None,
        }
    }
}

fn for_of_binding_symbol(statement: &ForOfStatement<'_>) -> Option<SymbolId> {
    let ForStatementLeft::VariableDeclaration(declaration) = &statement.left else {
        return None;
    };
    let [declarator] = declaration.declarations.as_slice() else {
        return None;
    };
    if declarator.init.is_some() {
        return None;
    }
    let BindingPattern::BindingIdentifier(binding) = &declarator.id else {
        return None;
    };
    binding.symbol_id.get()
}

fn collect_pino_logger_options<'a>(expression: &'a Expression<'a>, targets: &mut BTreeSet<String>) {
    match expression.without_parentheses() {
        Expression::ObjectExpression(object) => {
            for entry in &object.properties {
                let ObjectPropertyKind::ObjectProperty(property) = entry else {
                    continue;
                };
                if !property.key.is_computed()
                    && ast_util::property_key(&property.key) == Some("transport")
                {
                    collect_transport_config(&property.value, targets);
                }
            }
        }
        Expression::ConditionalExpression(branch) => {
            collect_pino_logger_options(&branch.consequent, targets);
            collect_pino_logger_options(&branch.alternate, targets);
        }
        Expression::LogicalExpression(logical) => {
            collect_pino_logger_options(&logical.left, targets);
            collect_pino_logger_options(&logical.right, targets);
        }
        _ => {}
    }
}

fn collect_transport_config<'a>(expression: &'a Expression<'a>, targets: &mut BTreeSet<String>) {
    match expression.without_parentheses() {
        Expression::ObjectExpression(object) => {
            for entry in &object.properties {
                let ObjectPropertyKind::ObjectProperty(property) = entry else {
                    continue;
                };
                if property.key.is_computed() {
                    continue;
                }
                match ast_util::property_key(&property.key) {
                    Some("target") => collect_transport_target_strings(&property.value, targets),
                    Some("targets" | "pipeline") => {
                        collect_transport_entries(&property.value, targets);
                    }
                    _ => {}
                }
            }
        }
        Expression::ConditionalExpression(branch) => {
            collect_transport_config(&branch.consequent, targets);
            collect_transport_config(&branch.alternate, targets);
        }
        Expression::LogicalExpression(logical) => {
            collect_transport_config(&logical.left, targets);
            collect_transport_config(&logical.right, targets);
        }
        _ => {}
    }
}

fn collect_transport_entries<'a>(expression: &'a Expression<'a>, targets: &mut BTreeSet<String>) {
    match expression.without_parentheses() {
        Expression::ArrayExpression(array) => {
            for element in &array.elements {
                if let Some(expression) = element.as_expression() {
                    collect_transport_entries(expression, targets);
                }
            }
        }
        Expression::ConditionalExpression(branch) => {
            collect_transport_entries(&branch.consequent, targets);
            collect_transport_entries(&branch.alternate, targets);
        }
        Expression::LogicalExpression(logical) => {
            collect_transport_entries(&logical.left, targets);
            collect_transport_entries(&logical.right, targets);
        }
        _ => collect_transport_config(expression, targets),
    }
}

fn collect_transport_target_strings<'a>(
    expression: &'a Expression<'a>,
    targets: &mut BTreeSet<String>,
) {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => {
            if let Some(target) = literal.value.as_str() {
                targets.insert(target.to_owned());
            }
        }
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
            if let Some(target) = template
                .quasis
                .first()
                .and_then(|quasi| quasi.value.cooked)
                .and_then(oxc_str::JSStr::as_str)
            {
                targets.insert(target.to_owned());
            }
        }
        Expression::ConditionalExpression(branch) => {
            collect_transport_target_strings(&branch.consequent, targets);
            collect_transport_target_strings(&branch.alternate, targets);
        }
        Expression::LogicalExpression(logical) => {
            collect_transport_target_strings(&logical.left, targets);
            collect_transport_target_strings(&logical.right, targets);
        }
        _ => {}
    }
}

/// Declaration files named by a literal beside the importer are payload data.
fn sibling_declaration(
    importer: &Path,
    resolver: &Resolver<'_>,
    literal: &StringLiteral<'_>,
) -> Option<PathBuf> {
    let name = Path::new(literal.value.as_str()?);
    if !thinpack_resolve::is_declaration(name) || name.file_name()? != name.as_os_str() {
        return None;
    }
    let path = importer
        .parent()
        .unwrap_or_else(|| Path::new("/"))
        .join(name);
    resolver.is_file(&path).then_some(path)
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
                    &format!(
                        "{}: `import(...)` with a non-literal argument cannot be analyzed",
                        self.path.display()
                    ),
                    "add computed local files with `--include <path>` (relative to the project root)",
                    true,
                    require::is_package_local_target(source, self.semantic),
                );
            }
        }
        walk_js::walk_import_expression(self, expression);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if self.call_triggers.assets {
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
        self.data_files
            .extend(sibling_declaration(self.path, self.resolver, literal));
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
