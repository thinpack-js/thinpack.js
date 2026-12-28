use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use rustc_hash::FxHashMap;
#[cfg(feature = "esm-hooks")]
use rustc_hash::FxHashSet;
use thinpack_core::{BuiltinSources, file_url, js_string_literal, path_from_url};
use thinpack_engine::{JsError, ModuleHost, ModuleLoader, ModuleSource, ResolvedModule};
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

/// Caps for the one-shot `CommonJS` source cache so entries left behind by failed
/// module graphs or already-cached `CommonJS` modules cannot accumulate unboundedly.
const MAX_CJS_SOURCE_ENTRIES: usize = 128;
const MAX_CJS_SOURCE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct FsFingerprint {
    len: u64,
    modified: SystemTime,
}

fn fs_fingerprint(path: &Path) -> Option<FsFingerprint> {
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    Some(FsFingerprint {
        len: metadata.len(),
        modified,
    })
}

struct HostSourceGuard {
    path: PathBuf,
    fingerprint: FsFingerprint,
}

struct CachedCjsSource {
    source: String,
    host: Option<HostSourceGuard>,
    generation: u64,
}

#[derive(Default)]
struct CjsSourceCache {
    entries: FxHashMap<String, CachedCjsSource>,
    order: VecDeque<(String, u64)>,
    total_bytes: usize,
    next_generation: u64,
}

impl CjsSourceCache {
    fn insert(&mut self, url: String, source: String, host: Option<HostSourceGuard>) {
        let size = source.len();
        if let Some(previous) = self.entries.remove(&url) {
            self.total_bytes -= previous.source.len();
        }
        if size > MAX_CJS_SOURCE_BYTES {
            self.compact_order();
            return;
        }
        while self.entries.len() >= MAX_CJS_SOURCE_ENTRIES
            || self.total_bytes + size > MAX_CJS_SOURCE_BYTES
        {
            let Some((oldest_url, generation)) = self.order.pop_front() else {
                break;
            };
            if self
                .entries
                .get(&oldest_url)
                .is_some_and(|entry| entry.generation == generation)
                && let Some(removed) = self.entries.remove(&oldest_url)
            {
                self.total_bytes -= removed.source.len();
            }
        }
        let generation = self.next_generation;
        self.next_generation += 1;
        self.total_bytes += size;
        self.entries.insert(
            url.clone(),
            CachedCjsSource {
                source,
                host,
                generation,
            },
        );
        self.order.push_back((url, generation));
        self.compact_order();
    }

    fn take(&mut self, url: &str) -> Option<String> {
        let entry = self.entries.remove(url)?;
        self.total_bytes -= entry.source.len();
        if self.entries.is_empty() {
            self.order.clear();
        }
        match entry.host {
            None => Some(entry.source),
            Some(guard) => {
                (fs_fingerprint(&guard.path) == Some(guard.fingerprint)).then_some(entry.source)
            }
        }
    }

    fn compact_order(&mut self) {
        if self.entries.is_empty() {
            self.order.clear();
            return;
        }
        while let Some((head_url, generation)) = self.order.front() {
            let live = self
                .entries
                .get(head_url)
                .is_some_and(|entry| entry.generation == *generation);
            if live {
                break;
            }
            self.order.pop_front();
        }
        if self.order.len() > MAX_CJS_SOURCE_ENTRIES * 2 {
            self.order.retain(|(url, generation)| {
                self.entries
                    .get(url)
                    .is_some_and(|entry| entry.generation == *generation)
            });
        }
    }
}

#[derive(Clone, Copy)]
enum SourceOrigin<'a> {
    /// Source from a load hook; `CommonJS` facades embed it.
    #[cfg(feature = "esm-hooks")]
    HookLoad,
    /// Source from the default loader, with the resolved path when its URL was cached.
    Default {
        path: Option<&'a Path>,
        is_native: bool,
        cjs_fingerprint: Option<FsFingerprint>,
        stripped_host_ts: bool,
    },
}

pub struct EsmLoader {
    fs: ModuleFs,
    builtins: BuiltinSources,
    /// Export names read from the live `module.exports` of a builtin when its import was
    /// resolved. A static scan cannot see the alias assignments builtins use; Node reads
    /// `ObjectKeys(module.exports)` and builds the facade once per module. The probe also
    /// adds getter-backed names the module declares, since reading a getter to discover it
    /// could initialize a capability the template omitted.
    builtin_exports: RefCell<FxHashMap<String, BTreeSet<String>>>,
    resolved_files: RefCell<FxHashMap<String, ResolvedFile>>,
    /// Bounded one-shot cache of `CommonJS` sources already read while building an ESM facade,
    /// popped by `op_require_source` so evaluating the facade does not read the file twice.
    cjs_sources: RefCell<CjsSourceCache>,
    #[cfg(feature = "esm-hooks")]
    hook_loads: RefCell<FxHashMap<String, HookLoad>>,
    #[cfg(feature = "esm-hooks")]
    hook_loaded: RefCell<FxHashSet<String>>,
    #[cfg(feature = "esm-hooks")]
    hook_attributes: RefCell<FxHashMap<String, String>>,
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
            builtin_exports: RefCell::new(FxHashMap::default()),
            resolved_files: RefCell::new(FxHashMap::default()),
            cjs_sources: RefCell::new(CjsSourceCache::default()),
            #[cfg(feature = "esm-hooks")]
            hook_loads: RefCell::new(FxHashMap::default()),
            #[cfg(feature = "esm-hooks")]
            hook_loaded: RefCell::new(FxHashSet::default()),
            #[cfg(feature = "esm-hooks")]
            hook_attributes: RefCell::new(FxHashMap::default()),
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

