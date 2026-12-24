//! `require(...)`, `import(...)`, `createRequire`, late/lazy import factories,
//! wrapper requires, package manifest bindings, and `Function` load checks.

use std::path::Path;

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, AssignmentOperator, AssignmentTarget, CallExpression, Expression,
    IdentifierReference, StringLiteral,
};
use oxc_semantic::{IsGlobalReference, NodeId, SymbolId};
use oxc_span::Span;

use super::{
    ModuleLoadTarget, SpecifierCollector, global_name, literal_module_argument, path_specifier,
};
use crate::{
    Reach, Warning, ast_util, constants, js_string, pkg_util, require, semantic_util, static_path,
};

/// `require("wrapper")("../lib/cli.js", ...)` calls a factory with a relative
/// module path. CLI wrappers such as `standard` pass their real entry to a
/// version guard this way, so the wrapper cannot see the imported file itself.
pub(super) fn factory_relative_argument<'a>(
    call: &'a CallExpression<'a>,
) -> Option<&'a StringLiteral<'a>> {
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

/// The path expression a module load names, unwrapping `pathToFileURL(...)`.
pub(super) fn module_target<'a>(expression: &'a Expression<'a>) -> &'a Expression<'a> {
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

impl<'a> SpecifierCollector<'a, '_> {
    fn is_require_binding(&self, identifier: &IdentifierReference<'_>) -> bool {
        require::is_require_binding(identifier, self.semantic.scoping(), &self.require_bindings)
    }

    pub(super) fn imported_require_builtin(&mut self, call: &CallExpression<'_>) {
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

    pub(super) fn literal_require_call(&mut self, call: &CallExpression<'_>) {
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
    pub(super) fn importer_url_is_stable(&self) -> bool {
        self.importer_url_stable.get().unwrap_or_else(|| {
            let stable = semantic_util::importer_url_is_stable(self.semantic);
            self.importer_url_stable.set(Some(stable));
            stable
        })
    }

    /// A call through a stable `Function`-built import factory names its target the
    /// same way `import(...)` does.
    pub(super) fn late_import_call(&mut self, call: &CallExpression<'_>) {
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

    pub(super) fn lazy_require_call(&mut self, call: &CallExpression<'_>) {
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

    pub(super) fn require_call(&mut self, call: &CallExpression<'a>) {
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

    pub(super) fn record_factory_relative_path(&mut self, call: &CallExpression<'_>) {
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
        let Some(root) = pkg_util::package_fallback_root(self.path, self.resolver) else {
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
    pub(super) fn manifest_specifiers(&self, expression: &Expression<'a>) -> Option<Vec<String>> {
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

    pub(super) fn record_bin_read(&mut self, object: &Expression<'a>, name: &str) {
        let selected = require::selected_bin(object, name, self.semantic, &self.manifest_bindings);
        for (manifest, bin) in selected {
            self.bin_selections.entry(manifest).or_default().insert(bin);
        }
    }

    pub(super) fn record_bin_selection(&mut self, expression: &Expression<'_>) {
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
    pub(super) fn dynamic_function(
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
}
