use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};

use thinpack_core::{BuiltinSources, file_url, js_string_literal, path_from_url};
use thinpack_engine::{ModuleError, ModuleHost, ModuleLoader, ModuleSource, ResolvedModule};
use thinpack_resolve::{FileSystem, Format};
use url::Url;

use crate::ModuleFs;
#[cfg(feature = "esm-hooks")]
use crate::error::HookError;
use crate::error::LoaderError;
#[cfg(feature = "esm-hooks")]
use crate::hook::{HookHost, HookRuntimeFactory};
use crate::ops::node_builtin_name;

#[cfg(feature = "esm-hooks")]
#[derive(Debug)]
struct HookLoad {
    format: String,
    source: String,
}

struct ResolvedFile {
    format: Format,
    path: PathBuf,
}

#[derive(Clone, Copy)]
enum SourceOrigin<'a> {
    /// Source from a load hook; `CommonJS` facades embed it.
    #[cfg(feature = "esm-hooks")]
    HookLoad,
    /// Source from the default loader, with the resolved path when its URL was cached.
    Default(Option<&'a Path>),
}

pub struct EsmLoader {
    fs: ModuleFs,
    builtins: BuiltinSources,
    /// Export names read from the live `module.exports` of a builtin when its import was
    /// resolved. A static scan cannot see the alias assignments builtins use; Node reads
    /// `ObjectKeys(module.exports)` and builds the facade once per module. The probe also
    /// adds getter-backed names the module declares, since reading a getter to discover it
    /// could initialize a capability the template omitted.
    builtin_exports: RefCell<HashMap<String, BTreeSet<String>>>,
    resolved_files: RefCell<HashMap<String, ResolvedFile>>,
    #[cfg(feature = "esm-hooks")]
    hook_loads: RefCell<HashMap<String, HookLoad>>,
    #[cfg(feature = "esm-hooks")]
    hook_attributes: RefCell<HashMap<String, String>>,
    #[cfg(feature = "esm-hooks")]
    hook_factory: RefCell<Option<HookRuntimeFactory>>,
    #[cfg(feature = "esm-hooks")]
    hook_host: RefCell<Option<HookHost>>,
    #[cfg(feature = "esm-hooks")]
    in_hook: Cell<bool>,
    #[cfg(feature = "esm-hooks")]
    sync_hooks: Cell<bool>,
    in_require: Cell<usize>,
}

#[derive(Debug)]
pub(crate) struct RequireGuard<'a>(&'a Cell<usize>);

impl Drop for RequireGuard<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1);
    }
}

impl fmt::Debug for EsmLoader {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("EsmLoader").finish_non_exhaustive()
    }
}

impl EsmLoader {
    #[must_use]
    pub fn new(fs: ModuleFs, builtins: BuiltinSources) -> Self {
        Self {
            fs,
            builtins,
            builtin_exports: RefCell::new(HashMap::new()),
            resolved_files: RefCell::new(HashMap::new()),
            #[cfg(feature = "esm-hooks")]
            hook_loads: RefCell::new(HashMap::new()),
            #[cfg(feature = "esm-hooks")]
            hook_attributes: RefCell::new(HashMap::new()),
            #[cfg(feature = "esm-hooks")]
            hook_factory: RefCell::new(None),
            #[cfg(feature = "esm-hooks")]
            hook_host: RefCell::new(None),
            #[cfg(feature = "esm-hooks")]
            in_hook: Cell::new(false),
            #[cfg(feature = "esm-hooks")]
            sync_hooks: Cell::new(false),
            in_require: Cell::new(0),
        }
    }

    #[cfg(feature = "esm-hooks")]
    #[must_use]
    pub fn with_hooks(fs: ModuleFs, builtins: BuiltinSources, hooks: HookRuntimeFactory) -> Self {
        let loader = Self::new(fs, builtins);
        *loader.hook_factory.borrow_mut() = Some(hooks);
        loader
    }

    /// Whether `module.register` hooks are installed and applicable to this load.
    /// `require(esm)` is synchronous in Node and bypasses the asynchronous hooks.
    #[cfg(feature = "esm-hooks")]
    pub(crate) fn async_active(&self) -> bool {
        self.in_require.get() == 0
            && self
                .hook_host
                .borrow()
                .as_ref()
                .is_some_and(HookHost::active)
    }

