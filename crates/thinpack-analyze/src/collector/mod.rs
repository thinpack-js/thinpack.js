//! Per-module AST and semantic extraction of specifiers, assets, static
//! directories, worker entries, and warnings.

mod assets;
mod ecosystem;
mod fs_probes;
mod intl;
mod require_calls;
mod workers;

use std::borrow::Cow;
use std::cell::{Cell, OnceCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use aho_corasick::AhoCorasick;
use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, ArrowFunctionExpression, AssignmentExpression, AssignmentOperator, AssignmentTarget,
    AssignmentTargetProperty, BinaryOperator, BindingPattern, CallExpression,
    ComputedMemberExpression, ConditionalExpression, ExportAllDeclaration, ExportFromDeclaration,
    Expression, FormalParameters, IdentifierReference, IfStatement, ImportDeclaration,
    ImportExpression, ImportMeta, LogicalExpression, LogicalOperator, NewExpression,
    ObjectExpression, ObjectProperty, Program, PropertyKey, StaticMemberExpression, StringLiteral,
    TryStatement, UnaryExpression, UnaryOperator, VariableDeclarator, WhileStatement,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{IsGlobalReference, Semantic, SemanticBuilder, SymbolId};
use oxc_span::{GetSpan, Span};
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{FileSystem, Format, Resolver};

use crate::cache::{ModuleCache, ModuleSyntax, ScratchAllocator};
use crate::{
    CapabilityReason, CapabilityReasons, ParsedModule, Reach, Specifiers, StaticDir, Usage,
    WalkOutput, Warning, ast_util, const_eval, constants, discovery, js_string, manifest, pkg_util,
    record_static_dir, require, semantic_util, static_path,
};

const FLAG_MODULE_LOADS: u16 = 1 << 0;
const FLAG_HAS_IMPORT: u16 = 1 << 1;
const FLAG_HAS_REQUIRE: u16 = 1 << 2;
const FLAG_ASSET_CALLS: u16 = 1 << 3;
const FLAG_MODULE_PATHS: u16 = 1 << 4;
const FLAG_DISCOVERY: u16 = 1 << 5;
const FLAG_CAPABILITY_GLOBAL: u16 = 1 << 6;
const FLAG_FULL_NODES: u16 = 1 << 7;
const FLAG_FUNCTION: u16 = 1 << 8;
const FLAG_IMPORT_LAZY: u16 = 1 << 9;
const FLAG_REQUIRE_ADDON: u16 = 1 << 10;
const FLAG_CREATE_REQUIRE: u16 = 1 << 11;
const FLAG_TYPEOF: u16 = 1 << 12;
const FLAG_THREADS: u16 = 1 << 13;
const FLAG_ALL: u16 = (1 << 14) - 1;

struct SourceScanner {
    matcher: AhoCorasick,
    flags: Vec<u16>,
}

static SOURCE_SCANNER: LazyLock<SourceScanner> = LazyLock::new(|| {
    let mut table: BTreeMap<&str, u16> = BTreeMap::new();
    let mut register = |patterns: &[&'static str], flag: u16| {
        for &pattern in patterns {
            *table.entry(pattern).or_default() |= flag;
        }
    };

    register(&["require"], FLAG_MODULE_LOADS | FLAG_HAS_REQUIRE);
    register(&["import"], FLAG_MODULE_LOADS | FLAG_HAS_IMPORT);
    register(&["getBuiltinModule"], FLAG_MODULE_LOADS);
    register(
        &["readFile", "createReadStream", "readdir"],
        FLAG_ASSET_CALLS,
    );
    register(&["__dirname"], FLAG_MODULE_PATHS);
    register(&["import.meta"], FLAG_MODULE_PATHS | FLAG_FULL_NODES);
    register(
        &[
            "commandDir",
            "require-directory",
            "node-gyp-build",
            "node-pre-gyp",
            "'bindings'",
            "\"bindings\"",
            "prebuild-install",
        ],
        FLAG_DISCOVERY,
    );
    register(&["require-addon"], FLAG_DISCOVERY | FLAG_REQUIRE_ADDON);
    for module in thinpack_caps::MODULES {
        register(module.globals, FLAG_CAPABILITY_GLOBAL);
    }
    register(
        &[
            "globalThis",
            "global",
            "self",
            "TextDecoder",
            "toLocaleString",
            "toLocaleDateString",
            "toLocaleTimeString",
            "localeCompare",
        ],
        FLAG_CAPABILITY_GLOBAL,
    );
    register(
        &["CompressionStream", "DecompressionStream", "dlopen"],
        FLAG_CAPABILITY_GLOBAL | FLAG_FULL_NODES,
    );
    register(&["process.platform", "process.arch"], FLAG_FULL_NODES);
    // BroadcastChannel, MessageChannel and MessagePort select worker_threads as globals.
    register(
        &[
            "worker_threads",
            "Worker",
            "BroadcastChannel",
            "MessageChannel",
            "MessagePort",
            ".resolve",
            "eval",
        ],
        FLAG_FULL_NODES,
    );
    register(&["Function"], FLAG_FULL_NODES | FLAG_FUNCTION);
    register(&["createRequire"], FLAG_FULL_NODES | FLAG_CREATE_REQUIRE);
    register(&["import-lazy"], FLAG_FULL_NODES | FLAG_IMPORT_LAZY);
    register(&["typeof"], FLAG_TYPEOF);
    register(&["threads"], FLAG_THREADS);

    let (patterns, flags): (Vec<&str>, Vec<u16>) = table.into_iter().unzip();
    let matcher = AhoCorasick::new(patterns).expect("static source pre-scanner builds");
    SourceScanner { matcher, flags }
});

#[derive(Clone, Copy)]
struct SourceScan {
    bits: u16,
}

impl SourceScan {
    fn scan(source: &str) -> Self {
        // Escaped identifiers and string literals can hide any trigger name.
        if has_ident_or_string_escape(source) {
            return Self { bits: FLAG_ALL };
        }
        let scanner = &*SOURCE_SCANNER;
        let mut bits = 0u16;
        for matched in scanner.matcher.find_overlapping_iter(source) {
            bits |= scanner.flags[matched.pattern().as_usize()];
            if bits == FLAG_ALL {
                break;
            }
        }
        Self { bits }
    }

    const fn has(self, flag: u16) -> bool {
        (self.bits & flag) != 0
    }

    const fn may_export_require_wrapper(self) -> bool {
        self.has(FLAG_CREATE_REQUIRE) || (self.has(FLAG_TYPEOF) && self.has(FLAG_HAS_REQUIRE))
    }

    const fn needs_specifier_collection(self) -> bool {
        self.has(
            FLAG_MODULE_LOADS
                | FLAG_ASSET_CALLS
                | FLAG_MODULE_PATHS
                | FLAG_DISCOVERY
                | FLAG_CAPABILITY_GLOBAL,
        )
    }
}

/// Per-pass shared lookup resources passed into single-module collection.
#[derive(Clone, Copy)]
pub(crate) struct CollectContext<'a> {
    pub(crate) fs: &'a dyn FileSystem,
    pub(crate) is_host_fs: bool,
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

fn has_ident_or_string_escape(source: &str) -> bool {
    let bytes = source.as_bytes();
    let mut index = 0;
    while let Some(offset) = bytes[index..].iter().position(|&byte| byte == b'\\') {
        let backslash = index + offset;
        let Some(&next) = bytes.get(backslash + 1) else {
            break;
        };
        match next {
            b'u' | b'x' | b'\n' | b'\r' | b'0'..=b'7' => return true,
            // Skip escaped backslashes so `\\u` does not look like `\u`.
            b'\\' => index = backslash + 2,
            _ => index = backslash + 1,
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
) -> (ParsedModule, FxHashSet<String>) {
    let CollectContext {
        fs,
        is_host_fs,
        resolver,
        custom_conditions,
        modules,
        target,
    } = context;
    let scan = SourceScan::scan(program.source_text);
    let module_loads = scan.has(FLAG_MODULE_LOADS);
    let asset_calls = scan.has(FLAG_ASSET_CALLS);
    let module_paths = scan.has(FLAG_MODULE_PATHS);
    let discovery_calls = scan.has(FLAG_DISCOVERY);
    let call_triggers = CallTriggers {
        discovery: discovery_calls,
        assets: asset_calls,
        module_paths,
    };

    if !scan.needs_specifier_collection() {
        return (
            StaticSpecifiers::collect(&program, detected, path, resolver, &mut output.data_files),
            FxHashSet::default(),
        );
    }

    let full_nodes = discovery_calls
        || asset_calls
        || module_paths
        || scan.has(FLAG_FULL_NODES)
        || needs_full_nodes(&program);
    let builder = SemanticBuilder::new();
    let builder = if full_nodes {
        builder.with_build_nodes(true)
    } else {
        builder
    };
    let semantic = builder.build(&program).semantic;
    let require_exports = if full_nodes && scan.may_export_require_wrapper() {
        require::exported_require_wrappers(&program, &semantic)
    } else {
        FxHashSet::default()
    };
    let late_import_bindings = if full_nodes && module_loads && scan.has(FLAG_FUNCTION) {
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
    let lazy_require_bindings = if full_loads && scan.has(FLAG_IMPORT_LAZY) {
        require::lazy_require_bindings(&semantic)
    } else {
        FxHashSet::default()
    };
    let require_addon = discovery_calls
        && scan.has(FLAG_REQUIRE_ADDON)
        && discovery::assigns_require_addon(&semantic);
    let base = path.parent().unwrap_or_else(|| Path::new("/"));
    let mut collector = SpecifierCollector {
        path,
        base,
        package_fallback_root: OnceCell::new(),
        package_boundary: OnceCell::new(),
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
            (!module_loads || !scan.has(FLAG_HAS_IMPORT)).then_some(true),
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
        path_properties: None,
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
        capability_reasons: &mut output.capability_reasons,
        dead_spans: Vec::new(),
        static_dirs: BTreeMap::new(),
        guarded_dirs: BTreeMap::new(),
        bin_selections: BTreeMap::new(),
        fs,
        is_host_fs,
        resolver,
        custom_conditions,
        target,
    };
    collector.visit_program(&program);
    collector.finalize_asset_warnings();
    if full_nodes {
        collector.record_worker_modules(scan.has(FLAG_THREADS));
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

fn needs_full_nodes(program: &Program<'_>) -> bool {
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
        self.full_nodes |= matches!(
            declaration.source.value.as_str(),
            Some("pino" | "process" | "node:process")
        );
        walk_js::walk_import_declaration(self, declaration);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if !call.arguments.is_empty() && intl::is_locale_method_name(&call.callee) {
            self.full_nodes = true;
            return;
        }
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

    fn visit_computed_member_expression(&mut self, member: &ComputedMemberExpression<'a>) {
        if is_global_object_candidate(&member.object)
            && ast_util::literal_string(&member.expression).is_none()
        {
            self.full_nodes = true;
            return;
        }
        walk_js::walk_computed_member_expression(self, member);
    }

    fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
        if let Some(init) = declarator.init.as_ref() {
            if is_global_object_candidate(init) {
                match &declarator.id {
                    BindingPattern::BindingIdentifier(_) => {
                        self.full_nodes = true;
                        return;
                    }
                    BindingPattern::ObjectPattern(pattern)
                        if pattern.properties.iter().any(|property| {
                            property.key.is_computed()
                                && property
                                    .key
                                    .as_expression()
                                    .and_then(literal_string_expr)
                                    .is_none()
                        }) =>
                    {
                        self.full_nodes = true;
                        return;
                    }
                    _ => {}
                }
            }
            if matches!(
                init.without_parentheses(),
                Expression::Identifier(ident) if ident.name == "process"
            ) && matches!(declarator.id, BindingPattern::ObjectPattern(_))
            {
                self.full_nodes = true;
                return;
            }
        }
        walk_js::walk_variable_declarator(self, declarator);
    }

    fn visit_assignment_expression(&mut self, assignment: &AssignmentExpression<'a>) {
        if assignment.operator == AssignmentOperator::Assign
            && is_global_object_candidate(&assignment.right)
            && let AssignmentTarget::ObjectAssignmentTarget(pattern) = &assignment.left
            && pattern.properties.iter().any(|property| match property {
                AssignmentTargetProperty::AssignmentTargetPropertyProperty(prop) => {
                    prop.name.is_computed()
                        && prop
                            .name
                            .as_expression()
                            .and_then(literal_string_expr)
                            .is_none()
                }
                AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(_) => false,
            })
        {
            self.full_nodes = true;
            return;
        }
        walk_js::walk_assignment_expression(self, assignment);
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

fn is_global_object_candidate(expression: &Expression<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(ident) => semantic_util::is_global_object_name(ident.name.as_str()),
        Expression::StaticMemberExpression(member) => {
            semantic_util::is_global_object_name(member.property.name.as_str())
                && is_global_object_candidate(&member.object)
        }
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression)
                .is_some_and(semantic_util::is_global_object_name)
                && is_global_object_candidate(&member.object)
        }
        Expression::LogicalExpression(logical) => {
            is_global_object_candidate(&logical.left) || is_global_object_candidate(&logical.right)
        }
        Expression::ConditionalExpression(cond) => {
            is_global_object_candidate(&cond.consequent)
                || is_global_object_candidate(&cond.alternate)
        }
        _ => false,
    }
}

fn destructuring_property_key<'a>(key: &'a PropertyKey<'a>) -> Option<Cow<'a, str>> {
    if let Some(name) = ast_util::property_key(key) {
        return Some(Cow::Borrowed(name));
    }
    key.as_expression()
        .and_then(literal_string_expr)
        .map(Cow::Owned)
}

/// Evaluates string literals, expressionless templates, and literal string
/// concatenations (`'fet' + 'ch'`) without requiring `semantic.nodes()`.
fn literal_string_expr(expression: &Expression<'_>) -> Option<String> {
    if let Some(value) = ast_util::literal_string(expression) {
        return Some(value.to_owned());
    }
    if let Expression::BinaryExpression(binary) = expression.without_parentheses()
        && binary.operator == BinaryOperator::Addition
    {
        let left = literal_string_expr(&binary.left)?;
        let right = literal_string_expr(&binary.right)?;
        return Some(left + &right);
    }
    None
}

/// The global an expression names, either bare or through `globalThis`/`global`/`self`.
fn global_name<'a>(expression: &'a Expression<'_>) -> Option<&'a str> {
    match expression.without_parentheses() {
        Expression::Identifier(identifier) => Some(identifier.name.as_str()),
        Expression::StaticMemberExpression(member)
            if is_global_object_candidate(&member.object) =>
        {
            Some(member.property.name.as_str())
        }
        Expression::ComputedMemberExpression(member)
            if is_global_object_candidate(&member.object) =>
        {
            ast_util::literal_string(&member.expression)
        }
        _ => None,
    }
}

/// Whether `specifier` targets a dynamic Node-API native addon loader package.
pub(crate) fn is_native_addon_loader_package(specifier: &str) -> bool {
    matches!(
        thinpack_resolve::package_name(specifier),
        "node-gyp-build"
            | "node-pre-gyp"
            | "@mapbox/node-pre-gyp"
            | "bindings"
            | "require-addon"
            | "prebuild-install"
    )
}

fn stream_web_compression_name(name: &str) -> Option<&'static str> {
    match name {
        "CompressionStream" => Some("CompressionStream"),
        "DecompressionStream" => Some("DecompressionStream"),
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
    full_nodes: bool,
) -> Option<&'static str> {
    match expression.without_parentheses() {
        Expression::Identifier(identifier)
            if identifier.is_global_reference(semantic.scoping()) =>
        {
            text_decoder_global_name(identifier.name.as_str())
        }
        Expression::StaticMemberExpression(member)
            if is_global_object_with_aliases(&member.object, semantic, full_nodes) =>
        {
            text_decoder_global_name(member.property.name.as_str())
        }
        Expression::ComputedMemberExpression(member)
            if is_global_object_with_aliases(&member.object, semantic, full_nodes) =>
        {
            let name = literal_string_expr(&member.expression).or_else(|| {
                full_nodes
                    .then(|| semantic_util::static_string(&member.expression, semantic))
                    .flatten()
            })?;
            text_decoder_global_name(&name)
        }
        _ => None,
    }
}

fn is_global_object_with_aliases(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
) -> bool {
    is_global_object_inner(expression, semantic, full_nodes, &mut FxHashSet::default())
}

fn is_global_object_inner(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
    visiting: &mut FxHashSet<SymbolId>,
) -> bool {
    if semantic_util::is_global_object(expression, semantic) {
        return true;
    }
    if !full_nodes {
        return false;
    }
    match expression.without_parentheses() {
        Expression::Identifier(identifier) => {
            let Some(symbol) = semantic_util::referenced_symbol(identifier, semantic.scoping())
            else {
                return false;
            };
            if !visiting.insert(symbol) {
                return false;
            }
            let result = semantic_util::initializer(symbol, semantic)
                .is_some_and(|init| is_global_object_inner(init, semantic, full_nodes, visiting));
            visiting.remove(&symbol);
            result
        }
        Expression::StaticMemberExpression(member) => {
            semantic_util::is_global_object_name(member.property.name.as_str())
                && is_global_object_inner(&member.object, semantic, full_nodes, visiting)
        }
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression)
                .is_some_and(semantic_util::is_global_object_name)
                && is_global_object_inner(&member.object, semantic, full_nodes, visiting)
        }
        Expression::LogicalExpression(logical) => {
            is_global_object_inner(&logical.left, semantic, full_nodes, visiting)
                || is_global_object_inner(&logical.right, semantic, full_nodes, visiting)
        }
        Expression::ConditionalExpression(cond) => {
            is_global_object_inner(&cond.consequent, semantic, full_nodes, visiting)
                || is_global_object_inner(&cond.alternate, semantic, full_nodes, visiting)
        }
        _ => false,
    }
}

fn global_object_label(expression: &Expression<'_>) -> &'static str {
    match expression.without_parentheses() {
        Expression::Identifier(ident) => match ident.name.as_str() {
            "global" => "global",
            "self" => "self",
            _ => "globalThis",
        },
        Expression::StaticMemberExpression(member) => match member.property.name.as_str() {
            "global" => "global",
            "self" => "self",
            _ => "globalThis",
        },
        _ => "globalThis",
    }
}

fn is_symbol_key(expression: &Expression<'_>, semantic: &Semantic<'_>, full_nodes: bool) -> bool {
    is_symbol_key_inner(expression, semantic, full_nodes, &mut FxHashSet::default())
}

fn is_symbol_key_inner(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
    visiting: &mut FxHashSet<SymbolId>,
) -> bool {
    match expression.without_parentheses() {
        Expression::CallExpression(call) => match call.callee.without_parentheses() {
            Expression::Identifier(ident) => {
                ident.name == "Symbol" && ident.is_global_reference(semantic.scoping())
            }
            Expression::StaticMemberExpression(member) => matches!(
                member.object.without_parentheses(),
                Expression::Identifier(ident)
                    if ident.name == "Symbol" && ident.is_global_reference(semantic.scoping())
            ),
            _ => false,
        },
        Expression::StaticMemberExpression(member) => matches!(
            member.object.without_parentheses(),
            Expression::Identifier(ident)
                if ident.name == "Symbol" && ident.is_global_reference(semantic.scoping())
        ),
        Expression::Identifier(ident) if full_nodes => {
            let Some(symbol) = semantic_util::referenced_symbol(ident, semantic.scoping()) else {
                return false;
            };
            if !visiting.insert(symbol) {
                return false;
            }
            let result = semantic_util::initializer(symbol, semantic)
                .is_some_and(|init| is_symbol_key_inner(init, semantic, full_nodes, visiting));
            visiting.remove(&symbol);
            result
        }
        _ => false,
    }
}

fn is_non_string_primitive_literal(expression: &Expression<'_>) -> bool {
    matches!(
        expression.without_parentheses(),
        Expression::NumericLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::RegExpLiteral(_)
    )
}

/// Whether a dynamic key expression carries a static prefix or suffix that no
/// capability global can match (e.g. ``globalThis[`__APP_${id}`]``), avoiding
/// noisy false-positive `--strict` warnings on namespaced app globals.
fn cannot_match_any_capability_global(expression: &Expression<'_>) -> bool {
    let (prefix, suffix) = match expression.without_parentheses() {
        Expression::TemplateLiteral(template) => (
            template
                .quasis
                .first()
                .and_then(|q| q.value.cooked)
                .and_then(oxc_str::JSStr::as_str)
                .unwrap_or(""),
            template
                .quasis
                .last()
                .and_then(|q| q.value.cooked)
                .and_then(oxc_str::JSStr::as_str)
                .unwrap_or(""),
        ),
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => (
            ast_util::literal_string(&binary.left).unwrap_or(""),
            ast_util::literal_string(&binary.right).unwrap_or(""),
        ),
        _ => return false,
    };
    if prefix.is_empty() && suffix.is_empty() {
        return false;
    }
    let matches_any = thinpack_caps::MODULES
        .iter()
        .flat_map(|module| module.globals.iter().copied())
        .chain(["TextDecoder", "TextDecoderStream"])
        .any(|global| {
            (prefix.is_empty() || global.starts_with(prefix))
                && (suffix.is_empty() || global.ends_with(suffix))
        });
    !matches_any
}

fn is_pure_write_or_delete_member(
    member: &ComputedMemberExpression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
) -> bool {
    if !full_nodes {
        return false;
    }
    let nodes = semantic.nodes();
    let mut current = member.node_id.get();
    loop {
        let parent = nodes.parent_id(current);
        if parent == current {
            return false;
        }
        match nodes.kind(parent) {
            AstKind::ParenthesizedExpression(_) => current = parent,
            AstKind::AssignmentExpression(assignment) => {
                return assignment.operator == AssignmentOperator::Assign
                    && assignment.left.span().contains_inclusive(member.span);
            }
            AstKind::UnaryExpression(unary) => {
                return unary.operator == UnaryOperator::Delete;
            }
            _ => return false,
        }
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

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent per-module collector flags"
)]
struct SpecifierCollector<'a, 's> {
    path: &'s Path,
    base: &'s Path,
    package_fallback_root: OnceCell<Option<PathBuf>>,
    package_boundary: OnceCell<PathBuf>,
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
    /// `this.path_app = path.join(__dirname, '..')`, collected lazily on demand.
    path_properties: Option<FxHashMap<String, Vec<PathBuf>>>,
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
    capability_reasons: &'s mut CapabilityReasons,
    dead_spans: Vec<Span>,
    static_dirs: BTreeMap<PathBuf, StaticDir>,
    guarded_dirs: BTreeMap<PathBuf, StaticDir>,
    bin_selections: BTreeMap<String, BTreeSet<String>>,
    fs: &'s dyn FileSystem,
    is_host_fs: bool,
    resolver: &'s Resolver<'s>,
    custom_conditions: &'s [String],
    target: crate::TargetPlatform,
}

impl<'s> SpecifierCollector<'_, 's> {
    fn package_fallback_root(&self) -> Option<&Path> {
        self.package_fallback_root
            .get_or_init(|| pkg_util::package_fallback_root(self.path, self.resolver))
            .as_deref()
    }

    fn package_boundary(&self) -> &Path {
        self.package_boundary
            .get_or_init(|| pkg_util::package_boundary(self.path, self.resolver))
            .as_path()
    }

    fn package_or_base_root(&self) -> &Path {
        self.package_fallback_root().unwrap_or(self.base)
    }

    fn path_context(&self) -> static_path::PathContext<'s> {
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
        let Some(parsed) = self.modules.package_manifest(&manifest_path, self.resolver) else {
            return Vec::new();
        };
        let mut included = Vec::new();
        for name in &parsed.optional_dependencies {
            if !manifest::optional_dependency_matches_target(name, self.target) {
                continue;
            }
            let Some(package_root) = pkg_util::resolve_package_root(name, self.path, self.resolver)
            else {
                continue;
            };
            if let Some(dep_manifest) = self
                .modules
                .package_manifest(&package_root.join("package.json"), self.resolver)
                && !dep_manifest.matches_target(self.target)
            {
                continue;
            }
            record_static_dir(
                &mut self.guarded_dirs,
                package_root,
                StaticDir::runtime_package(),
            );
            included.push(name.clone());
        }
        included
    }

    fn record_package_fallback(&mut self) -> Option<PathBuf> {
        let root = self.package_fallback_root()?.to_path_buf();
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
        if is_native_addon_loader_package(&specifier) {
            self.select_napi();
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
            self.select_capability(module.name, CapabilityReason::Global(name.to_owned()));
            self.add_builtins(module.builtins);
        }
    }

    fn record_global_property_access(&mut self, name: &str) {
        if text_decoder_global_name(name).is_some() {
            self.select_encoding();
        }
        self.add_global(name);
    }

    fn record_global_computed_access(
        &mut self,
        object: &Expression<'_>,
        key_expr: &Expression<'_>,
        member: Option<&ComputedMemberExpression<'_>>,
    ) {
        if let Some(name) = literal_string_expr(key_expr) {
            self.record_global_property_access(&name);
            return;
        }
        if !self.full_nodes {
            return;
        }
        let mut keys = Vec::new();
        let complete = require::specifiers(key_expr, self.semantic, |name| keys.push(name));
        for key in &keys {
            self.record_global_property_access(key);
        }
        if !complete
            && !is_symbol_key(key_expr, self.semantic, self.full_nodes)
            && !is_non_string_primitive_literal(key_expr)
            && !cannot_match_any_capability_global(key_expr)
            && !member
                .is_some_and(|m| is_pure_write_or_delete_member(m, self.semantic, self.full_nodes))
        {
            let label = global_object_label(object);
            self.warnings.push(Warning::new(
                format!(
                    "{}: dynamic property access on `{label}` cannot be analyzed for global capabilities",
                    self.path.display()
                ),
                true,
            ));
        }
    }

    fn add_global_reference(&mut self, identifier: &IdentifierReference<'_>) {
        if identifier.name == "stripTypeScriptTypes" {
            self.select_ts_strip();
        }
        if identifier.is_global_reference(self.semantic.scoping()) {
            self.record_global_property_access(identifier.name.as_str());
        }
    }

    fn select_capability(&mut self, module: &str, reason: CapabilityReason) {
        self.global_modules.insert(module.to_owned());
        self.capability_reasons
            .entry(module.to_owned())
            .or_default()
            .entry(reason)
            .or_default()
            .insert(self.path.to_path_buf());
    }

    fn select_ts_strip(&mut self) {
        self.select_capability("ts_strip", CapabilityReason::StripTypeScriptTypes);
    }

    fn select_encoding(&mut self) {
        self.select_capability("encoding", CapabilityReason::LegacyEncoding);
    }

    fn select_intl_method(&mut self, method: &'static str) {
        self.select_capability("intl", CapabilityReason::LocaleMethod(method));
    }

    fn select_napi(&mut self) {
        self.select_capability("napi", CapabilityReason::NativeAddon);
    }

    fn select_stream_web_compression(&mut self, name: &'static str) {
        self.select_capability("zlib", CapabilityReason::StreamWebCompression(name));
        self.add_builtins(&["zlib"]);
    }

    fn is_global_object(&self, expression: &Expression<'_>) -> bool {
        is_global_object_with_aliases(expression, self.semantic, self.full_nodes)
    }

    fn is_stream_web_object(&self, expression: &Expression<'_>) -> bool {
        if let Expression::AwaitExpression(await_expr) = expression.without_parentheses()
            && let Expression::ImportExpression(import_expr) =
                await_expr.argument.without_parentheses()
            && matches!(
                ast_util::literal_string(&import_expr.source),
                Some("stream/web" | "node:stream/web")
            )
        {
            return true;
        }
        self.full_nodes
            && matches!(
                require::module_source(expression, self.semantic),
                Some("stream/web" | "node:stream/web")
            )
    }

    pub(super) fn is_in_dead_span(&self, span: Span) -> bool {
        self.dead_spans
            .iter()
            .any(|dead| dead.contains_inclusive(span))
    }

    fn record_dead_span(&mut self, span: Span) {
        self.dead_spans.push(span);
    }

    fn eval_truthiness(&self, expression: &Expression<'_>) -> Option<bool> {
        const_eval::eval_truthiness(expression, self.semantic, self.full_nodes, self.target)
    }

    fn eval_nullish(&self, expression: &Expression<'_>) -> Option<bool> {
        const_eval::eval_nullish(expression, self.semantic, self.full_nodes, self.target)
    }

    fn is_process_object(&self, expression: &Expression<'_>) -> bool {
        match expression.without_parentheses() {
            Expression::Identifier(identifier) => {
                (identifier.name == "process"
                    && identifier.is_global_reference(self.semantic.scoping()))
                    || (self.full_nodes
                        && matches!(
                            require::module_source(expression, self.semantic),
                            Some("process" | "node:process")
                        ))
            }
            Expression::StaticMemberExpression(member) => {
                member.property.name == "process" && self.is_global_object(&member.object)
            }
            Expression::ComputedMemberExpression(member) => {
                ast_util::literal_string(&member.expression) == Some("process")
                    && self.is_global_object(&member.object)
            }
            Expression::CallExpression(_) => {
                self.full_nodes
                    && matches!(
                        require::module_source(expression, self.semantic),
                        Some("process" | "node:process")
                    )
            }
            _ => false,
        }
    }

    fn is_builtin_text_decoder_call(&self, expression: &NewExpression<'_>) -> bool {
        let Some(first) = expression.arguments.first() else {
            return true;
        };
        let Some(arg) = first.as_expression() else {
            return false;
        };
        if semantic_util::is_undefined(arg, self.semantic) {
            return true;
        }
        let label = if self.full_nodes {
            semantic_util::static_string(arg, self.semantic)
        } else {
            ast_util::literal_string(arg).map(str::to_owned)
        };
        label.is_some_and(|label| is_builtin_text_encoding(&label))
    }
}

