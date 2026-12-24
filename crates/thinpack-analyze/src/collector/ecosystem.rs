//! Ecosystem-specific discovery: pino transports, yargs `commandDir`,
//! `require-directory`, `node-gyp-build`, `node-pre-gyp`, `bindings`, and
//! `require-addon`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use oxc_ast::ast::{Argument, CallExpression, Expression, ObjectPropertyKind};
use thinpack_resolve::{Conditions, Resolver};

use super::assets::{directory_options, path_matches_extensions};
use super::{SpecifierCollector, path_specifier};
use crate::{
    StaticDir, Warning, ast_util, discovery, manifest, prebuild, record_static_dir, require,
    semantic_util, static_path,
};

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

impl<'a> SpecifierCollector<'a, '_> {
    /// Record the literal pino transport targets configured in a logger or
    /// transport call. Pino resolves these through `createRequire` at run time,
    /// so the analyzer adds each installed target as a module edge and warns
    /// when a literal target is not installed.
    pub(super) fn record_pino_transport(&mut self, call: &CallExpression<'a>) {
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

    pub(super) fn record_discovery_call(&mut self, call: &CallExpression<'a>) {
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