    pub(crate) fn enter_require(&self) -> RequireGuard<'_> {
        self.in_require.set(self.in_require.get() + 1);
        RequireGuard(&self.in_require)
    }

    #[cfg(feature = "esm-hooks")]
    pub(crate) fn activate_sync_hooks(&self) {
        self.sync_hooks.set(true);
    }

    pub(crate) fn resolve_default(
        &self,
        specifier: &str,
        referrer: &str,
    ) -> Result<Url, ModuleError> {
        let (url, resolved) = resolve(&self.fs, &self.builtins, specifier, referrer)?;
        if let Some((format, path)) = resolved {
            self.resolved_files
                .borrow_mut()
                .insert(url.as_str().to_owned(), ResolvedFile { format, path });
        }
        Ok(url)
    }

    pub(crate) fn resolved_format(&self, url: &Url) -> Option<Format> {
        self.resolved_files
            .borrow()
            .get(url.as_str())
            .map(|file| file.format)
    }

    #[cfg(feature = "esm-hooks")]
    pub(crate) fn register(&self, url: &str, data: Vec<u8>) -> Result<(), HookError> {
        let mut host = self.hook_host.borrow_mut();
        if host.is_none() {
            let factory = self.hook_factory.borrow_mut().take().ok_or_else(|| {
                HookError::new("Error", "module.register is unavailable in this loader")
            })?;
            *host = Some(HookHost::start(factory)?);
        }
        let Some(host) = host.as_mut() else {
            return Err(HookError::new(
                "Error",
                "the ESM loader hook host was not started",
            ));
        };
        host.register(url, data)
    }

    #[cfg(feature = "esm-hooks")]
    pub(crate) fn async_resolve(
        &self,
        specifier: &str,
        parent: &str,
        attributes: &str,
        conditions: &str,
    ) -> Result<String, HookError> {
        self.hook_host
            .borrow()
            .as_ref()
            .ok_or_else(|| HookError::new("Error", "the ESM loader hook host is not running"))?
            .resolve(specifier, parent, attributes, conditions)
    }

    #[cfg(feature = "esm-hooks")]
    pub(crate) fn async_load(
        &self,
        url: &str,
        format: &str,
        attributes: &str,
        conditions: &str,
    ) -> Result<(String, String), HookError> {
        self.hook_host
            .borrow()
            .as_ref()
            .ok_or_else(|| HookError::new("Error", "the ESM loader hook host is not running"))?
            .load(url, format, attributes, conditions)
    }

    #[cfg(feature = "esm-hooks")]
    fn hook_conditions(&self) -> String {
        let mut conditions = vec!["node".to_owned(), "import".to_owned()];
        conditions.extend(self.fs.custom_conditions().iter().cloned());
        conditions.join("\0")
    }

    #[cfg(feature = "esm-hooks")]
    fn resolve_with_hooks(
        &self,
        specifier: &str,
        referrer: &str,
        attributes: &[(String, String)],
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        let async_active = self.async_active();
        if !self.sync_hooks.get() && !async_active {
            return self
                .resolve_default(specifier, referrer)
                .map(|url| ResolvedModule::new(String::from(url)));
        }
        if self.in_hook.get() {
            return Err(ModuleError::new(
                "Error",
                "ERR_ESM_HOOK_REENTRANCY: an ESM loader hook tried to load a module",
            ));
        }

        let encoded = encode_attributes(attributes);
        self.in_hook.set(true);
        let reply = call_esm_bridge(host, specifier, referrer, &encoded);
        self.in_hook.set(false);
        let reply = reply?;
        if reply.is_empty() {
            return self
                .resolve_default(specifier, referrer)
                .map(|url| ResolvedModule::new(String::from(url)));
        }

        let mut parts = reply.splitn(3, '\0');
        let url = parts.next().unwrap_or_default();
        let specifier = Url::parse(url).map_err(|error| ModuleError::generic(error.to_string()))?;
        if let (Some(format), Some(source)) = (parts.next(), parts.next()) {
            self.hook_loads.borrow_mut().insert(
                specifier.as_str().to_owned(),
                HookLoad {
                    format: format.to_owned(),
                    source: source.to_owned(),
                },
            );
        } else if async_active && !attributes.is_empty() {
            self.hook_attributes
                .borrow_mut()
                .insert(specifier.as_str().to_owned(), encoded);
        }
        Ok(ResolvedModule::new(String::from(specifier)))
    }

    fn resolve_checked(
        &self,
        specifier: &str,
        referrer: &str,
        attributes: &[(String, String)],
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        #[cfg(feature = "esm-hooks")]
        let resolved = self.resolve_with_hooks(specifier, referrer, attributes, host)?;
        #[cfg(not(feature = "esm-hooks"))]
        let resolved = {
            let _ = (attributes, host);
            self.resolve_default(specifier, referrer)
                .map(|url| ResolvedModule::new(String::from(url)))?
        };

        // A template that omits a builtin must fail the import with the loader's own
        // `ERR_UNKNOWN_BUILTIN_MODULE`, so only a builtin this runtime carries is asked for
        // its exports.
        if resolved.specifier.starts_with("node:")
            && !self
                .builtin_exports
                .borrow()
                .contains_key(&resolved.specifier)
            && self.builtins.contains(&resolved.specifier)
        {
            let names = call_builtin_exports(host, &resolved.specifier)?;
            self.builtin_exports
                .borrow_mut()
                .insert(resolved.specifier.clone(), names);
        }
        Ok(resolved)
    }

    fn load_resolved(&self, url: &Url) -> Result<ModuleSource, ModuleError> {
        let builtin_exports = self.builtin_exports.borrow();
        let names = builtin_exports.get(url.as_str());
        #[cfg(feature = "esm-hooks")]
        let attributes = self
            .hook_attributes
            .borrow_mut()
            .remove(url.as_str())
            .unwrap_or_default();
        #[cfg(feature = "esm-hooks")]
        if let Some(hook_load) = self.hook_loads.borrow_mut().remove(url.as_str()) {
            return load_from_hook(&self.fs, &self.builtins, url, hook_load, names);
        }

        #[cfg(feature = "esm-hooks")]
        if self.async_active() {
            let conditions = self.hook_conditions();
            let resolved_format = self.resolved_format(url);
            let format =
                default_format(&self.fs, &self.builtins, url, resolved_format).unwrap_or("");
            return self
                .async_load(url.as_str(), format, &attributes, &conditions)
                .map_err(ModuleError::from)
                .and_then(|(format, source)| {
                    module_from_format(
                        &self.fs,
                        &self.builtins,
                        url,
                        &format,
                        source,
                        names,
                        SourceOrigin::HookLoad,
                    )
                });
        }

        if let Some(names) = names {
            return Ok(ModuleSource::javascript(facade(url.as_str(), names)));
        }
        let resolved_files = self.resolved_files.borrow();
        let resolved = resolved_files.get(url.as_str());
        let resolved_format = resolved.map(|file| file.format);
        let resolved_path = resolved.map(|file| file.path.as_path());
        default_source(
            &self.fs,
            &self.builtins,
            url,
            None,
            resolved_format,
            resolved_path,
        )
        .and_then(|(format, source)| {
            module_from_format(
                &self.fs,
                &self.builtins,
                url,
                format,
                source,
                None,
                SourceOrigin::Default(resolved_path),
            )
        })
    }
}