    pub(crate) fn resolve_default(&self, specifier: &str, referrer: &str) -> Result<Url, JsError> {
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

    pub(crate) fn take_cjs_source(&self, url: &str) -> Option<String> {
        self.cjs_sources.borrow_mut().take(url)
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
    ) -> Result<ResolvedModule, JsError> {
        let async_active = self.async_active();
        if !self.sync_hooks.get() && !async_active {
            return self
                .resolve_default(specifier, referrer)
                .map(|url| ResolvedModule::new(String::from(url)));
        }
        if self.in_hook.get() {
            return Err(JsError::new(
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
        let specifier = Url::parse(url).map_err(|error| JsError::generic(error.to_string()))?;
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
    ) -> Result<ResolvedModule, JsError> {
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
            crate::record_builtin_trace(&resolved.specifier);
            let names = call_builtin_exports(host, &resolved.specifier)?;
            self.builtin_exports
                .borrow_mut()
                .insert(resolved.specifier.clone(), names);
        }
        Ok(resolved)
    }

    fn load_resolved(&self, url: &Url, host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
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
            self.hook_loaded
                .borrow_mut()
                .insert(url.as_str().to_owned());
            return self.load_from_hook(url, hook_load, names);
        }

        #[cfg(feature = "esm-hooks")]
        if self.async_active() {
            let conditions = self.hook_conditions();
            let resolved_format = self.resolved_format(url);
            let format =
                default_format(&self.fs, &self.builtins, url, resolved_format).unwrap_or("");
            self.hook_loaded
                .borrow_mut()
                .insert(url.as_str().to_owned());
            return self
                .async_load(url.as_str(), format, &attributes, &conditions)
                .map_err(JsError::from)
                .and_then(|(format, source)| {
                    self.module_from_format(url, &format, source, names, SourceOrigin::HookLoad)
                });
        }

        if let Some(names) = names {
            return Ok(ModuleSource::javascript(facade(url.as_str(), names)));
        }
        let resolved_files = self.resolved_files.borrow();
        let resolved = resolved_files.get(url.as_str());
        let resolved_format = resolved.map(|file| file.format);
        let resolved_path = resolved.map(|file| file.path.as_path());
        read_default_source(
            &self.fs,
            &self.builtins,
            url,
            None,
            resolved_format,
            resolved_path,
            Some(host),
        )
        .and_then(|loaded| {
            self.module_from_format(
                url,
                loaded.format,
                loaded.source,
                None,
                SourceOrigin::Default {
                    path: resolved_path,
                    is_native: loaded.is_native,
                    cjs_fingerprint: loaded.cjs_fingerprint,
                    stripped_host_ts: loaded.stripped_host_ts,
                },
            )
        })
    }

    #[cfg(feature = "esm-hooks")]
    fn load_from_hook(
        &self,
        specifier: &Url,
        hook_load: HookLoad,
        builtin_names: Option<&BTreeSet<String>>,
    ) -> Result<ModuleSource, JsError> {
        self.module_from_format(
            specifier,
            &hook_load.format,
            hook_load.source,
            builtin_names,
            SourceOrigin::HookLoad,
        )
    }

    fn module_from_format(
        &self,
        specifier: &Url,
        format: &str,
        mut source: String,
        builtin_names: Option<&BTreeSet<String>>,
        origin: SourceOrigin<'_>,
    ) -> Result<ModuleSource, JsError> {
        match format {
            "module" => Ok(ModuleSource::javascript(
                crate::source_transform::transform_source_owned(source),
            )),
            "json" => Ok(ModuleSource::json(source)),
            "commonjs" => {
                let (inline_source, path, is_native, cjs_fingerprint) = match origin {
                    #[cfg(feature = "esm-hooks")]
                    SourceOrigin::HookLoad => (true, None, false, None),
                    SourceOrigin::Default {
                        path,
                        is_native,
                        cjs_fingerprint,
                        stripped_host_ts,
                    } => (stripped_host_ts, path, is_native, cjs_fingerprint),
                };
                let owned_path = path.is_none().then(|| path_from_url(specifier)).flatten();
                let path = path.or(owned_path.as_deref());
                let analysis = thinpack_cjs_lexer::analyze(&source);
                let mut names = analysis.exports;
                if let Some(path) = path {
                    collect_reexports(
                        &self.fs,
                        path,
                        &analysis.reexports,
                        &mut names,
                        &mut BTreeSet::new(),
                    );
                }
                let id = path.map_or_else(
                    || specifier.as_str().to_owned(),
                    |path| self.fs.js_path(path),
                );
                let id = js_string_literal(&id);
                let url = js_string_literal(specifier.as_str());
                let mut facade = if inline_source {
                    crate::strip_hashbang_in_place(&mut source);
                    let source = crate::source_transform::rewrite_source(&source);
                    let source = js_string_literal(&source);
                    format!(
                        "const __exports__ = globalThis.__thinpack_require_source__({id}, {url}, {source});\n"
                    )
                } else {
                    if !is_native {
                        if path.is_some_and(|path| self.fs.is_packed(path)) {
                            self.cjs_sources.borrow_mut().insert(
                                specifier.as_str().to_owned(),
                                source,
                                None,
                            );
                        } else if let (Some(path), Some(fingerprint)) = (path, cjs_fingerprint) {
                            self.cjs_sources.borrow_mut().insert(
                                specifier.as_str().to_owned(),
                                source,
                                Some(HostSourceGuard {
                                    path: path.to_path_buf(),
                                    fingerprint,
                                }),
                            );
                        }
                    }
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
                        let names =
                            builtin_export_names(&self.builtins, &source, &mut BTreeSet::new());
                        facade(specifier.as_str(), &names)
                    },
                    |names| facade(specifier.as_str(), names),
                );
                Ok(ModuleSource::javascript(exports))
            }
            other => Err(JsError::generic(format!(
                "{specifier}: unsupported module format `{other}`"
            ))),
        }
    }
}

impl ModuleLoader for EsmLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        self.resolve_checked(specifier, referrer, &[], host)
    }

    fn resolve_with_attributes(
        &self,
        specifier: &str,
        referrer: &str,
        attributes: &[(String, String)],
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        self.resolve_checked(specifier, referrer, attributes, host)
    }

    fn load(&self, specifier: &str, host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
        let url = Url::parse(specifier).map_err(|error| JsError::generic(error.to_string()))?;
        self.load_resolved(&url, host)
    }

    fn load_bytecode(&self, specifier: &str) -> Option<Cow<'_, [u8]>> {
        #[cfg(feature = "esm-hooks")]
        if self.async_active() || self.hook_loaded.borrow().contains(specifier) {
            return None;
        }
        if !specifier.starts_with("file:") {
            return None;
        }
        let url = Url::parse(specifier).ok()?;
        // Precompiled ESM bytecode bakes the canonical `file:///__thinpack__/...`
        // module name; query/fragment variants must compile from source so each
        // URL keeps its distinct module identity and stack frame name.
        if url.query().is_some() || url.fragment().is_some() || url.host().is_some() {
            return None;
        }
        let path = path_from_url(&url)?;
        self.fs
            .read_bytecode(&path, thinpack_vfs::BytecodeKind::Module)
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
) -> Result<String, JsError> {
    host.call_global(
        "__thinpack_esm_resolve__",
        &[specifier, referrer, attributes],
    )
}

