//! Sink-driven static asset extraction for `fs` read/directory/write APIs,
//! `new URL('./asset', import.meta.url)`, and `fileURLToPath(...)`.

use std::path::PathBuf;

use oxc_ast::ast::{Argument, CallExpression, Expression};
use oxc_semantic::{Semantic, SymbolId};
use oxc_span::GetSpan;
use thinpack_resolve::normalize;

use super::ModuleExtractor;
use crate::eval::value::{PathValue, Value};
use crate::eval::{ParamMode, semantic};
use crate::{StaticDir, StaticDirOrigin, Warning, WarningHint, pkg_util, record_static_dir};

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

fn is_live_cwd_dir(path: &std::path::Path) -> bool {
    path.as_os_str().is_empty() || path == std::path::Path::new(".")
}

pub(super) fn may_be_module_url_asset(expression: &Expression<'_>) -> bool {
    matches!(
        expression.get_inner_expression(),
        Expression::NewExpression(_)
            | Expression::CallExpression(_)
            | Expression::Identifier(_)
            | Expression::StaticMemberExpression(_)
            | Expression::ComputedMemberExpression(_)
            | Expression::ConditionalExpression(_)
            | Expression::LogicalExpression(_)
            | Expression::SequenceExpression(_)
    )
}

/// Match `readFile`/`readFileSync`/`createReadStream` (and `.promises.readFile`)
/// ONLY on opaque webpack/minified numeric-id module receivers (`const n = r(9896)`),
/// never on arbitrary local objects.
fn opaque_asset_read_api(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
) -> Option<&'static str> {
    let member = call.callee.without_parentheses().as_member_expression()?;
    let method = member
        .static_property_name()
        .and_then(oxc_str::JSStr::as_str)?;
    let object = member.object().without_parentheses();
    if semantic::is_opaque_module_receiver(object, semantic) {
        return match method {
            "readFile" => Some("fs.readFile"),
            "readFileSync" => Some("fs.readFileSync"),
            "createReadStream" => Some("fs.createReadStream"),
            _ => None,
        };
    }
    if method == "readFile"
        && let Expression::StaticMemberExpression(inner) = object
        && inner.property.name == "promises"
        && semantic::is_opaque_module_receiver(&inner.object, semantic)
    {
        return Some("fs.promises.readFile");
    }
    None
}