impl ModuleLoader for EsmLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        self.resolve_checked(specifier, referrer, &[], host)
    }

    fn resolve_with_attributes(
        &self,
        specifier: &str,
        referrer: &str,
        attributes: &[(String, String)],
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        self.resolve_checked(specifier, referrer, attributes, host)
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, ModuleError> {
        let url = Url::parse(specifier).map_err(|error| ModuleError::generic(error.to_string()))?;
        self.load_resolved(&url)
    }

    fn begin_sync_require(&self) {
        // Keep the counter incremented after the RAII guard is dropped; the
        // matching `end_sync_require` performs the decrement.
        std::mem::forget(self.enter_require());
    }

    fn end_sync_require(&self) {
        let count = self.in_require.get();
        debug_assert!(count > 0, "synchronous require guard underflow");
        self.in_require.set(count.saturating_sub(1));
    }
}

#[cfg(feature = "esm-hooks")]
fn encode_attributes(attributes: &[(String, String)]) -> String {
    let mut encoded = String::new();
    for (key, value) in attributes {
        if !encoded.is_empty() {
            encoded.push('\0');
        }
        encoded.push_str(key);
        encoded.push('\0');
        encoded.push_str(value);
    }
    encoded
}

#[cfg(feature = "esm-hooks")]
fn call_esm_bridge(
    host: &dyn ModuleHost,
    specifier: &str,
    referrer: &str,
    attributes: &str,
) -> Result<String, ModuleError> {
    host.call_global(
        "__thinpack_esm_resolve__",
        &[specifier, referrer, attributes],
    )
    .map_err(|error| ModuleError::from(HookError::from_module_error(error)))
}

