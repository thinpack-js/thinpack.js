//! Static asset reads, directory scans, constant/property path evaluation,
//! same-file function path inference, and `import.meta.url` file assets.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, AssignmentExpression, AssignmentTarget, CallExpression, Expression, FormalParameters,
    ObjectPropertyKind, Program, StringLiteral, VariableDeclarator,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{NodeId, ScopeId, Semantic, SymbolId};
use oxc_span::GetSpan;
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{Conditions, Resolver};

use super::require_calls::module_target;
use super::{SpecifierCollector, path_specifier};
use crate::{
    Reach, StaticDir, Warning, ast_util, constants, pkg_util, record_static_dir, require,
    semantic_util, static_path,
};

const FS_WRITE_FIRST_ARG_DIRECT: &[&str] = &[
    "writeFile",
    "writeFileSync",
    "appendFile",
    "appendFileSync",
    "createWriteStream",
    "mkdir",
    "mkdirSync",
    "mkdtemp",
    "mkdtempSync",
    "unlink",
    "unlinkSync",
    "rm",
    "rmSync",
    "rmdir",
    "rmdirSync",
    "truncate",
    "truncateSync",
    "rename",
    "renameSync",
];

const FS_WRITE_FIRST_ARG_PROMISES: &[&str] = &[
    "writeFile",
    "appendFile",
    "mkdir",
    "mkdtemp",
    "unlink",
    "rm",
    "rmdir",
    "truncate",
    "rename",
];

const FS_WRITE_SECOND_ARG_DIRECT: &[&str] = &[
    "copyFile",
    "copyFileSync",
    "cp",
    "cpSync",
    "rename",
    "renameSync",
    "link",
    "linkSync",
    "symlink",
    "symlinkSync",
];

const FS_WRITE_SECOND_ARG_PROMISES: &[&str] = &["copyFile", "cp", "rename", "link", "symlink"];

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum MutatedPath {
    Rooted(PathBuf),
    Relative(PathBuf),
}

pub(super) struct MissingAsset {
    pub(super) path: PathBuf,
    pub(super) symbol: Option<SymbolId>,
}

pub(super) struct UnrootedAsset {
    pub(super) path: Option<PathBuf>,
    pub(super) symbol: Option<SymbolId>,
    pub(super) snippet: Option<String>,
}

#[derive(Default)]
pub(super) struct DirectoryOptions {
    pub(super) recurse: Option<bool>,
    pub(super) extensions: Option<Vec<String>>,
}