impl<'a> ModuleExtractor<'a, '_> {
    /// Record paths created, written, or deleted by proven `fs` calls so later
    /// read diagnostics do not warn about runtime host paths.
    pub(super) fn record_mutated_fs_path(&mut self, call: &CallExpression<'a>) {
        if self
            .eval
            .match_fs_call(call, FS_WRITE_FIRST_ARG_DIRECT, FS_WRITE_FIRST_ARG_PROMISES)
            .is_some()
            && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
        {
            self.record_mutated_path_expr(argument);
        }
        if self
            .eval
            .match_fs_call(
                call,
                FS_WRITE_SECOND_ARG_DIRECT,
                FS_WRITE_SECOND_ARG_PROMISES,
            )
            .is_some()
            && let Some(argument) = call.arguments.get(1).and_then(Argument::as_expression)
        {
            self.record_mutated_path_expr(argument);
        }
        if self
            .eval
            .match_fs_call(call, &["open", "openSync"], &["open"])
            .is_some()
            && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
            && let Some(flags) = call.arguments.get(1).and_then(Argument::as_expression)
            && self
                .eval
                .eval_with_mode(flags, ParamMode::None)
                .exact_string()
                .is_some_and(|flags| flags.contains(['w', 'a', '+', 'x']))
        {
            self.record_mutated_path_expr(argument);
        }
    }

    fn record_mutated_path_expr(&mut self, expression: &Expression<'a>) {
        if let Some(symbol) = self.stable_identifier_symbol(expression) {
            self.mutated_symbols.insert(symbol);
        }
        let value = self.eval.eval(expression);
        for part in value.into_parts() {
            let path_val = match part {
                Value::Path(p) => p,
                Value::String(s) => PathValue::from_str(&s),
                _ => continue,
            };
            match path_val {
                PathValue::Rooted(path) if path.has_root() => {
                    self.mutated_paths
                        .insert(MutatedPath::Rooted(normalize(&path)));
                }
                PathValue::Relative(path) => {
                    self.mutated_paths
                        .insert(MutatedPath::Relative(normalize(&path)));
                }
                PathValue::Rooted(_) | PathValue::CwdRelative => {}
            }
        }
    }

    /// Record assets read through `fs.readFileSync`, `fs.readFile`,
    /// `fs.createReadStream`, or `fs.promises.readFile`. Proven `fs` bindings
    /// evaluate with confined same-file parameter propagation and emit missing
    /// or cwd-relative diagnostics; opaque bundled module receivers only record
    /// existing rooted assets without parameter propagation or warnings.
    pub(super) fn static_asset(&mut self, call: &CallExpression<'a>) {
        let proven_api = self.eval.match_fs_call(
            call,
            &["readFile", "readFileSync", "createReadStream"],
            &["readFile"],
        );
        let (api, param_mode, proven) = if let Some(api) = proven_api {
            (api, ParamMode::ConfinedOnly, true)
        } else if let Some(api) = opaque_asset_read_api(call, self.eval.semantic()) {
            (api, ParamMode::None, false)
        } else {
            return;
        };
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let symbol = self.stable_identifier_symbol(argument);
        let value = self.eval.eval_with_mode(argument, param_mode);
        for part in value.into_parts() {
            match part {
                Value::Path(path_val) => {
                    self.record_asset_path_value(path_val, api, argument, symbol, proven);
                }
                Value::String(text) => {
                    self.record_asset_path_value(
                        PathValue::from_str(&text),
                        api,
                        argument,
                        symbol,
                        proven,
                    );
                }
                Value::PathGlob { dir, .. } => {
                    if proven {
                        self.record_computed_directory(dir);
                    } else if dir != self.base && dir.starts_with(self.package_or_base_root()) {
                        self.record_directory(dir);
                    }
                }
                _ => {}
            }
        }
    }

    fn record_asset_path_value(
        &mut self,
        path_val: PathValue,
        api: &'static str,
        argument: &Expression<'a>,
        symbol: Option<SymbolId>,
        proven: bool,
    ) {
        match path_val {
            PathValue::Rooted(path) if path.has_root() => {
                self.record_asset(normalize(&path), api, symbol, proven);
            }
            PathValue::Relative(path) if proven => {
                self.record_unrooted_asset(argument, Some(normalize(&path)), symbol);
            }
            PathValue::CwdRelative if proven => {
                self.record_unrooted_asset(argument, None, symbol);
            }
            PathValue::Rooted(_) | PathValue::Relative(_) | PathValue::CwdRelative => {}
        }
    }

    /// Record directories enumerated through proven `fs.readdir`,
    /// `fs.readdirSync`, or `fs.promises.readdir`.
    pub(super) fn static_directory(&mut self, call: &CallExpression<'a>) {
        if self
            .eval
            .match_fs_call(call, &["readdir", "readdirSync"], &["readdir"])
            .is_none()
        {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        let symbol = self.stable_identifier_symbol(argument);
        let value = self.eval.eval(argument);
        for part in value.into_parts() {
            match part {
                Value::Path(PathValue::Rooted(path)) if path.has_root() => {
                    self.record_directory(normalize(&path));
                }
                Value::String(text) => match PathValue::from_str(&text) {
                    PathValue::Rooted(path) if path.has_root() => {
                        self.record_directory(normalize(&path));
                    }
                    PathValue::Relative(path) => {
                        let normalized = normalize(&path);
                        if !is_live_cwd_dir(&normalized) {
                            self.record_unrooted_asset(argument, Some(normalized), symbol);
                        }
                    }
                    PathValue::CwdRelative | PathValue::Rooted(_) => {}
                },
                Value::Path(PathValue::Relative(path)) => {
                    let normalized = normalize(&path);
                    if !is_live_cwd_dir(&normalized) {
                        self.record_unrooted_asset(argument, Some(normalized), symbol);
                    }
                }
                Value::PathGlob { dir, .. } => {
                    self.record_computed_directory(dir);
                }
                _ => {}
            }
        }
    }

    /// Record a local file named by a literal `new URL('./asset', import.meta.url)`
    /// (or its `.href` / `import.meta.resolve(...)` base) in a stable binding,
    /// object property, or member assignment.
    pub(super) fn record_module_url_asset(&mut self, expression: &Expression<'a>) {
        if !may_be_module_url_asset(expression) {
            return;
        }
        let Some(path) = self.eval.eval_module_url_path(expression) else {
            return;
        };
        if path != self.path && self.resolver.is_file(&path) {
            self.record_data_asset(path, "new URL");
        }
    }

    /// Record an existing non-JavaScript file inside this package named by
    /// `fileURLToPath(new URL(...))`.
    pub(super) fn static_file_url_asset(&mut self, call: &CallExpression<'a>) {
        let Some(argument) = self.eval.file_url_to_path_arg(call) else {
            return;
        };
        let value = self.eval.eval_with_mode(argument, ParamMode::None);
        let path = match value {
            Value::Path(PathValue::Rooted(path)) if path.has_root() => normalize(&path),
            Value::Path(PathValue::Relative(path)) => {
                self.record_unrooted_asset(argument, Some(normalize(&path)), None);
                return;
            }
            Value::Path(PathValue::CwdRelative) => {
                self.record_unrooted_asset(argument, None, None);
                return;
            }
            _ => return,
        };
        let root = self.package_or_base_root();
        if path == self.path
            || path == root
            || !path.starts_with(root)
            || !self.resolver.is_file(&path)
            || thinpack_resolve::is_javascript(&path)
        {
            return;
        }
        self.record_data_asset(path, "fileURLToPath");
    }

    fn record_asset(
        &mut self,
        path: PathBuf,
        api: &'static str,
        symbol: Option<SymbolId>,
        proven: bool,
    ) {
        if self.resolver.is_file(&path) {
            self.record_data_asset(path, api);
        } else if proven {
            self.pending_missing_assets
                .push(MissingAsset { path, symbol });
        }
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
        record_static_dir(&mut self.static_dirs, path.clone(), filter);
        self.dir_origins
            .entry(path)
            .or_default()
            .insert(StaticDirOrigin::Directory);
        true
    }

    fn record_computed_directory(&mut self, directory: PathBuf) -> bool {
        if self.package_fallback_root() == Some(directory.as_path()) {
            record_static_dir(
                &mut self.guarded_dirs,
                directory.clone(),
                StaticDir::runtime_assets(),
            );
            self.dir_origins
                .entry(directory.clone())
                .or_default()
                .insert(StaticDirOrigin::PackageFallback(directory.clone()));
            self.warnings.push(Warning::new(
                format!(
                    "{}: computed asset directory {} cannot be analyzed; including the runtime files of package {} automatically",
                    self.path.display(),
                    directory.display(),
                    directory.display()
                ),
                true,
            ));
            return true;
        }
        let boundary = self.package_or_base_root();
        if directory == self.base || !directory.starts_with(boundary) {
            return false;
        }
        self.record_directory(directory)
    }

    fn record_unrooted_asset(
        &mut self,
        expression: &Expression<'_>,
        path: Option<PathBuf>,
        symbol: Option<SymbolId>,
    ) {
        let span = expression.span();
        let source = self.program.source_text;
        let snippet = source
            .get(span.start as usize..span.end as usize)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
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
            self.warnings.push(Warning::with_hint(
                format!(
                    "{}: static asset path{path} is relative to the process working directory (cwd) and cannot be analyzed",
                    self.path.display()
                ),
                false,
                WarningHint::IncludePath,
            ));
        }
    }

    fn stable_identifier_symbol(&self, expression: &Expression<'_>) -> Option<SymbolId> {
        let Expression::Identifier(identifier) = expression.without_parentheses() else {
            return None;
        };
        let scoping = self.eval.semantic().scoping();
        let symbol = semantic::referenced_symbol(identifier, scoping)?;
        (!scoping.symbol_is_mutated(symbol) && scoping.symbol_redeclarations(symbol).is_empty())
            .then_some(symbol)
    }
}