fn call_builtin_exports(
    host: &dyn ModuleHost,
    specifier: &str,
) -> Result<BTreeSet<String>, ModuleError> {
    let names = host.call_global("__thinpack_builtin_exports__", &[specifier])?;
    Ok(names
        .split('\0')
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
}

pub(crate) fn resolve(
    fs: &ModuleFs,
    builtins: &BuiltinSources,
    specifier: &str,
    referrer: &str,
) -> Result<(Url, Option<(Format, PathBuf)>), ModuleError> {
    let parse_url =
        |url: &str| Url::parse(url).map_err(|error| ModuleError::generic(error.to_string()));
    if specifier.starts_with("node:") || specifier.starts_with("file:") {
        return parse_url(specifier).map(|url| (url, None));
    }
    if let Some(name) = node_builtin_name(builtins, specifier) {
        return parse_url(&name).map(|url| (url, None));
    }

    let parent_url = (!referrer.is_empty())
        .then(|| parse_url(referrer))
        .transpose()?;
    let parent = parent_url
        .as_ref()
        .map(|url| {
            path_from_url(url).ok_or_else(|| {
                ModuleError::generic(format!("cannot resolve `{specifier}` from `{referrer}`"))
            })
        })
        .transpose()?;
    let base = parent.as_deref().unwrap_or_else(|| Path::new("/"));
    let resolved =
        thinpack_resolve::resolve_with_conditions(specifier, base, fs, &fs.conditions(true))
            .map_err(|error| {
                if let (thinpack_resolve::Error::NotFound, Some(parent_url)) = (&error, &parent_url)
                    && !specifier.starts_with('#')
                {
                    let is_path = matches!(specifier, "." | "..")
                        || specifier.starts_with("./")
                        || specifier.starts_with("../")
                        || specifier.starts_with('/');
                    let url = is_path.then(|| parent_url.join(specifier).ok()).flatten();
                    return module_not_found(fs, specifier, url.as_ref(), Some(parent_url));
                }
                ModuleError::generic(format!(
                    "cannot resolve `{specifier}` from `{referrer}`: {}",
                    error.message(|path| fs.js_path(path))
                ))
            })?;
    let url = file_url(&resolved.path).ok_or_else(|| {
        ModuleError::generic(format!(
            "{} cannot be represented as a URL",
            fs.js_path(&resolved.path)
        ))
    })?;
    Ok((url, Some((resolved.format, resolved.path))))
}

fn module_not_found(
    fs: &ModuleFs,
    specifier: &str,
    url: Option<&Url>,
    referrer: Option<&Url>,
) -> ModuleError {
    let mut message = url.map_or_else(
        || format!("Cannot find package '{specifier}'"),
        |url| {
            let path = path_from_url(url).map_or_else(|| url.to_string(), |path| fs.js_path(&path));
            format!("Cannot find module '{path}'")
        },
    );
    if let Some(referrer) = referrer {
        let importer =
            path_from_url(referrer).map_or_else(|| referrer.to_string(), |path| fs.js_path(&path));
        write!(message, " imported from {importer}").unwrap();
    }
    LoaderError {
        code: "ERR_MODULE_NOT_FOUND",
        message,
        url: url.map(ToString::to_string),
    }
    .into()
}

fn collect_reexports(
    fs: &ModuleFs,
    path: &Path,
    reexports: &[String],
    names: &mut BTreeSet<String>,
    visited: &mut BTreeSet<PathBuf>,
) {
    visited.insert(path.to_path_buf());

    for specifier in reexports {
        let Ok(resolved) =
            thinpack_resolve::resolve_with_conditions(specifier, path, fs, &fs.conditions(false))
        else {
            continue;
        };
        if !visited.insert(resolved.path.clone()) {
            continue;
        }
        if resolved.format != Format::CommonJs {
            continue;
        }
        let Ok(contents) = fs.read(&resolved.path) else {
            continue;
        };
        let Ok(text) = String::from_utf8(contents) else {
            continue;
        };
        let analysis = thinpack_cjs_lexer::analyze(&text);
        names.extend(analysis.exports);
        collect_reexports(fs, &resolved.path, &analysis.reexports, names, visited);
    }
}

fn builtin_export_names(
    builtins: &BuiltinSources,
    source: &str,
    visited: &mut BTreeSet<String>,
) -> BTreeSet<String> {
    let analysis = thinpack_cjs_lexer::analyze(source);
    let mut names = analysis.exports;
    for specifier in analysis.reexports {
        if !visited.insert(specifier.clone()) {
            continue;
        }
        if let Some(inner) = builtins.get(&specifier) {
            names.extend(builtin_export_names(builtins, inner, visited));
        }
    }
    names
}
/// The format a URL loads as, without reading its source. A load hook receives this in
/// `context.format`, as Node determines the format before it calls the hook.
pub(crate) fn default_format(
    fs: &ModuleFs,
    builtins: &BuiltinSources,
    specifier: &Url,
    resolved_format: Option<Format>,
) -> Option<&'static str> {
    match specifier.scheme() {
        "node" => builtins.contains(specifier.as_str()).then_some("builtin"),
        "file" => resolved_format
            .or_else(|| thinpack_resolve::format_of(&path_from_url(specifier)?, fs).ok())
            .map(format_name),
        _ => None,
    }
}