fn call_builtin_exports(
    host: &dyn ModuleHost,
    specifier: &str,
) -> Result<BTreeSet<String>, JsError> {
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
) -> Result<(Url, Option<(Format, PathBuf)>), JsError> {
    let parse_url =
        |url: &str| Url::parse(url).map_err(|error| JsError::generic(error.to_string()));
    if specifier.starts_with("node:") {
        if builtins.contains(specifier) {
            crate::record_builtin_trace(specifier);
        }
        return parse_url(specifier).map(|url| (url, None));
    }
    if specifier.starts_with("file:") {
        let url = parse_url(specifier)?;
        if thinpack_resolve::has_encoded_path_separator(url.path()) {
            return Err(invalid_module_specifier(specifier, referrer));
        }
        return Ok((canonicalize_file_url(fs, url), None));
    }
    if let Some(name) = node_builtin_name(builtins, specifier) {
        if builtins.contains(name.as_ref()) {
            crate::record_builtin_trace(name.as_ref());
        }
        return parse_url(&name).map(|url| (url, None));
    }

    let parent_url = (!referrer.is_empty())
        .then(|| parse_url(referrer))
        .transpose()?;
    let parent = parent_url
        .as_ref()
        .map(|url| {
            path_from_url(url).ok_or_else(|| {
                JsError::generic(format!("cannot resolve `{specifier}` from `{referrer}`"))
            })
        })
        .transpose()?;
    let base = parent.as_deref().unwrap_or_else(|| Path::new("/"));
    let url_suffix = match thinpack_resolve::parse_esm_path_specifier(specifier) {
        Err(_) => return Err(invalid_module_specifier(specifier, referrer)),
        Ok(Some(parsed)) if parsed.query.is_some() || parsed.fragment.is_some() => {
            let joined = parent_url
                .as_ref()
                .and_then(|parent| parent.join(specifier).ok())
                .or_else(|| Url::parse("file:///").ok()?.join(specifier).ok());
            Some(joined.map_or_else(
                || {
                    (
                        parsed.query.map(str::to_owned),
                        parsed.fragment.map(str::to_owned),
                    )
                },
                |joined| {
                    (
                        joined.query().map(str::to_owned),
                        joined.fragment().map(str::to_owned),
                    )
                },
            ))
        }
        Ok(_) => None,
    };
    let map_resolve_error = |error: thinpack_resolve::Error| {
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
        let module_error = JsError::generic(format!(
            "cannot resolve `{specifier}` from `{referrer}`: {}",
            error.message(|path| fs.js_path(path))
        ));
        match error {
            thinpack_resolve::Error::NotExported { .. } => {
                module_error.with_code("ERR_PACKAGE_PATH_NOT_EXPORTED")
            }
            thinpack_resolve::Error::InvalidPackage { .. } => {
                module_error.with_code("ERR_INVALID_PACKAGE_CONFIG")
            }
            thinpack_resolve::Error::Io { .. } => module_error.with_code("ERR_MODULE_READ"),
            thinpack_resolve::Error::NotFound => module_error,
        }
    };
    let resolved =
        thinpack_resolve::resolve_with_conditions(specifier, base, fs, fs.conditions(true))
            .map_err(map_resolve_error)?;
    let format = refine_format(&resolved.path, resolved.format, fs).map_err(map_resolve_error)?;
    let mut url = file_url(&resolved.path).ok_or_else(|| {
        JsError::generic(format!(
            "{} cannot be represented as a URL",
            fs.js_path(&resolved.path)
        ))
    })?;
    if let Some((query, fragment)) = url_suffix {
        url.set_query(query.as_deref());
        url.set_fragment(fragment.as_deref());
    }
    thinpack_core::trace::record_module(&resolved.path);
    Ok((url, Some((format, resolved.path))))
}