pub(super) fn directory_options(expression: Option<&Expression<'_>>) -> DirectoryOptions {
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

pub(super) fn collect_path_properties(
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

/// Declaration files named by a literal beside the importer are payload data.
pub(super) fn sibling_declaration(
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

impl<'a> SpecifierCollector<'a, '_> {
    /// Record paths created, written, or deleted by `fs` calls in this module.
    /// The packed `/app` tree is read-only at runtime, so a path the program
    /// writes or removes is a runtime host path rather than a static asset to
    /// pack with `--include`.
    pub(super) fn record_mutated_fs_path(&mut self, call: &CallExpression<'a>) {
        if self.is_fs_call(call, FS_WRITE_FIRST_ARG_DIRECT, FS_WRITE_FIRST_ARG_PROMISES)
            && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
        {
            self.record_mutated_path_expr(call.node_id.get(), argument);
        }
        if self.is_fs_call(
            call,
            FS_WRITE_SECOND_ARG_DIRECT,
            FS_WRITE_SECOND_ARG_PROMISES,
        ) && let Some(argument) = call.arguments.get(1).and_then(Argument::as_expression)
        {
            self.record_mutated_path_expr(call.node_id.get(), argument);
        }
        if self.is_fs_call(call, &["open", "openSync"], &["open"])
            && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
            && let Some(flags) = call.arguments.get(1).and_then(Argument::as_expression)
            && semantic_util::static_string(flags, self.semantic)
                .is_some_and(|flags| flags.contains(['w', 'a', '+', 'x']))
        {
            self.record_mutated_path_expr(call.node_id.get(), argument);
        }
    }

    fn record_mutated_path_expr(&mut self, node_id: NodeId, expression: &Expression<'a>) {
        if let Some(symbol) = self.stable_identifier_symbol(expression) {
            self.mutated_symbols.insert(symbol);
        }
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let importer_url_stable = self.importer_url_is_stable();
        match static_path::evaluate(
            expression,
            base,
            self.semantic,
            importer_url_stable,
            self.path_context(),
        ) {
            static_path::PathEvaluation::Rooted(path) => {
                self.mutated_paths.insert(MutatedPath::Rooted(path));
            }
            static_path::PathEvaluation::Unrooted(Some(path)) => {
                self.mutated_paths.insert(MutatedPath::Relative(path));
            }
            static_path::PathEvaluation::Unrooted(None) => {}
            static_path::PathEvaluation::Unknown => {
                for bindings in self.call_path_bindings(node_id, 4) {
                    if let Some(symbol) = self.bound_identifier_symbol(expression, &bindings) {
                        self.mutated_symbols.insert(symbol);
                    }
                    match static_path::evaluate_with_bindings(
                        expression,
                        base,
                        self.semantic,
                        &bindings,
                        importer_url_stable,
                        self.path_context(),
                    ) {
                        static_path::PathEvaluation::Rooted(path) => {
                            self.mutated_paths.insert(MutatedPath::Rooted(path));
                        }
                        static_path::PathEvaluation::Unrooted(Some(path)) => {
                            self.mutated_paths.insert(MutatedPath::Relative(path));
                        }
                        static_path::PathEvaluation::Unrooted(None)
                        | static_path::PathEvaluation::Unknown => {}
                    }
                }
            }
        }
    }

    fn stable_identifier_symbol(&self, expression: &Expression<'_>) -> Option<SymbolId> {
        let Expression::Identifier(identifier) = expression.without_parentheses() else {
            return None;
        };
        let symbol = semantic_util::referenced_symbol(identifier, self.semantic.scoping())?;
        let scoping = self.semantic.scoping();
        (!scoping.symbol_is_mutated(symbol) && scoping.symbol_redeclarations(symbol).is_empty())
            .then_some(symbol)
    }

    fn bound_identifier_symbol(
        &self,
        expression: &Expression<'_>,
        bindings: &FxHashMap<SymbolId, &'a Expression<'a>>,
    ) -> Option<SymbolId> {
        let Expression::Identifier(identifier) = expression.without_parentheses() else {
            return None;
        };
        let symbol = semantic_util::referenced_symbol(identifier, self.semantic.scoping())?;
        let bound = bindings.get(&symbol)?;
        self.stable_identifier_symbol(bound)
    }

    /// Record a package-relative asset read through `fs.readFileSync`, `readFile`,
    /// `fs.promises.readFile`, or `createReadStream` when the path is built from
    /// `__dirname`. This is the `errorhandler` case: a runtime asset that no import
    /// reaches. A direct read keeps its receiver-independent behavior; the promise
    /// API and same-file function inference need a proven `fs` binding.
    pub(super) fn static_asset(&mut self, call: &CallExpression<'a>) {
        let fs_call = self.is_fs_call(
            call,
            &["readFile", "readFileSync", "createReadStream"],
            &["readFile"],
        );
        if !fs_call && !is_direct_asset_read(call) {
            return;
        }
        if let Some(path) = self.static_path_argument(call) {
            let symbol = call
                .arguments
                .first()
                .and_then(Argument::as_expression)
                .and_then(|expression| self.stable_identifier_symbol(expression));
            self.record_asset(path, symbol);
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
        for (path, symbol) in self.function_asset_paths(call.node_id.get(), argument) {
            self.record_asset(path, symbol);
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
        let mut unrooted = Vec::new();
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
                        static_path::PathEvaluation::Unrooted(relative) => unrooted.push(relative),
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
                    static_path::PathEvaluation::Unrooted(relative) => unrooted.push(relative),
                    static_path::PathEvaluation::Unknown => {}
                }
            }
        }
        for relative in unrooted {
            self.record_unrooted_asset(argument, relative, None);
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
    fn function_asset_paths(
        &mut self,
        node_id: NodeId,
        argument: &Expression<'a>,
    ) -> Vec<(PathBuf, Option<SymbolId>)> {
        let calls = self.call_path_bindings(node_id, 4);
        if calls.is_empty() {
            return Vec::new();
        }
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let context = self.path_context();
        let importer_url_stable = self.importer_url_is_stable();
        let mut unrooted = Vec::new();
        let paths = calls
            .into_iter()
            .filter_map(|bindings| {
                let bound_symbol = self.bound_identifier_symbol(argument, &bindings);
                match static_path::evaluate_with_bindings(
                    argument,
                    base,
                    self.semantic,
                    &bindings,
                    importer_url_stable,
                    context,
                ) {
                    static_path::PathEvaluation::Rooted(path) => Some((path, bound_symbol)),
                    static_path::PathEvaluation::Unrooted(relative) => {
                        unrooted.push((relative, bound_symbol));
                        None
                    }
                    static_path::PathEvaluation::Unknown => None,
                }
            })
            .collect();
        for (relative, bound_symbol) in unrooted {
            self.record_unrooted_asset(argument, relative, bound_symbol);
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

    pub(super) fn call_path_bindings(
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
    pub(super) fn record_module_url_asset(&mut self, expression: &Expression<'a>) {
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

    fn record_asset(&mut self, path: PathBuf, symbol: Option<SymbolId>) {
        if self.resolver.is_file(&path) {
            self.data_files.insert(path);
        } else {
            self.pending_missing_assets
                .push(MissingAsset { path, symbol });
        }
    }

    /// Record a statically known asset path that Node resolves against
    /// `process.cwd()` so it can be diagnosed after mutating `fs` calls in the
    /// same module have been collected.
    pub(super) fn record_unrooted_asset(
        &mut self,
        expression: &Expression<'_>,
        path: Option<PathBuf>,
        bound_symbol: Option<SymbolId>,
    ) {
        let span = expression.span();
        let source = self.program.source_text;
        let snippet = source
            .get(span.start as usize..span.end as usize)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let symbol = bound_symbol.or_else(|| self.stable_identifier_symbol(expression));
        self.pending_unrooted_assets.push(UnrootedAsset {
            path,
            symbol,
            snippet,
        });
    }

    /// Emit diagnostics for missing or cwd-relative static asset reads that are
    /// not runtime-mutated paths written/created/deleted by this module.
    pub(super) fn finalize_asset_warnings(&mut self) {
        for missing in std::mem::take(&mut self.pending_missing_assets) {
            if missing
                .symbol
                .is_some_and(|symbol| self.mutated_symbols.contains(&symbol))
                || self
                    .mutated_paths
                    .contains(&MutatedPath::Rooted(missing.path.clone()))
            {
                continue;
            }
            self.missing_assets
                .push((self.path.to_path_buf(), missing.path));
        }
        for unrooted in std::mem::take(&mut self.pending_unrooted_assets) {
            if unrooted
                .symbol
                .is_some_and(|symbol| self.mutated_symbols.contains(&symbol))
                || unrooted
                    .path
                    .is_some_and(|path| self.mutated_paths.contains(&MutatedPath::Relative(path)))
            {
                continue;
            }
            let path = unrooted
                .snippet
                .map_or_else(String::new, |text| format!(" `{text}`"));
            self.warnings.push(Warning {
                message: format!(
                    "{}: static asset path{path} is relative to the process working directory (cwd) and cannot be analyzed; add it with --include <path> (relative to the project root)",
                    self.path.display()
                ),
                strict: false,
            });
        }
    }

    /// Record a require of one constant path expression rooted away from `cwd`,
    /// such as npm's `require(path.resolve(__dirname, 'cli/entry.js'))`. A path
    /// that depends on `cwd` is left to the dynamic warning.
    pub(super) fn add_constant_module_path(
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
    pub(super) fn add_constant_specifiers(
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
    pub(super) fn add_parameter_specifiers(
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

    /// Record the directory named by a computed module load when the loaded
    /// binding has a `path.join`/`path.resolve` assignment with a literal
    /// `__dirname` prefix and one final computed segment. The filter keeps only
    /// files with the literal suffix that segment appends, or JavaScript modules
    /// when it has none.
    pub(super) fn add_static_module_dir(
        &mut self,
        expression: &Expression<'_>,
        reach: Reach,
    ) -> bool {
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
    pub(super) fn static_directory(&mut self, call: &CallExpression<'a>) {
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
        for (path, _) in self.function_asset_paths(call.node_id.get(), argument) {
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

    pub(super) fn record_directory(&mut self, path: PathBuf) -> bool {
        if !self.resolver.is_dir(&path) {
            return false;
        }
        let filter = if pkg_util::is_installed_package_root(&path, self.resolver) {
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
        let package_root = pkg_util::package_fallback_root(self.path, self.resolver);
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
    pub(super) fn static_argument_assets(&mut self, call: &CallExpression<'_>) {
        if is_path_composition(call) {
            // Arguments of `path.join`/`path.resolve` are components of the
            // path the call returns, not assets read by the callee. Scanning
            // them would record intermediate directories such as a package's
            // whole `docs/` directory from `join(getDocsPath(), 'guide.md')`.
            return;
        }
        if self.is_fs_call(call, FS_WRITE_FIRST_ARG_DIRECT, FS_WRITE_FIRST_ARG_PROMISES) {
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
        let root = pkg_util::package_fallback_root(self.path, self.resolver)
            .unwrap_or_else(|| base.clone());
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
            static_path::PathEvaluation::Unrooted(_) => return,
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
    pub(super) fn static_file_url_asset(&mut self, call: &CallExpression<'_>) {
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
        let root = pkg_util::package_fallback_root(self.path, self.resolver)
            .unwrap_or_else(|| base.clone());
        let path = match static_path::evaluate(
            argument,
            &base,
            self.semantic,
            self.importer_url_is_stable(),
            self.path_context(),
        ) {
            static_path::PathEvaluation::Rooted(path) => path,
            static_path::PathEvaluation::Unrooted(relative) => {
                self.record_unrooted_asset(argument, relative, None);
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
}
