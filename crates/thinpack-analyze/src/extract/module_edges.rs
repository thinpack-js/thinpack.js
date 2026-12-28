//! Sound extraction of static and evaluable dynamic module edges, bundler
//! wrappers, `worker_threads.Worker` entries, computed `PathGlob` candidate
//! directories, and actionable dynamic-load warnings.

use std::path::{Path, PathBuf};

use oxc_ast::ast::{
    Argument, BinaryOperator, CallExpression, Expression, ImportExpression, NewExpression,
    ObjectPropertyKind,
};
use oxc_semantic::{IsGlobalReference, Semantic, SymbolId};
use oxc_span::Span;
use rustc_hash::FxHashSet;
use thinpack_resolve::Conditions;

use super::{ModuleExtractor, wrappers};
use crate::adapters::manifest;
use crate::eval::value::{ModuleIdentity, Value};
use crate::eval::{ParamMode, semantic};
use crate::{
    EdgeOrigin, Reach, StaticDir, StaticDirOrigin, Warning, WarningHint, ast_util, js_string,
    pkg_util, record_static_dir,
};

/// A raw module path rendered as a resolver specifier. A drive-less absolute
/// path (`/app` on Windows) renders with backslashes but is still a POSIX
/// payload path, so keep the leading `/` the resolver's absolute check expects.
pub(super) fn path_specifier(path: &Path) -> String {
    if path.has_root() && !path.is_absolute() {
        path.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    } else {
        path.to_string_lossy().into_owned()
    }
}