fn invalid_module_specifier(specifier: &str, referrer: &str) -> JsError {
    let mut message = format!(
        "Invalid module \"{specifier}\" must not include encoded \"/\" or \"\\\\\" characters"
    );
    if !referrer.is_empty() {
        let _ = write!(message, " imported from {referrer}");
    }
    LoaderError {
        code: "ERR_INVALID_MODULE_SPECIFIER",
        message,
        url: None,
    }
    .into()
}

/// Canonicalizes an existing `file:` URL through `fs.realpath`, matching Node's
/// ESM resolution so `import(fileUrl)` and `require(path)` share module identity
/// across symlinked directories (such as macOS `/var -> /private/var`) while
/// preserving query/fragment and leaving missing URLs untouched for error reporting.
fn canonicalize_file_url(fs: &ModuleFs, url: Url) -> Url {
    let Some(path) = path_from_url(&url) else {
        return url;
    };
    let Ok(canonical) = fs.realpath(&path) else {
        return url;
    };
    if canonical == path {
        return url;
    }
    let Some(mut canonical_url) = file_url(&canonical) else {
        return url;
    };
    canonical_url.set_query(url.query());
    canonical_url.set_fragment(url.fragment());
    canonical_url
}

fn module_not_found(
    fs: &ModuleFs,
    specifier: &str,
    url: Option<&Url>,
    referrer: Option<&Url>,
) -> JsError {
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
            thinpack_resolve::resolve_with_conditions(specifier, path, fs, fs.conditions(false))
        else {
            continue;
        };
        if !visited.insert(resolved.path.clone()) {
            continue;
        }
        let Ok(Format::CommonJs) = refine_format(&resolved.path, resolved.format, fs) else {
            continue;
        };
        let Ok(contents) = fs.read_cow(&resolved.path) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&contents) else {
            continue;
        };
        let analysis = thinpack_cjs_lexer::analyze(text);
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
            .or_else(|| detect_format(&path_from_url(specifier)?, fs).ok())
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

struct LoadedSource {
    format: &'static str,
    source: String,
    is_native: bool,
    cjs_fingerprint: Option<FsFingerprint>,
    stripped_host_ts: bool,
}

pub(crate) fn default_source(
    fs: &ModuleFs,
    builtins: &BuiltinSources,
    specifier: &Url,
    referrer: Option<&Url>,
    resolved_format: Option<Format>,
    resolved_path: Option<&Path>,
    host: Option<&dyn ModuleHost>,
) -> Result<(&'static str, String), JsError> {
    read_default_source(
        fs,
        builtins,
        specifier,
        referrer,
        resolved_format,
        resolved_path,
        host,
    )
    .map(|loaded| (loaded.format, loaded.source))
}