const fn format_name(format: Format) -> &'static str {
    match format {
        Format::Json => "json",
        Format::Esm => "module",
        Format::CommonJs | Format::Native => "commonjs",
    }
}

pub(crate) fn default_source(
    fs: &ModuleFs,
    builtins: &BuiltinSources,
    specifier: &Url,
    referrer: Option<&Url>,
    resolved_format: Option<Format>,
    resolved_path: Option<&Path>,
) -> Result<(&'static str, String), ModuleError> {
    match specifier.scheme() {
        "node" => builtins
            .get(specifier.as_str())
            .map(|source| ("builtin", source.to_owned()))
            .ok_or_else(|| {
                LoaderError {
                    code: "ERR_UNKNOWN_BUILTIN_MODULE",
                    message: crate::missing_builtin_message(specifier.as_str()),
                    url: None,
                }
                .into()
            }),
        "file" => {
            let owned_path;
            let path = if let Some(path) = resolved_path {
                path
            } else {
                owned_path = path_from_url(specifier)
                    .ok_or_else(|| ModuleError::generic(format!("{specifier}: not a file URL")))?;
                &owned_path
            };
            if let Some(message) = crate::unstripped_typescript(fs, path) {
                return Err(LoaderError {
                    code: "ERR_UNKNOWN_FILE_EXTENSION",
                    message,
                    url: Some(specifier.to_string()),
                }
                .into());
            }
            let format = resolved_format
                .map_or_else(|| thinpack_resolve::format_of(path, fs), Ok)
                .map_err(|error| ModuleError::generic(error.message(|path| fs.js_path(path))))?;
            if format == Format::Native {
                return Ok(("commonjs", String::new()));
            }
            let bytes = fs.read(path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    module_not_found(fs, specifier.as_str(), Some(specifier), referrer)
                } else {
                    ModuleError::generic(format!("{}: {error}", fs.js_path(path)))
                }
            })?;
            let source = String::from_utf8(bytes).map_err(|_| {
                ModuleError::generic(format!("{}: module is not valid UTF-8", fs.js_path(path)))
            })?;
            Ok((format_name(format), source))
        }
        scheme => Err(ModuleError::generic(format!(
            "{specifier}: unsupported module scheme `{scheme}`"
        ))),
    }
}

#[cfg(feature = "esm-hooks")]
fn load_from_hook(
    fs: &ModuleFs,
    builtins: &BuiltinSources,
    specifier: &Url,
    hook_load: HookLoad,
    builtin_names: Option<&BTreeSet<String>>,
) -> Result<ModuleSource, ModuleError> {
    module_from_format(
        fs,
        builtins,
        specifier,
        &hook_load.format,
        hook_load.source,
        builtin_names,
        SourceOrigin::HookLoad,
    )
}