#[derive(Debug)]
enum ModuleLoadCallee<'a> {
    Require(&'a str),
    RequireResolve(&'a str),
    CreateRequire,
    CreateRequireResolve,
    ImportMetaResolve,
    ModuleRequire,
    GetBuiltinModule,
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

impl<'a> ModuleExtractor<'a, '_> {
    fn is_require_binding(&self, identifier: &oxc_ast::ast::IdentifierReference<'_>) -> bool {
        wrappers::is_require_binding(
            identifier,
            self.eval.semantic().scoping(),
            &self.wrappers.require_bindings,
        )
    }

    /// Analyze a dynamic `import(source)` expression.
    pub(super) fn handle_import_expression(&mut self, expression: &ImportExpression<'a>) {
        let source = &expression.source;
        if let Expression::StringLiteral(literal) = source.without_parentheses() {
            self.add(
                js_string(literal.value),
                true,
                self.try_depth > 0,
                false,
                EdgeOrigin::DynamicImport,
            );
            return;
        }
        let optional = self.try_depth > 0;
        let complete =
            self.add_evaluated_specifiers(source, true, optional, false, EdgeOrigin::DynamicImport);
        if complete {
            return;
        }
        let reach = if optional {
            Reach::Optional
        } else {
            Reach::Required
        };
        if self.add_static_module_dir(source, reach) {
            return;
        }
        self.warn_unanalyzed_load(
            format!(
                "{}: `import(...)` with a non-literal argument cannot be analyzed",
                self.path.display()
            ),
            WarningHint::IncludeDynamicFiles,
            true,
            is_package_local_target(source, self.eval.semantic()),
        );
    }

    /// Analyze a `require(...)`, `require.resolve(...)`, `import.meta.resolve(...)`,
    /// `module.require(...)`, `process.getBuiltinModule(...)`, `createRequire(...)`,
    /// browserify wrapper, late-import factory, or imported esbuild require wrapper.
    pub(super) fn handle_module_load_call(&mut self, call: &CallExpression<'a>) {
        self.imported_require_builtin(call);
        self.dynamic_function(call.span, &call.callee, &call.arguments);
        self.late_import_call(call);
        self.require_call(call);
    }

    /// Analyze a `new Worker(...)` call when `Worker` is provably from
    /// `worker_threads` and options cannot set `eval: true`.
    pub(super) fn handle_worker_new(&mut self, call: &NewExpression<'a>) {
        let is_worker = matches!(
            self.eval
                .eval_module_ref(&call.callee)
                .as_ref()
                .and_then(ModuleIdentity::as_member),
            Some((ModuleIdentity::WorkerThreads, "Worker"))
        );
        if !is_worker || !worker_options_are_filename(&call.arguments) {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let optional = self.try_depth > 0;
        // Direct `new Worker(new URL('./worker.mjs', import.meta.url))` joins
        // the graph as an ESM module edge even if the file is missing/outside
        // root so standard resolution / root checks apply.
        if matches!(argument.without_parentheses(), Expression::NewExpression(_))
            && let Some(path) = self.eval.eval_module_url_path(argument)
        {
            self.add(
                path_specifier(&path),
                true,
                optional,
                false,
                EdgeOrigin::Worker,
            );
            return;
        }
        // Any other rooted path expression (`path.join(__dirname, 'worker.js')`,
        // plain object property, fallback `env || join(__dirname, ...)`).
        let value = self.eval.eval(argument);
        for part in value.into_parts() {
            if let Value::Path(path_val) = part
                && let Some(path) = path_val.normalized_rooted()
                && thinpack_resolve::is_javascript(&path)
                && self.resolver.is_file(&path)
            {
                self.add(
                    path_specifier(&path),
                    false,
                    optional,
                    false,
                    EdgeOrigin::Worker,
                );
            }
        }
    }

    /// Split-bundle support: calling an imported esbuild `__require` or
    /// `createRequire` wrapper with a builtin specifier.
    fn imported_require_builtin(&mut self, call: &CallExpression<'a>) {
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let Some(builtin) = self
            .eval
            .eval_with_mode(argument, ParamMode::None)
            .exact_string()
            .map(str::to_owned)
        else {
            return;
        };
        if thinpack_caps::module_for_specifier(&builtin).is_none() {
            return;
        }
        let Some(identifier) = call.callee.without_parentheses().get_identifier_reference() else {
            return;
        };
        let Some(symbol) = semantic::referenced_symbol(identifier, self.eval.semantic().scoping())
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
        let Some(producer) = resolve_relative_dependency(specifier, self.path, self.resolver)
        else {
            return;
        };
        if self.modules.exports_require_wrapper(
            &producer,
            name,
            self.fs,
            self.resolver,
            self.scratch,
        ) {
            self.add(
                builtin,
                false,
                self.try_depth > 0,
                false,
                EdgeOrigin::StaticRequire,
            );
        }
    }

    /// Call through a stable `Function`-built import factory (`const load = new Function("m", "return import(m)")`).
    fn late_import_call(&mut self, call: &CallExpression<'a>) {
        let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
            return;
        };
        let Some(symbol) = semantic::referenced_symbol(identifier, self.eval.semantic().scoping())
        else {
            return;
        };
        let Some(argument_index) = self
            .wrappers
            .late_import_bindings
            .get(&symbol)
            .map(|entry| entry.argument)
        else {
            return;
        };
        let optional = self.try_depth > 0;
        let complete = call
            .arguments
            .get(argument_index)
            .and_then(Argument::as_expression)
            .is_some_and(|argument| {
                self.add_evaluated_specifiers(
                    argument,
                    true,
                    optional,
                    false,
                    EdgeOrigin::DynamicImport,
                )
            });
        if !complete {
            self.warn_unanalyzed_load(
                format!(
                    "{}: a `Function`-built import with a non-literal argument cannot be analyzed",
                    self.path.display()
                ),
                WarningHint::IncludeDynamicFiles,
                true,
                true,
            );
        }
    }

    /// Browserify module-table `require` wrapper call.
    fn module_wrapper_require_call(&mut self, call: &CallExpression<'a>) {
        let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
            return;
        };
        let Some(symbol) = semantic::referenced_symbol(identifier, self.eval.semantic().scoping())
        else {
            return;
        };
        let Some(dependencies) = self.wrappers.module_wrapper_requires.get(&symbol).copied() else {
            return;
        };
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let Some(specifier) = self
            .eval
            .eval_with_mode(argument, ParamMode::None)
            .exact_string()
            .map(str::to_owned)
        else {
            return;
        };
        if wrappers::module_wrapper_external_specifier(
            dependencies,
            &specifier,
            self.eval.semantic(),
        ) {
            self.add(
                specifier,
                false,
                self.try_depth > 0,
                false,
                EdgeOrigin::StaticRequire,
            );
        }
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
        let origin = if resolve_only {
            EdgeOrigin::ResolveOnly
        } else {
            EdgeOrigin::StaticRequire
        };

        let complete = expression.is_some_and(|arg| {
            self.add_evaluated_specifiers(arg, is_import, optional, resolve_only, origin)
        });
        if complete {
            return;
        }

        let static_module_dir = !optional
            && !resolve_only
            && expression.is_some_and(|arg| self.add_static_module_dir(arg, Reach::Required));
        if static_module_dir {
            return;
        }

        let platform_packages = if resolve_only && expression.is_some() {
            self.record_platform_optional_packages()
        } else {
            Vec::new()
        };
        if platform_packages.is_empty() {
            self.warn_unanalyzed_load(
                format!(
                    "{}: `{target}{member}(...)` with a non-literal argument cannot be analyzed",
                    self.path.display()
                ),
                WarningHint::WithBuiltinAndInclude,
                true,
                package_local
                    && expression
                        .is_some_and(|arg| is_package_local_target(arg, self.eval.semantic())),
            );
        } else {
            self.warnings.push(Warning::new(
                format!(
                    "{}: `{target}{member}(...)` with a non-literal argument cannot be analyzed; including matching platform optional package(s) {} automatically",
                    self.path.display(),
                    platform_packages.join(", ")
                ),
                false,
            ));
        }
    }

    fn module_load_target<'e>(
        &mut self,
        callee: &'e Expression<'a>,
    ) -> Option<ModuleLoadTarget<'e>> {
        let kind = match callee.without_parentheses() {
            Expression::Identifier(identifier) if self.is_require_binding(identifier) => {
                ModuleLoadCallee::Require(identifier.name.as_str())
            }
            Expression::CallExpression(call)
                if wrappers::is_importer_require_call(call, self.eval.semantic()) =>
            {
                ModuleLoadCallee::CreateRequire
            }
            Expression::StaticMemberExpression(member) => {
                if member.property.name == "getBuiltinModule"
                    && self.eval.is_process_object(&member.object)
                {
                    ModuleLoadCallee::GetBuiltinModule
                } else {
                    let semantic = self.eval.semantic();
                    match member.object.without_parentheses() {
                        Expression::ImportMeta(_) if member.property.name == "resolve" => {
                            ModuleLoadCallee::ImportMetaResolve
                        }
                        Expression::CallExpression(call)
                            if member.property.name == "resolve"
                                && wrappers::is_importer_require_call(call, semantic) =>
                        {
                            ModuleLoadCallee::CreateRequireResolve
                        }
                        Expression::Identifier(object) => {
                            match (object.name.as_str(), member.property.name.as_str()) {
                                (name, "resolve") if self.is_require_binding(object) => {
                                    ModuleLoadCallee::RequireResolve(name)
                                }
                                ("module", "require")
                                    if object.is_global_reference(semantic.scoping()) =>
                                {
                                    ModuleLoadCallee::ModuleRequire
                                }
                                _ => return None,
                            }
                        }
                        _ => return None,
                    }
                }
            }
            _ => return None,
        };

        Some(match kind {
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
        if self.eval.importer_url_stable() {
            return true;
        }
        self.warn_unanalyzed_load(
            format!(
                "{}: `{call}(...)` may use a changed URL because this module also uses `import.meta`",
                self.path.display()
            ),
            WarningHint::IncludeDynamicFiles,
            true,
            true,
        );
        false
    }

    /// Evaluate a dynamic module-load argument via [`crate::eval::Evaluator`]
    /// and add every concrete string or rooted path target. Returns `true` only
    /// when every branch of the argument evaluated completely.
    fn add_evaluated_specifiers(
        &mut self,
        expression: &Expression<'a>,
        is_import: bool,
        optional: bool,
        resolve_only: bool,
        origin: EdgeOrigin,
    ) -> bool {
        let target = self.eval.unwrap_path_to_file_url(expression);
        if let Some(path) = self.eval.eval_module_url_path(target) {
            self.add(
                path_specifier(&path),
                is_import,
                optional,
                resolve_only,
                origin,
            );
            return true;
        }
        let value = self.eval.eval_with_mode(target, ParamMode::AllowEscaping);
        let mut added = false;
        let mut complete = true;
        for part in value.into_parts() {
            match part {
                Value::String(specifier) => {
                    self.add(specifier, is_import, optional, resolve_only, origin);
                    added = true;
                }
                Value::Path(path_val) => {
                    if let Some(rooted) = path_val.normalized_rooted() {
                        self.add(
                            path_specifier(&rooted),
                            is_import,
                            optional,
                            resolve_only,
                            origin,
                        );
                        added = true;
                    } else {
                        complete = false;
                    }
                }
                _ => complete = false,
            }
        }
        added && complete
    }

    /// Record computed `PathGlob` candidate directories for `require`/`import`.
    fn add_static_module_dir(&mut self, expression: &Expression<'a>, reach: Reach) -> bool {
        let globs = self.eval.eval_module_globs(expression);
        let mut found = false;
        for glob in globs {
            if reach == Reach::Optional && (!glob.from_path_call || glob.extension.is_none()) {
                continue;
            }
            if !self.resolver.is_dir(&glob.dir)
                || pkg_util::is_installed_package_root(&glob.dir, self.resolver)
            {
                continue;
            }
            let filter = glob
                .extension
                .as_deref()
                .map_or_else(StaticDir::modules, |ext| StaticDir::extensions([ext]));
            let dirs = match reach {
                Reach::Required => &mut self.static_dirs,
                Reach::Optional => &mut self.guarded_dirs,
            };
            record_static_dir(dirs, glob.dir.clone(), filter);
            self.dir_origins
                .entry(glob.dir)
                .or_default()
                .insert(StaticDirOrigin::Directory);
            found = true;
        }
        found
    }

    /// `new Function(...)`/`Function(...)` hides imports from static analysis.
    /// Warn only when a literal body actually mentions `require(` or `import(`.
    pub(super) fn dynamic_function(
        &mut self,
        span: Span,
        callee: &Expression<'a>,
        arguments: &[Argument<'a>],
    ) {
        if wrappers::late_import(callee, arguments, self.eval.semantic()).is_some() {
            if !self.wrappers.late_import_factories.contains(&span) {
                self.warn_unanalyzed_load(
                    format!(
                        "{}: a `Function`-built import is not confined to direct calls in this module",
                        self.path.display()
                    ),
                    WarningHint::IncludeDynamicFiles,
                    true,
                    true,
                );
            }
            return;
        }
        if !semantic::is_function_constructor(callee, self.eval.semantic()) {
            return;
        }
        let body = arguments
            .iter()
            .filter_map(Argument::as_expression)
            .filter_map(|expression| match expression.without_parentheses() {
                Expression::StringLiteral(literal) => Some(js_string(literal.value)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !body.contains("require(") && !body.contains("import(") {
            return;
        }
        self.warn_unanalyzed_load(
            format!(
                "{}: code built with `Function` is not analyzed",
                self.path.display()
            ),
            WarningHint::IncludeDynamicFiles,
            false,
            true,
        );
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
                package_root.clone(),
                StaticDir::runtime_package(),
            );
            self.dir_origins
                .entry(package_root)
                .or_default()
                .insert(StaticDirOrigin::PlatformOptional(name.clone()));
            included.push(name.clone());
        }
        included
    }

    fn record_package_fallback(&mut self) -> Option<PathBuf> {
        let root = self.package_fallback_root()?.to_path_buf();
        record_static_dir(
            &mut self.guarded_dirs,
            root.clone(),
            StaticDir::runtime_package(),
        );
        self.dir_origins
            .entry(root.clone())
            .or_default()
            .insert(StaticDirOrigin::PackageFallback(root.clone()));
        Some(root)
    }

    fn warn_unanalyzed_load(
        &mut self,
        summary: String,
        hint: WarningHint,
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
}

/// Whether `Worker` options leave the first argument a filename (i.e. cannot
/// set `eval: true`).
fn worker_options_are_filename(arguments: &[Argument<'_>]) -> bool {
    let Some(options) = arguments.get(1).and_then(Argument::as_expression) else {
        return true;
    };
    let Some(object) = ast_util::plain_object(options) else {
        return false;
    };
    object.properties.iter().all(|entry| {
        let ObjectPropertyKind::ObjectProperty(property) = entry else {
            return true;
        };
        ast_util::property_key(&property.key) != Some("eval")
            || matches!(
                property.value.without_parentheses(),
                Expression::BooleanLiteral(literal) if !literal.value
            )
    })
}

fn resolve_relative_dependency(
    specifier: &str,
    from: &Path,
    resolver: &thinpack_resolve::Resolver<'_>,
) -> Option<PathBuf> {
    if !thinpack_resolve::is_relative_specifier(specifier) {
        return None;
    }
    let target = resolver
        .resolve_path_with_conditions(specifier, from, Conditions::import())
        .ok()?;
    thinpack_resolve::is_javascript(&target).then_some(target)
}

/// Whether a dynamic module specifier can name a file in the module's own
/// package (relative literal, `__dirname`, `__filename`, `import.meta.url`/`dirname`).
fn is_package_local_target(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    local_target(expression, semantic, &mut FxHashSet::default())
}

fn local_target(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    visiting: &mut FxHashSet<SymbolId>,
) -> bool {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => literal
            .value
            .as_str()
            .is_some_and(thinpack_resolve::is_relative_specifier),
        Expression::TemplateLiteral(template) => {
            template
                .quasis
                .first()
                .and_then(|quasi| quasi.value.cooked)
                .and_then(oxc_str::JSStr::as_str)
                .is_some_and(|prefix| {
                    is_relative_template_prefix(prefix, template.expressions.is_empty())
                })
                || template
                    .expressions
                    .iter()
                    .any(|expression| local_target(expression, semantic, visiting))
        }
        Expression::Identifier(identifier) => {
            if matches!(identifier.name.as_str(), "__dirname" | "__filename") {
                return true;
            }
            let Some(symbol) = semantic::referenced_symbol(identifier, semantic.scoping()) else {
                return false;
            };
            if !visiting.insert(symbol) {
                return false;
            }
            let local = semantic::assigned_values(symbol, semantic)
                .into_iter()
                .any(|value| local_target(value, semantic, visiting));
            visiting.remove(&symbol);
            local
        }
        Expression::StaticMemberExpression(member) => {
            matches!(
                member.object.without_parentheses(),
                Expression::ImportMeta(_)
            ) && matches!(member.property.name.as_str(), "url" | "dirname")
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            local_target(&binary.left, semantic, visiting)
                || local_target(&binary.right, semantic, visiting)
        }
        Expression::CallExpression(call) => {
            let receiver_local = matches!(
                call.callee.without_parentheses(),
                Expression::StaticMemberExpression(member)
                    if local_target(&member.object, semantic, visiting)
            );
            receiver_local
                || call.arguments.iter().any(|argument| {
                    argument
                        .as_expression()
                        .is_some_and(|argument| local_target(argument, semantic, visiting))
                })
        }
        Expression::NewExpression(expression) => expression.arguments.iter().any(|argument| {
            argument
                .as_expression()
                .is_some_and(|argument| local_target(argument, semantic, visiting))
        }),
        Expression::TaggedTemplateExpression(tagged)
            if semantic::is_string_raw_tag(&tagged.tag, semantic) =>
        {
            tagged.quasi.quasis.first().is_some_and(|quasi| {
                is_relative_template_prefix(
                    quasi.value.raw.as_str(),
                    tagged.quasi.expressions.is_empty(),
                )
            }) || tagged
                .quasi
                .expressions
                .iter()
                .any(|expression| local_target(expression, semantic, visiting))
        }
        Expression::ConditionalExpression(branch) => {
            local_target(&branch.consequent, semantic, visiting)
                || local_target(&branch.alternate, semantic, visiting)
        }
        Expression::LogicalExpression(logical) => {
            local_target(&logical.left, semantic, visiting)
                || local_target(&logical.right, semantic, visiting)
        }
        Expression::ArrayExpression(array) => array.elements.iter().any(|element| {
            element
                .as_expression()
                .is_some_and(|element| local_target(element, semantic, visiting))
        }),
        _ => false,
    }
}

fn is_relative_template_prefix(prefix: &str, exact: bool) -> bool {
    if exact {
        thinpack_resolve::is_relative_specifier(prefix)
    } else {
        !matches!(prefix, "." | "..") && thinpack_resolve::is_relative_specifier(prefix)
    }
}