fn read_default_source(
    fs: &ModuleFs,
    builtins: &BuiltinSources,
    specifier: &Url,
    referrer: Option<&Url>,
    resolved_format: Option<Format>,
    resolved_path: Option<&Path>,
    host: Option<&dyn ModuleHost>,
) -> Result<LoadedSource, JsError> {
    match specifier.scheme() {
        "node" => builtins
            .get(specifier.as_str())
            .map(|source| {
                crate::record_builtin_trace(specifier.as_str());
                LoadedSource {
                    format: "builtin",
                    source: source.to_owned(),
                    is_native: false,
                    cjs_fingerprint: None,
                    stripped_host_ts: false,
                }
            })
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
                    .ok_or_else(|| JsError::generic(format!("{specifier}: not a file URL")))?;
                &owned_path
            };
            let unstripped_ts = crate::unstripped_typescript(fs, path);
            if let Some(message) = &unstripped_ts {
                let can_strip = crate::is_strippable_typescript(path)
                    && host.is_some_and(|host| {
                        host.call_global("__thinpack_has_ts_strip__", &[])
                            .ok()
                            .as_deref()
                            == Some("1")
                    });
                if !can_strip {
                    return Err(LoaderError {
                        code: "ERR_UNKNOWN_FILE_EXTENSION",
                        message: message.clone(),
                        url: Some(specifier.to_string()),
                    }
                    .into());
                }
            }
            let format = resolved_format
                .map_or_else(|| detect_format(path, fs), Ok)
                .map_err(|error| JsError::generic(error.message(|path| fs.js_path(path))))?;
            if format == Format::Native {
                if fs.is_file(path) {
                    thinpack_core::trace::record_module(path);
                }
                return Ok(LoadedSource {
                    format: "commonjs",
                    source: String::new(),
                    is_native: true,
                    cjs_fingerprint: None,
                    stripped_host_ts: false,
                });
            }
            let stripped_host_ts = unstripped_ts.is_some();
            let fingerprint =
                (!stripped_host_ts && format == Format::CommonJs && !fs.is_packed(path))
                    .then(|| fs_fingerprint(path))
                    .flatten();
            let bytes = fs.read_cow(path).map_err(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    module_not_found(fs, specifier.as_str(), Some(specifier), referrer)
                } else {
                    JsError::generic(format!("{}: {error}", fs.js_path(path)))
                }
            })?;
            thinpack_core::trace::record_module(path);
            let cjs_fingerprint = fingerprint.filter(|fp| fp.len == bytes.len() as u64);
            let mut source = decode_source_bytes(fs, path, bytes, stripped_host_ts)?;
            if stripped_host_ts {
                let host = host.expect("unstripped host TypeScript requires a module host");
                let js_path = fs.js_path(path);
                source = host.call_global("__thinpack_strip_typescript__", &[&source, &js_path])?;
            }
            Ok(LoadedSource {
                format: format_name(format),
                source,
                is_native: false,
                cjs_fingerprint,
                stripped_host_ts,
            })
        }
        scheme => Err(JsError::generic(format!(
            "{specifier}: unsupported module scheme `{scheme}`"
        ))),
    }
}

