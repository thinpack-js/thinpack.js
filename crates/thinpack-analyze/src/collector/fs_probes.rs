//! Filesystem probes (`existsSync`), candidate array loops, static value
//! files, package-root bindings, and `fs` module call checks.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, BindingPattern, CallExpression, Expression, ForOfStatement, ForStatementLeft,
};
use oxc_semantic::SymbolId;
use oxc_span::GetSpan;
use rustc_hash::FxHashMap;
use thinpack_resolve::Conditions;

use super::{SpecifierCollector, path_specifier};
use crate::{ast_util, pkg_util, require, semantic_util, static_path};

impl<'a> SpecifierCollector<'a, '_> {
    /// A filesystem probe of a literal path tail under an unknown base, such as
    /// `existsSync(join(candidate, "proto", "opentelemetry"))`, locates an asset
    /// directory the program walks toward at runtime. When the unknown base is a
    /// parameter whose callers pass a rooted module directory, probe matching
    /// ancestors of that directory and include the existing target directory.
    pub(super) fn record_fs_probe(&mut self, call: &CallExpression<'a>) {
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
                    static_path::PathEvaluation::Unrooted(_)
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
        let boundary = pkg_util::package_boundary(self.path, self.resolver);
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
        let boundary = pkg_util::package_boundary(self.path, self.resolver);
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
    pub(super) fn record_static_value_file(&mut self, expression: &Expression<'a>) {
        if !self.is_module_path_expression(expression, 0) {
            return;
        }
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let root = pkg_util::package_boundary(self.path, self.resolver);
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
    pub(super) fn extensionless_target(&self, path: &Path) -> Option<PathBuf> {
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

    pub(super) fn add_static_module_root(&mut self, path: &Path) {
        self.add(path_specifier(path), false, self.try_depth > 0, false);
    }

    /// Whether an argument has the shape of a string path helper result or a
    /// binding to one. A `URL` object is a path-like value but not evidence that
    /// another function reads it as a file, so argument scanning skips `new
    /// URL(...)` bindings and leaves arbitrary call results to evaluation.
    pub(super) fn is_module_path_expression(&self, expression: &Expression<'_>, depth: u8) -> bool {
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
    pub(super) fn record_package_root(&mut self, expression: &Expression<'a>) {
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
        pkg_util::is_installed_package_root(&root, self.resolver).then_some(root)
    }

    /// Whether `call` invokes a requested operation through a proven `fs`
    /// binding, including named imports and aliases.
    pub(super) fn is_fs_call(
        &self,
        call: &CallExpression<'_>,
        direct: &[&str],
        promises: &[&str],
    ) -> bool {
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

    pub(super) fn static_path_argument(&mut self, call: &CallExpression<'_>) -> Option<PathBuf> {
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
            static_path::PathEvaluation::Unrooted(relative) => {
                self.record_unrooted_asset(expression, relative, None);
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