fn module_from_format(
    fs: &ModuleFs,
    builtins: &BuiltinSources,
    specifier: &Url,
    format: &str,
    source: String,
    builtin_names: Option<&BTreeSet<String>>,
    origin: SourceOrigin<'_>,
) -> Result<ModuleSource, ModuleError> {
    match format {
        "module" => Ok(ModuleSource::javascript(
            crate::source_transform::transform_source(&source).into_owned(),
        )),
        "json" => Ok(ModuleSource::json(source)),
        "commonjs" => {
            let (hook_source, path) = match origin {
                #[cfg(feature = "esm-hooks")]
                SourceOrigin::HookLoad => (true, None),
                SourceOrigin::Default(path) => (false, path),
            };
            let owned_path = path.is_none().then(|| path_from_url(specifier)).flatten();
            let path = path.or(owned_path.as_deref());
            let analysis = thinpack_cjs_lexer::analyze(&source);
            let mut names = analysis.exports;
            if let Some(path) = path {
                collect_reexports(
                    fs,
                    path,
                    &analysis.reexports,
                    &mut names,
                    &mut BTreeSet::new(),
                );
            }
            let id = path.map_or_else(|| specifier.as_str().to_owned(), |path| fs.js_path(path));
            let id = js_string_literal(&id);
            let url = js_string_literal(specifier.as_str());
            let mut facade = if hook_source {
                let source = crate::strip_hashbang(&source);
                let source = crate::source_transform::transform_source(&source);
                let source = js_string_literal(&source);
                format!(
                    "const __exports__ = globalThis.__thinpack_require_source__({id}, {url}, {source});\n"
                )
            } else {
                format!(
                    "const __exports__ = globalThis.__thinpack_require_resolved__({id}, {url});\n"
                )
            };
            append_named_exports(&mut facade, &names);
            Ok(ModuleSource::javascript(facade))
        }
        "builtin" => {
            let exports = builtin_names.map_or_else(
                || {
                    let names = builtin_export_names(builtins, &source, &mut BTreeSet::new());
                    facade(specifier.as_str(), &names)
                },
                |names| facade(specifier.as_str(), names),
            );
            Ok(ModuleSource::javascript(exports))
        }
        other => Err(ModuleError::generic(format!(
            "{specifier}: unsupported module format `{other}`"
        ))),
    }
}

fn facade(target: &str, names: &BTreeSet<String>) -> String {
    let mut source = format!(
        "const __exports__ = globalThis.__thinpack_require__({});\n",
        js_string_literal(target)
    );
    append_named_exports(&mut source, names);
    source
}

fn append_named_exports(source: &mut String, names: &BTreeSet<String>) {
    for name in names {
        if !is_export_name(name) {
            continue;
        }
        let _ = writeln!(source, "export const {name} = __exports__.{name};");
    }
    source.push_str("export default __exports__;\n");
}

/// Whether `name` can be declared by the facade source.
///
/// The lexer and `Object.keys` return every detected key, including `default`, keys that
/// are not identifiers, and reserved words. `default` is the facade's own default export,
/// `__exports__` is its binding, and the rest cannot be declared with `export const`.
fn is_export_name(name: &str) -> bool {
    if matches!(name, "default" | "__exports__") || is_reserved(name) {
        return false;
    }
    let mut bytes = name.bytes();
    match bytes.next() {
        Some(first) if is_identifier_start(first) => {}
        _ => return false,
    }
    bytes.all(is_identifier_part)
}

const fn is_identifier_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_' || byte == b'$'
}

const fn is_identifier_part(byte: u8) -> bool {
    is_identifier_start(byte) || byte.is_ascii_digit()
}

/// Words that cannot appear as a binding name in a module (strict mode).
const RESERVED: &str = "arguments await break case catch class const continue debugger delete do \
else enum eval export extends false finally for function if implements import in instanceof \
interface let new null package private protected public return static super switch this throw \
true try typeof var void while with yield";

fn is_reserved(name: &str) -> bool {
    RESERVED.split_whitespace().any(|reserved| reserved == name)
}

#[must_use]
pub fn is_esm(path: &Path, fs: &ModuleFs) -> bool {
    matches!(thinpack_resolve::format_of(path, fs), Ok(Format::Esm))
}