fn decode_source_bytes(
    fs: &ModuleFs,
    path: &Path,
    bytes: std::borrow::Cow<'_, [u8]>,
    strip_hashbang: bool,
) -> Result<String, JsError> {
    let invalid_utf8 =
        || JsError::generic(format!("{}: module is not valid UTF-8", fs.js_path(path)));
    match bytes {
        std::borrow::Cow::Borrowed(slice) => {
            let mut owned = std::str::from_utf8(slice)
                .map_err(|_| invalid_utf8())?
                .to_owned();
            if strip_hashbang {
                crate::strip_hashbang_in_place(&mut owned);
            }
            Ok(owned)
        }
        std::borrow::Cow::Owned(mut owned) => {
            if strip_hashbang && owned.starts_with(b"#!") {
                owned[0] = b'/';
                owned[1] = b'/';
            }
            String::from_utf8(owned).map_err(|_| invalid_utf8())
        }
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
fn is_reserved(name: &str) -> bool {
    matches!(
        name,
        "arguments"
            | "await"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "eval"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "implements"
            | "import"
            | "in"
            | "instanceof"
            | "interface"
            | "let"
            | "new"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "static"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
    )
}

/// Resolves the module format of `path`, falling back to ESM syntax detection
/// for typeless host `.js`, `.ts`, and extensionless files (matching Node.js).
pub(crate) fn detect_format(path: &Path, fs: &ModuleFs) -> Result<Format, thinpack_resolve::Error> {
    let canonical = fs.realpath(path).ok();
    let effective = canonical.as_deref().unwrap_or(path);
    let format = thinpack_resolve::format_of(effective, fs)?;
    refine_format(effective, format, fs)
}

/// Refines a `Format::CommonJs` result on an already-canonicalized path by
/// checking for ESM syntax when the file has no governing `package.json` `type`.
pub(crate) fn refine_format(
    path: &Path,
    format: Format,
    fs: &ModuleFs,
) -> Result<Format, thinpack_resolve::Error> {
    if format != Format::CommonJs {
        return Ok(format);
    }
    if fs.is_packed(path) || fs.format_override(path).is_some() {
        return Ok(Format::CommonJs);
    }
    let extension = match path.extension() {
        None => None,
        Some(ext) => match ext.to_str() {
            Some(ext @ ("js" | "ts")) => Some(ext),
            _ => return Ok(Format::CommonJs),
        },
    };
    // Explicit `"type": "commonjs"` in the nearest `package.json` disables
    // ESM syntax detection (matching Node.js).
    if thinpack_resolve::package_type_of(path, fs)?.is_some() {
        return Ok(Format::CommonJs);
    }
    let Ok(bytes) = fs.read_cow(path) else {
        return Ok(Format::CommonJs);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(Format::CommonJs);
    };
    let source = if extension == Some("ts") {
        let Some(stripped) = crate::strip_typescript_for_detection(text, path) else {
            return Ok(Format::CommonJs);
        };
        Cow::Owned(stripped)
    } else {
        Cow::Borrowed(text)
    };
    if thinpack_engine::is_esm_syntax(&source) {
        Ok(Format::Esm)
    } else {
        Ok(Format::CommonJs)
    }
}

#[must_use]
pub fn is_esm(path: &Path, fs: &ModuleFs) -> bool {
    matches!(detect_format(path, fs), Ok(Format::Esm))
}

#[cfg(test)]
mod tests {
    use super::{
        CjsSourceCache, HostSourceGuard, MAX_CJS_SOURCE_BYTES, MAX_CJS_SOURCE_ENTRIES,
        fs_fingerprint,
    };

    #[test]
    fn cjs_source_cache_bounds_entries_and_bytes() {
        let mut cache = CjsSourceCache::default();
        for index in 0..(MAX_CJS_SOURCE_ENTRIES + 10) {
            cache.insert(
                format!("file:///__thinpack__/m{index}.cjs"),
                format!("v{index}"),
                None,
            );
        }
        assert_eq!(cache.entries.len(), MAX_CJS_SOURCE_ENTRIES);
        assert!(cache.take("file:///__thinpack__/m0.cjs").is_none());
        assert_eq!(
            cache
                .take(&format!(
                    "file:///__thinpack__/m{}.cjs",
                    MAX_CJS_SOURCE_ENTRIES + 9
                ))
                .as_deref(),
            Some(format!("v{}", MAX_CJS_SOURCE_ENTRIES + 9).as_str())
        );

        // Oversized entries are skipped without poisoning existing state.
        let oversized = "x".repeat(MAX_CJS_SOURCE_BYTES + 1);
        cache.insert("file:///__thinpack__/huge.cjs".to_owned(), oversized, None);
        assert!(cache.take("file:///__thinpack__/huge.cjs").is_none());
    }

    #[test]
    fn cjs_source_cache_validates_host_fingerprint_and_serves_packed_directly() {
        let dir = crate::tests::harness::FixtureDir::new("cjs-fp");
        let path = dir.write("mod.cjs", "exports.v = 1;\n");
        let fp = fs_fingerprint(&path).expect("fingerprint v1");

        let mut cache = CjsSourceCache::default();
        cache.insert(
            "file:///__thinpack__/packed.cjs".to_owned(),
            "exports.packed = true;\n".to_owned(),
            None,
        );
        assert_eq!(
            cache.take("file:///__thinpack__/packed.cjs").as_deref(),
            Some("exports.packed = true;\n")
        );

        // Unchanged host file hits cache once.
        cache.insert(
            "file:///host/mod.cjs".to_owned(),
            "exports.v = 1;\n".to_owned(),
            Some(HostSourceGuard {
                path: path.clone(),
                fingerprint: fp,
            }),
        );
        assert_eq!(
            cache.take("file:///host/mod.cjs").as_deref(),
            Some("exports.v = 1;\n")
        );

        // Modified host file invalidates cached source.
        cache.insert(
            "file:///host/mod.cjs".to_owned(),
            "exports.v = 1;\n".to_owned(),
            Some(HostSourceGuard {
                path: path.clone(),
                fingerprint: fp,
            }),
        );
        std::fs::write(&path, "exports.v = 200;\n").expect("write v2");
        assert!(cache.take("file:///host/mod.cjs").is_none());
    }

    #[test]
    fn esm_whatwg_url_percent_decoding_and_query_cache_keys_match_node() {
        use thinpack_core::{BuiltinSources, Runtime};
        use thinpack_engine::OpValue;

        use crate::{Main, ModuleFs, esm_loader, init};

        let dir = crate::tests::harness::FixtureDir::new("esm-whatwg-url");
        dir.write(
            "has space.mjs",
            "export const id = Math.random();\nexport const url = import.meta.url;\n",
        );
        dir.write(
            "a#b.mjs",
            "export const v = 'hash-ok';\nexport const url = import.meta.url;\n",
        );
        dir.write(
            "rand.mjs",
            "let count = (globalThis.__randInits = (globalThis.__randInits || 0) + 1);\n\
             export const seq = count;\n\
             export const url = import.meta.url;\n",
        );
        dir.write(
            "main.mjs",
            r"
import { id as space1, url as spaceUrl1 } from './has%20space.mjs';
import { id as space2, url as spaceUrl2 } from './has space.mjs';
import { v as hashVal, url as hashUrl } from './a%23b.mjs';
import { seq as q1, url as qUrl1 } from './rand.mjs?a=1';
import { seq as q2, url as qUrl2 } from './rand.mjs?a=2';
import { seq as q1Again } from './rand.mjs?a=1';
import { seq as h1, url as hUrl1 } from './rand.mjs#h1';
import { seq as h2, url as hUrl2 } from './rand.mjs#h2';
const dyn1 = await import('./rand.mjs?a=1');
const dyn3 = await import('./rand.mjs?a=3');
let encodedSlashCode = 'none';
try {
  await import('./rand.mjs%2f..%2frand.mjs');
} catch (error) {
  encodedSlashCode = error.code || error.name;
}
globalThis.__whatwg = {
  sameSpaceInstance: space1 === space2,
  spaceUrlEncoded: spaceUrl1.endsWith('/has%20space.mjs') && spaceUrl1 === spaceUrl2,
  hashVal,
  hashUrlEncoded: hashUrl.endsWith('/a%23b.mjs'),
  distinctQueryInstances: q1 !== q2 && q1 === q1Again && dyn1.seq === q1 && dyn3.seq !== q1 && dyn3.seq !== q2,
  queryUrls: qUrl1.endsWith('/rand.mjs?a=1') && qUrl2.endsWith('/rand.mjs?a=2') && dyn3.url.endsWith('/rand.mjs?a=3'),
  distinctHashInstances: h1 !== h2 && hUrl1.endsWith('/rand.mjs#h1') && hUrl2.endsWith('/rand.mjs#h2'),
  encodedSlashCode,
};
",
        );

        let module_fs = ModuleFs::Host;
        let mut extensions = vec![init(Main::Eval(String::new()), module_fs.clone())];
        let builtins = BuiltinSources::collect(&mut extensions);
        let loader = esm_loader(module_fs, builtins.clone());
        let mut runtime = Runtime::new(extensions, builtins, loader).expect("start QuickJS");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime");
        rt.block_on(runtime.run_esm_file(&dir.0.join("main.mjs")))
            .expect("run ESM entry");

        let eval_str = |runtime: &mut Runtime, expr: &str| match runtime
            .core_mut()
            .evaluate_named("<check>", expr)
            .expect("eval check")
        {
            OpValue::Text(text) => text,
            other => panic!("expected text for `{expr}`, got {other:?}"),
        };
        assert_eq!(
            eval_str(&mut runtime, "String(__whatwg.sameSpaceInstance)"),
            "true"
        );
        assert_eq!(
            eval_str(&mut runtime, "String(__whatwg.spaceUrlEncoded)"),
            "true"
        );
        assert_eq!(eval_str(&mut runtime, "__whatwg.hashVal"), "hash-ok");
        assert_eq!(
            eval_str(&mut runtime, "String(__whatwg.hashUrlEncoded)"),
            "true"
        );
        assert_eq!(
            eval_str(&mut runtime, "String(__whatwg.distinctQueryInstances)"),
            "true"
        );
        assert_eq!(eval_str(&mut runtime, "String(__whatwg.queryUrls)"), "true");
        assert_eq!(
            eval_str(&mut runtime, "String(__whatwg.distinctHashInstances)"),
            "true"
        );
        assert_eq!(
            eval_str(&mut runtime, "__whatwg.encodedSlashCode"),
            "ERR_INVALID_MODULE_SPECIFIER"
        );
    }

    #[test]
    fn cjs_require_keeps_percent_encoding_literal() {
        use thinpack_core::{BuiltinSources, Runtime};
        use thinpack_engine::OpValue;

        use crate::{Main, ModuleFs, esm_loader, init};

        let dir = crate::tests::harness::FixtureDir::new("cjs-literal-percent");
        dir.write("a%20b.cjs", "module.exports = 'cjs-literal';\n");
        dir.write(
            "cjs_main.cjs",
            "globalThis.__cjsLiteral = require('./a%20b.cjs');\n",
        );

        let module_fs = ModuleFs::Host;
        let mut extensions = vec![init(
            Main::File(dir.0.join("cjs_main.cjs")),
            module_fs.clone(),
        )];
        let builtins = BuiltinSources::collect(&mut extensions);
        let loader = esm_loader(module_fs, builtins.clone());
        let mut cjs_runtime =
            Runtime::new(extensions, builtins, loader).expect("start CJS QuickJS");
        crate::run(&mut cjs_runtime).expect("run CJS entry");
        let value = cjs_runtime
            .core_mut()
            .evaluate_named("<check>", "__cjsLiteral")
            .expect("eval check");
        assert_eq!(value, OpValue::Text("cjs-literal".to_owned()));
    }

    fn mock_ts_stripper(source: &str, _path: &std::path::Path) -> Result<String, String> {
        if source.contains("enum ") {
            return Err("unsupported enum".to_owned());
        }
        Ok(source.replace(": number", "").replace(": string", ""))
    }

    #[test]
    fn detect_format_and_is_esm_handle_typeless_js_ts_and_explicit_cjs() {
        use thinpack_resolve::Format;

        use super::{detect_format, is_esm};
        use crate::{ModuleFs, install_ts_stripper};

        install_ts_stripper(mock_ts_stripper);
        let dir = crate::tests::harness::FixtureDir::new("detect-format");

        let js_esm = dir.write("esm.js", "export const value = 1;\n");
        let shebang_js = dir.write("shebang.js", "#!/usr/bin/env node\nimport './esm.js';\n");
        let tla_js = dir.write("tla.js", "const x = await Promise.resolve(1);\n");
        let js_cjs = dir.write("cjs.js", "module.exports = { value: 1 };\n");
        let extless_esm = dir.write("cli-bin", "#!/usr/bin/env node\nexport const ok = true;\n");
        let cjs_file = dir.write("always.cjs", "export const nope = 1;\n");
        let ts_cjs_ext = dir.write("always.cts", "export const nope: number = 1;\n");

        let _typeless_pkg = dir.write("typeless-pkg/package.json", r#"{"name":"demo"}"#);
        let typeless_pkg_esm = dir.write("typeless-pkg/mod.js", "export default 42;\n");

        let _explicit_cjs_pkg = dir.write("explicit-cjs/package.json", r#"{"type":"commonjs"}"#);
        let explicit_js = dir.write("explicit-cjs/mod.js", "export const value = 1;\n");
        let explicit_typescript =
            dir.write("explicit-cjs/mod.ts", "export const value: number = 1;\n");

        let typescript_esm = dir.write("esm.ts", "export const value: number = 1;\n");
        let typescript_cjs = dir.write(
            "cjs.ts",
            "const value: number = 1;\nmodule.exports = value;\n",
        );
        let unsupported_ts = dir.write("bad.ts", "export enum Color { Red }\n");

        let fs = ModuleFs::Host;
        assert_eq!(detect_format(&js_esm, &fs), Ok(Format::Esm));
        assert!(is_esm(&js_esm, &fs));
        assert!(is_esm(&shebang_js, &fs));
        assert!(is_esm(&tla_js, &fs));
        assert!(is_esm(&extless_esm, &fs));
        assert!(is_esm(&typeless_pkg_esm, &fs));

        assert_eq!(detect_format(&js_cjs, &fs), Ok(Format::CommonJs));
        assert!(!is_esm(&js_cjs, &fs));
        assert_eq!(detect_format(&cjs_file, &fs), Ok(Format::CommonJs));
        assert_eq!(detect_format(&ts_cjs_ext, &fs), Ok(Format::CommonJs));
        assert_eq!(detect_format(&explicit_js, &fs), Ok(Format::CommonJs));
        assert_eq!(
            detect_format(&explicit_typescript, &fs),
            Ok(Format::CommonJs)
        );

        assert_eq!(detect_format(&typescript_esm, &fs), Ok(Format::Esm));
        assert!(is_esm(&typescript_esm, &fs));
        assert_eq!(detect_format(&typescript_cjs, &fs), Ok(Format::CommonJs));
        assert!(!is_esm(&typescript_cjs, &fs));
        assert_eq!(detect_format(&unsupported_ts, &fs), Ok(Format::CommonJs));
    }

    #[test]
    fn import_and_require_load_typeless_esm_js_and_ts_and_reject_explicit_cjs() {
        use std::borrow::Cow;

        use thinpack_engine::Extension;
        use thinpack_ops::{OpDecl, op2};

        use crate::install_ts_stripper;
        use crate::tests::harness::{
            FixtureDir, eval_runtime, path_literal, run_event_loop, url_literal,
        };

        #[op2]
        #[string]
        fn op_module_strip_typescript_types(
            #[string] code: &str,
            #[string] _filename: &str,
        ) -> String {
            code.replace(": number", "").replace(": string", "")
        }

        const OPS: &[OpDecl] = &[op_module_strip_typescript_types()];

        install_ts_stripper(mock_ts_stripper);
        let dir = FixtureDir::new("typeless-esm-e2e");
        let js_module = dir.write(
            "helper.js",
            "globalThis.__typelessJsLoads = (globalThis.__typelessJsLoads || 0) + 1;\n\
             export const answer = 42;\n",
        );
        let typescript_module = dir.write(
            "helper.ts",
            "globalThis.__typelessTsLoads = (globalThis.__typelessTsLoads || 0) + 1;\n\
             export const label: string = 'typed-esm';\n",
        );
        let _cjs_pkg = dir.write("explicit-cjs/package.json", r#"{"type":"commonjs"}"#);
        let explicit_cjs_js = dir.write("explicit-cjs/bad.js", "export const x = 1;\n");

        let mut runtime = eval_runtime(vec![Extension {
            name: "mock_ts_strip_detect",
            ops: Cow::Borrowed(OPS),
            ..Default::default()
        }]);
        runtime
            .execute_script(
                "<typeless-esm-check>",
                &format!(
                    r"
const reqJs = require({js_path});
if (reqJs.answer !== 42) throw new Error('require(typeless esm .js) failed');
const reqTs = require({ts_path});
if (reqTs.label !== 'typed-esm') throw new Error('require(typeless esm .ts) failed');

let explicitCjsErr;
try {{ require({bad_path}); }} catch (error) {{ explicitCjsErr = error; }}
if (!(explicitCjsErr instanceof SyntaxError)) {{
  throw new Error('expected SyntaxError for explicit type=commonjs, got ' + explicitCjsErr);
}}

globalThis.__done = false;
Promise.all([
  import({js_url}),
  import({ts_url}),
  import({bad_url}).then(() => 'unexpected', (error) => error),
]).then(([impJs, impTs, impBad]) => {{
  if (impJs !== reqJs || globalThis.__typelessJsLoads !== 1) {{
    throw new Error('import/require typeless .js did not share cache');
  }}
  if (impTs !== reqTs || globalThis.__typelessTsLoads !== 1) {{
    throw new Error('import/require typeless .ts did not share cache');
  }}
  if (!(impBad instanceof SyntaxError)) {{
    throw new Error('expected SyntaxError importing explicit type=commonjs, got ' + impBad);
  }}
  globalThis.__done = true;
}});
",
                    js_path = path_literal(&js_module),
                    ts_path = path_literal(&typescript_module),
                    bad_path = path_literal(&explicit_cjs_js),
                    js_url = url_literal(&js_module),
                    ts_url = url_literal(&typescript_module),
                    bad_url = url_literal(&explicit_cjs_js),
                ),
            )
            .expect("start typeless esm checks");
        run_event_loop(&mut runtime, "run typeless esm event loop");
        runtime
            .execute_script(
                "<verify-typeless-esm>",
                "if (!globalThis.__done) throw new Error('typeless esm checks did not settle');",
            )
            .expect("typeless esm checks passed");
        let _ = dir;
    }
}