/// Whether `label` names a built-in `TextDecoder` encoding (`utf-8`,
/// `utf-16le`, `utf-16be`, or `windows-1252`) that needs no legacy
/// `encoding_rs` capability.
fn is_builtin_text_encoding(label: &str) -> bool {
    encoding_rs::Encoding::for_label(label.as_bytes()).is_some_and(|encoding| {
        encoding == encoding_rs::UTF_8
            || encoding == encoding_rs::UTF_16LE
            || encoding == encoding_rs::UTF_16BE
            || encoding == encoding_rs::WINDOWS_1252
    })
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
        if matches!(
            declaration.source.value.as_str(),
            Some("process" | "node:process")
        ) && declaration.specifiers.as_ref().is_some_and(|specifiers| {
            specifiers.iter().any(|specifier| {
                matches!(
                    specifier,
                    oxc_ast::ast::ImportDeclarationSpecifier::ImportSpecifier(specifier)
                        if specifier.imported.name() == "dlopen"
                )
            })
        }) {
            self.select_napi();
        }
        if matches!(
            declaration.source.value.as_str(),
            Some("stream/web" | "node:stream/web")
        ) && let Some(specifiers) = declaration.specifiers.as_ref()
        {
            for specifier in specifiers {
                if let oxc_ast::ast::ImportDeclarationSpecifier::ImportSpecifier(specifier) =
                    specifier
                    && let Some(name) =
                        stream_web_compression_name(specifier.imported.name().as_str())
                {
                    self.select_stream_web_compression(name);
                }
            }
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
        if let Some(method) = intl::locale_method_call(call, self.semantic, self.full_nodes) {
            self.select_intl_method(method);
        }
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
        if member.property.name == "dlopen" && self.is_process_object(&member.object) {
            self.select_napi();
        }
        if let Some(name) = stream_web_compression_name(member.property.name.as_str())
            && self.is_stream_web_object(&member.object)
        {
            self.select_stream_web_compression(name);
        }
        if self.is_global_object(&member.object) {
            self.record_global_property_access(member.property.name.as_str());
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
        let literal_key = literal_string_expr(&member.expression);
        if literal_key.as_deref() == Some("dlopen") && self.is_process_object(&member.object) {
            self.select_napi();
        }
        if let Some(name) = literal_key.as_deref().and_then(stream_web_compression_name)
            && self.is_stream_web_object(&member.object)
        {
            self.select_stream_web_compression(name);
        }
        if self.is_global_object(&member.object) {
            self.record_global_computed_access(&member.object, &member.expression, Some(member));
        }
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
        if assignment.operator == AssignmentOperator::Assign
            && self.is_global_object(&assignment.right)
            && let AssignmentTarget::ObjectAssignmentTarget(pattern) = &assignment.left
        {
            for property in &pattern.properties {
                match property {
                    AssignmentTargetProperty::AssignmentTargetPropertyIdentifier(ident) => {
                        self.record_global_property_access(ident.binding.name.as_str());
                    }
                    AssignmentTargetProperty::AssignmentTargetPropertyProperty(prop) => {
                        if prop.name.is_computed() {
                            if let Some(expr) = prop.name.as_expression() {
                                self.record_global_computed_access(&assignment.right, expr, None);
                            }
                        } else if let Some(name) = ast_util::property_key(&prop.name) {
                            self.record_global_property_access(name);
                        }
                    }
                }
            }
        }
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
        if let Some(init) = declarator.init.as_ref()
            && self.is_global_object(init)
            && let BindingPattern::ObjectPattern(pattern) = &declarator.id
        {
            for property in &pattern.properties {
                if property.key.is_computed() {
                    if let Some(expr) = property.key.as_expression() {
                        self.record_global_computed_access(init, expr, None);
                    }
                } else if let Some(name) = ast_util::property_key(&property.key) {
                    self.record_global_property_access(name);
                }
            }
        }
        if let Some(init) = declarator.init.as_ref()
            && self.is_stream_web_object(init)
            && let BindingPattern::ObjectPattern(pattern) = &declarator.id
        {
            for property in &pattern.properties {
                if let Some(name) = destructuring_property_key(&property.key)
                    .as_deref()
                    .and_then(stream_web_compression_name)
                {
                    self.select_stream_web_compression(name);
                }
            }
        }
        if let Some(init) = declarator.init.as_ref()
            && self.is_process_object(init)
            && let BindingPattern::ObjectPattern(pattern) = &declarator.id
            && pattern.properties.iter().any(|property| {
                destructuring_property_key(&property.key).as_deref() == Some("dlopen")
            })
        {
            self.select_napi();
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
        // The test always runs; skip branches statically proven unreachable.
        self.visit_expression(&statement.test);
        match self.eval_truthiness(&statement.test) {
            Some(true) => {
                self.visit_statement(&statement.consequent);
                if let Some(alternate) = &statement.alternate {
                    self.record_dead_span(alternate.span());
                }
            }
            Some(false) => {
                self.record_dead_span(statement.consequent.span());
                if let Some(alternate) = &statement.alternate {
                    self.visit_statement(alternate);
                }
            }
            None => {
                self.conditional_depth += 1;
                self.visit_statement(&statement.consequent);
                if let Some(alternate) = &statement.alternate {
                    self.visit_statement(alternate);
                }
                self.conditional_depth -= 1;
            }
        }
    }

    fn visit_while_statement(&mut self, statement: &WhileStatement<'a>) {
        self.visit_expression(&statement.test);
        if self.eval_truthiness(&statement.test) == Some(false) {
            self.record_dead_span(statement.body.span());
            return;
        }
        self.visit_statement(&statement.body);
    }

    fn visit_conditional_expression(&mut self, expression: &ConditionalExpression<'a>) {
        self.visit_expression(&expression.test);
        match self.eval_truthiness(&expression.test) {
            Some(true) => {
                self.visit_expression(&expression.consequent);
                self.record_dead_span(expression.alternate.span());
            }
            Some(false) => {
                self.record_dead_span(expression.consequent.span());
                self.visit_expression(&expression.alternate);
            }
            None => {
                self.conditional_depth += 1;
                self.visit_expression(&expression.consequent);
                self.visit_expression(&expression.alternate);
                self.conditional_depth -= 1;
            }
        }
    }

    fn visit_logical_expression(&mut self, expression: &LogicalExpression<'a>) {
        self.visit_expression(&expression.left);
        let (right_reachable, always_runs) = match expression.operator {
            LogicalOperator::And => {
                let left = self.eval_truthiness(&expression.left);
                (left != Some(false), left == Some(true))
            }
            LogicalOperator::Or => {
                let left = self.eval_truthiness(&expression.left);
                (left != Some(true), left == Some(false))
            }
            LogicalOperator::Coalesce => {
                let left_nullish = self.eval_nullish(&expression.left);
                (left_nullish != Some(false), left_nullish == Some(true))
            }
        };
        if !right_reachable {
            self.record_dead_span(expression.right.span());
            return;
        }
        if always_runs {
            self.visit_expression(&expression.right);
        } else {
            self.conditional_depth += 1;
            self.visit_expression(&expression.right);
            self.conditional_depth -= 1;
        }
    }

    fn visit_unary_expression(&mut self, expression: &UnaryExpression<'a>) {
        if expression.operator == UnaryOperator::Typeof
            && let Some(name) =
                text_decoder_callee(&expression.argument, self.semantic, self.full_nodes)
        {
            self.add_global(name);
            return;
        }
        walk_js::walk_unary_expression(self, expression);
    }

    fn visit_new_expression(&mut self, expression: &NewExpression<'a>) {
        if let Some(name) = text_decoder_callee(&expression.callee, self.semantic, self.full_nodes)
        {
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
