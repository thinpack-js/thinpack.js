// `op2` hands the state handle to the op by value; every op body only borrows it.
#![expect(
    clippy::needless_pass_by_value,
    reason = "op2 requires `Rc<RefCell<OpState>>` as the state argument"
)]

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use thinpack_core::{BuiltinSources, Invocation, IsMainIsolate, file_url, path_from_url};
#[cfg(feature = "esm-hooks")]
use thinpack_engine::OpValue;
use thinpack_engine::{JsError, JsModuleHost, value_into_raw};
use thinpack_ops::{
    FromQjs, JsErrorBox, JsStrGuard, OpDecl, OpState, SharedOpState, op2, qjs_arg, rquickjs,
};
use thinpack_resolve::{FileSystem, Format, Resolved};
use url::Url;

#[cfg(feature = "esm-hooks")]
use crate::error::HookError;
use crate::error::{LoaderError, js_error_to_box};
use crate::{EsmLoader, Main, ModuleFs, missing_builtin_message, posix_separators};

pub(crate) const OPS: &[OpDecl] = &[
    op_thinpack_invocation(),
    op_thinpack_argv0(),
    op_thinpack_exec_argv(),
    op_thinpack_self_exec_depth(),
    op_thinpack_is_main_isolate(),
    op_loader_is_packed(),
    op_loader_virtual_root(),
    op_loader_resolve_builtin(),
    op_loader_read_text_file(),
    op_loader_record_source_map_content(),
    op_require_target(),
    op_require_bytecode(),
    op_require_source(),
    op_require_source_bytes(),
    op_rewrite_source(),
    op_transform_large_scope_source(),
    op_entry(),
    op_builtin_modules(),
    op_require_resolve(),
    op_require_resolve_paths(),
    op_module_lookup_paths(),
    op_module_global_paths(),
    op_module_find_path(),
    op_esm_resolve_default(),
    op_esm_load_default(),
    op_esm_format(),
    #[cfg(feature = "esm-hooks")]
    op_esm_async_active(),
    #[cfg(feature = "esm-hooks")]
    op_esm_set_sync_hooks_active(),
    #[cfg(feature = "esm-hooks")]
    op_esm_async_resolve(),
    #[cfg(feature = "esm-hooks")]
    op_esm_async_load(),
    #[cfg(feature = "esm-hooks")]
    op_esm_register(),
    #[cfg(feature = "esm-hooks")]
    op_esm_take_hook_data(),
];

#[op2]
#[string]
fn op_thinpack_invocation(state: &OpState) -> Option<String> {
    state
        .try_borrow::<Invocation>()
        .map(|inv| inv.script.clone())
}

#[op2]
#[string]
fn op_thinpack_argv0(state: &OpState) -> Option<String> {
    state
        .try_borrow::<Invocation>()
        .and_then(|inv| inv.argv0.clone())
}

#[op2]
#[string]
fn op_thinpack_exec_argv(state: &OpState) -> Option<String> {
    state
        .try_borrow::<Invocation>()
        .map(|inv| inv.exec_argv.join("\0"))
}

#[op2]
fn op_thinpack_self_exec_depth(state: &OpState) -> u32 {
    state
        .try_borrow::<Invocation>()
        .map_or(0, |inv| inv.self_exec_depth)
}

#[op2]
fn op_thinpack_is_main_isolate(state: &OpState) -> bool {
    state
        .try_borrow::<IsMainIsolate>()
        .is_some_and(|main| main.0)
}

#[op2]
fn op_loader_is_packed(state: &OpState) -> bool {
    matches!(state.borrow::<ModuleFs>(), ModuleFs::Packed(_))
}

#[op2]
#[string]
fn op_loader_virtual_root() -> String {
    thinpack_vfs::ROOT.to_owned()
}

fn resolve_builtin(builtins: &BuiltinSources, specifier: &str) -> String {
    // `process.getBuiltinModule` must never expose internal `node:thinpack/...` modules.
    if specifier.starts_with("node:thinpack/") || specifier.starts_with("thinpack/") {
        return String::new();
    }
    match classify_builtin(builtins, specifier) {
        Builtin::Present(name) => name.into_owned(),
        Builtin::Missing(_) | Builtin::UnknownNode | Builtin::Absent => String::new(),
    }
}

#[op2]
#[string]
fn op_loader_resolve_builtin(state: &OpState, #[string] specifier: &str) -> String {
    let resolved = resolve_builtin(state.borrow::<BuiltinSources>(), specifier);
    if !resolved.is_empty() {
        crate::record_builtin_trace(&resolved);
    }
    resolved
}

thread_local! {
    static SOURCE_MAP_CONTENTS: RefCell<rustc_hash::FxHashMap<String, String>> =
        RefCell::new(rustc_hash::FxHashMap::default());
}

/// Returns cached `sourcesContent` recorded for `filename` by the source-map
/// loader on the current thread, if any.
#[must_use]
pub fn lookup_source_map_content(filename: &str) -> Option<String> {
    SOURCE_MAP_CONTENTS.with(|cache| cache.borrow().get(filename).cloned())
}

const fn op_loader_read_text_file() -> OpDecl {
    OpDecl::direct_sync_with_shared_state_ref(
        "op_loader_read_text_file",
        op_loader_read_text_file_impl,
    )
}

fn op_loader_read_text_file_impl(
    ctx: &rquickjs::Ctx<'_>,
    state: &SharedOpState,
    args: &[rquickjs::qjs::JSValue],
) -> Result<rquickjs::qjs::JSValue, JsError> {
    let raw = JsStrGuard::from_qjs(ctx, qjs_arg(args, 0))?;
    let spec = raw.as_str();
    if spec.is_empty()
        || spec.starts_with("node:")
        || spec.starts_with("thinpack:")
        || (spec.starts_with('<') && spec.ends_with('>'))
    {
        return Ok(rquickjs::qjs::JS_UNDEFINED);
    }
    let state = state.borrow();
    let fs = state.borrow::<ModuleFs>();
    let path_buf: PathBuf = if spec.starts_with("file:") {
        let Some(path) = Url::parse(spec).ok().and_then(|url| path_from_url(&url)) else {
            return Ok(rquickjs::qjs::JS_UNDEFINED);
        };
        path
    } else {
        PathBuf::from(normalize_packed_specifier(fs, spec).as_ref())
    };
    let Ok(bytes) = fs.read_cow(&path_buf) else {
        return Ok(rquickjs::qjs::JS_UNDEFINED);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(rquickjs::qjs::JS_UNDEFINED);
    };
    str_into_qjs(ctx, text)
}

#[op2]
fn op_loader_record_source_map_content(#[string] filename: &str, #[string] content: &str) {
    const MAX_ENTRIES: usize = 256;
    if filename.is_empty() {
        return;
    }
    SOURCE_MAP_CONTENTS.with(|cache| {
        let mut map = cache.borrow_mut();
        if map.len() >= MAX_ENTRIES && !map.contains_key(filename) {
            map.clear();
        }
        map.insert(filename.to_owned(), content.to_owned());
    });
}

#[op2]
#[string]
fn op_require_resolve(
    state: Rc<RefCell<OpState>>,
    #[string] specifier: &str,
    #[string] parent: &str,
) -> Result<String, JsErrorBox> {
    require_resolve(state, specifier, parent, None)
}

#[op2]
#[string]
fn op_require_resolve_paths(
    state: Rc<RefCell<OpState>>,
    #[string] specifier: &str,
    #[string] parent: &str,
    #[serde] paths: Vec<String>,
) -> Result<String, JsErrorBox> {
    let paths: Vec<PathBuf> = paths.iter().map(|path| search_path(path)).collect();
    require_resolve(state, specifier, parent, Some(&paths))
}

fn require_resolve(
    state: Rc<RefCell<OpState>>,
    specifier: &str,
    parent: &str,
    search: Option<&[PathBuf]>,
) -> Result<String, JsErrorBox> {
    let op_state = state.borrow();
    let builtins = op_state.borrow::<BuiltinSources>();
    match classify_builtin(builtins, specifier) {
        Builtin::Present(name) => {
            crate::record_builtin_trace(&name);
            return Ok(specifier.to_owned());
        }
        Builtin::Missing(_) | Builtin::UnknownNode => {
            return Err(JsErrorBox::from_err(LoaderError::new(
                "ERR_UNKNOWN_BUILTIN_MODULE",
                missing_builtin_message(specifier),
            )));
        }
        Builtin::Absent => {}
    }
    let fs = op_state.borrow::<ModuleFs>();
    let result = match resolve_required_file(fs, specifier, parent, search) {
        Err(error)
            if matches!(error, thinpack_resolve::Error::NotFound)
                && search.is_some_and(|paths| {
                    paths.iter().any(|path| has_babel_json_config(fs, path))
                })
                && Path::new(parent).starts_with(thinpack_vfs::ROOT) =>
        {
            // A host .babelrc makes a payload Babel module resolve its preset
            // relative to the host config directory. When that standalone lookup
            // misses, fall back to the requiring module's packed node_modules.
            resolve_required_file(fs, specifier, parent, None).map_err(|_| error)
        }
        result => result,
    };
    match result {
        Ok(resolved) => {
            thinpack_core::trace::record_module(&resolved.path);
            Ok(fs.js_path(&resolved.path))
        }
        Err(error) => {
            let message = if matches!(error, thinpack_resolve::Error::NotFound) {
                format!("Cannot find module '{specifier}'\nRequire stack:\n- {parent}")
            } else {
                error.message(|path| fs.js_path(path))
            };
            Err(JsErrorBox::from_err(LoaderError {
                code: resolve_code(&error),
                message,
                url: None,
            }))
        }
    }
}

fn has_babel_json_config(fs: &ModuleFs, directory: &Path) -> bool {
    [".babelrc", ".babelrc.json", "babel.config.json"]
        .into_iter()
        .any(|name| fs.is_file(&directory.join(name)))
}

fn resolve_required_file(
    fs: &ModuleFs,
    specifier: &str,
    parent: &str,
    search: Option<&[PathBuf]>,
) -> Result<Resolved, thinpack_resolve::Error> {
    let normalized = normalize_packed_specifier(fs, specifier);
    let specifier = normalized.as_ref();
    let parent_path = Path::new(parent);
    let resolved_parent;
    let parent_path = if parent_path.is_absolute() || parent.starts_with('/') || parent.is_empty() {
        parent_path
    } else {
        resolved_parent = std::env::current_dir().map_or_else(
            |_| parent_path.to_path_buf(),
            |directory| directory.join(parent_path),
        );
        &resolved_parent
    };
    let conditions = fs.conditions(false);
    search.map_or_else(
        || thinpack_resolve::resolve_with_conditions(specifier, parent_path, fs, conditions),
        |paths| thinpack_resolve::resolve_from_paths(specifier, parent_path, paths, fs, conditions),
    )
}

/// Windows `path.resolve("/__thinpack__/...")` prepends the current drive. In a
/// packed runtime `/__thinpack__` is the virtual payload root on every platform,
/// so map those drive-rooted paths back to the drive-less `/__thinpack__/...`
/// namespace.
#[cfg(any(windows, test))]
fn windows_drive_rooted_payload_path(specifier: &str) -> Option<String> {
    let bytes = specifier.as_bytes();
    if bytes.first().is_none_or(|b| !b.is_ascii_alphabetic()) || bytes.get(1) != Some(&b':') {
        return None;
    }
    thinpack_vfs::normalize_windows_payload_path(specifier, true)
}

#[cfg(windows)]
fn normalize_packed_specifier<'a>(fs: &ModuleFs, specifier: &'a str) -> Cow<'a, str> {
    if matches!(fs, ModuleFs::Packed(_))
        && let Some(path) = windows_drive_rooted_payload_path(specifier)
    {
        return Cow::Owned(path);
    }
    Cow::Borrowed(specifier)
}

#[cfg(not(windows))]
const fn normalize_packed_specifier<'a>(_fs: &ModuleFs, specifier: &'a str) -> Cow<'a, str> {
    Cow::Borrowed(specifier)
}

enum Builtin<'a> {
    /// A builtin compiled into this template, with its canonical `node:` specifier.
    Present(Cow<'a, str>),
    /// A catalog builtin the template omitted.
    Missing(Cow<'a, str>),
    /// A `node:` specifier that names no catalog builtin.
    UnknownNode,
    /// Not a builtin specifier.
    Absent,
}

fn classify_builtin<'a>(builtins: &BuiltinSources, specifier: &'a str) -> Builtin<'a> {
    if specifier.starts_with("node:") {
        let name = Cow::Borrowed(specifier);
        return if builtins.contains(specifier) {
            Builtin::Present(name)
        } else if thinpack_caps::module_of_builtin(specifier).is_some() {
            Builtin::Missing(name)
        } else {
            Builtin::UnknownNode
        };
    }
    // Path, scoped, subpath-import, internal `thinpack/`, and `node:`-only builtins
    // are never bare builtins; also short-circuit non-catalog bare specifiers before
    // allocating `"node:{specifier}"`.
    if specifier.is_empty()
        || specifier.starts_with(['.', '/', '@', '#'])
        || specifier.starts_with("thinpack/")
        || thinpack_caps::module_of_specifier(specifier).is_none()
    {
        return Builtin::Absent;
    }
    let name = format!("node:{specifier}");
    if builtins.contains(&name) {
        Builtin::Present(Cow::Owned(name))
    } else {
        Builtin::Missing(Cow::Owned(name))
    }
}

pub(crate) fn node_builtin_name<'a>(
    builtins: &BuiltinSources,
    specifier: &'a str,
) -> Option<Cow<'a, str>> {
    match classify_builtin(builtins, specifier) {
        Builtin::Present(name) | Builtin::Missing(name) => Some(name),
        Builtin::UnknownNode | Builtin::Absent => None,
    }
}

pub(crate) fn is_node_builtin(builtins: &BuiltinSources, specifier: &str) -> bool {
    node_builtin_name(builtins, specifier).is_some()
}

#[op2]
#[string]
fn op_module_lookup_paths(
    state: Rc<RefCell<OpState>>,
    #[string] specifier: &str,
    #[string] parent: &str,
    #[string] global_paths: &str,
) -> String {
    let op_state = state.borrow();
    let builtins = op_state.borrow::<BuiltinSources>();
    if is_node_builtin(builtins, specifier) {
        return "n".to_owned();
    }
    let fs = op_state.borrow::<ModuleFs>();
    if thinpack_resolve::is_relative_specifier(specifier) {
        let directory = parent_directory(parent);
        let path = fs.js_path(&directory);
        return format!("p\0{path}");
    }
    let mut reply = String::from("p");
    if !parent.is_empty() {
        let directory = parent_directory(parent);
        let packed = fs.is_packed(&directory);
        for path in thinpack_resolve::node_module_paths(&directory) {
            let path = path.display().to_string();
            // The lookup includes /node_modules above the /__thinpack__ mount.
            let path = if packed { posix_separators(path) } else { path };
            reply.push('\0');
            reply.push_str(&path);
        }
    }
    for path in global_paths.split('\0').filter(|path| !path.is_empty()) {
        reply.push('\0');
        reply.push_str(path);
    }
    if reply.len() == 1 {
        "n".to_owned()
    } else {
        reply
    }
}

fn parent_directory(parent: &str) -> PathBuf {
    let directory = Path::new(parent)
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if parent.starts_with('/') || !directory.is_relative() {
        directory.to_path_buf()
    } else {
        std::env::current_dir().map_or_else(
            |_| directory.to_path_buf(),
            |current| current.join(directory),
        )
    }
}

#[op2]
#[string]
fn op_module_global_paths() -> String {
    module_global_paths().join("\0")
}

#[op2]
#[string]
fn op_module_find_path(
    state: Rc<RefCell<OpState>>,
    #[string] specifier: &str,
    #[string] directory: &str,
) -> Result<String, JsErrorBox> {
    let op_state = state.borrow();
    let fs = op_state.borrow::<ModuleFs>();
    let normalized = normalize_packed_specifier(fs, specifier);
    let directory = search_path(directory);
    match thinpack_resolve::resolve_from_directory(
        normalized.as_ref(),
        &directory,
        fs,
        fs.conditions(false),
    ) {
        Ok(resolved) => {
            thinpack_core::trace::record_module(&resolved.path);
            Ok(fs.js_path(&resolved.path))
        }
        Err(thinpack_resolve::Error::NotFound) => Ok(String::new()),
        Err(error) => Err(JsErrorBox::from_err(LoaderError::new(
            resolve_code(&error),
            error.message(|path| fs.js_path(path)),
        ))),
    }
}

fn module_global_paths() -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(value) = std::env::var_os("NODE_PATH") {
        paths.extend(
            std::env::split_paths(&value)
                .filter(|entry| !entry.as_os_str().is_empty())
                .map(|entry| entry.to_string_lossy().into_owned()),
        );
    }
    let home_name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(home) = std::env::var_os(home_name).filter(|value| !value.is_empty()) {
        let home = absolute(Path::new(&home));
        paths.push(home.join(".node_modules").to_string_lossy().into_owned());
        paths.push(home.join(".node_libraries").to_string_lossy().into_owned());
    }
    if let Ok(executable) = std::env::current_exe() {
        #[cfg(target_os = "macos")]
        let executable = std::fs::canonicalize(&executable).unwrap_or(executable);
        // `$PREFIX/bin/node` on Unix and `$PREFIX\node.exe` on Windows.
        let prefix = if cfg!(windows) {
            executable.parent()
        } else {
            executable.parent().and_then(Path::parent)
        };
        if let Some(prefix) = prefix {
            paths.push(
                prefix
                    .join("lib")
                    .join("node")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
    }
    paths
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        thinpack_resolve::normalize(path)
    } else {
        std::env::current_dir().map_or_else(
            |_| thinpack_resolve::normalize(path),
            |directory| thinpack_resolve::normalize(&directory.join(path)),
        )
    }
}

/// The base directory a `require.resolve` search path names. Payload paths stay
/// rooted at `/__thinpack__` on every platform; relative host paths resolve
/// against the cwd, as they do in Node.
fn search_path(path: &str) -> PathBuf {
    let native = Path::new(path);
    if native.is_absolute() || path.starts_with('/') {
        thinpack_resolve::normalize(native)
    } else {
        absolute(native)
    }
}

#[op2]
#[string]
fn op_esm_resolve_default(
    state: Rc<RefCell<OpState>>,
    #[string] specifier: &str,
    #[string] parent: &str,
) -> Result<String, JsErrorBox> {
    let op_state = state.borrow();
    let fs = op_state.borrow::<ModuleFs>();
    let referrer = if parent.is_empty() {
        let cwd =
            std::env::current_dir().map_err(|error| JsErrorBox::generic(error.to_string()))?;
        Cow::Owned(
            Url::from_file_path(cwd.join("[cwd]"))
                .map(String::from)
                .map_err(|()| JsErrorBox::generic("the cwd cannot be represented as a URL"))?,
        )
    } else {
        Cow::Borrowed(parent)
    };
    let result = op_state.try_borrow::<Rc<EsmLoader>>().map_or_else(
        || {
            let builtins = op_state.borrow::<BuiltinSources>();
            crate::esm::resolve(fs, builtins, specifier, &referrer)
                .map(|(url, _)| String::from(url))
        },
        |loader| {
            loader
                .resolve_default(specifier, &referrer)
                .map(String::from)
        },
    );
    result.map_err(js_error_to_box)
}

fn str_into_qjs(ctx: &rquickjs::Ctx<'_>, text: &str) -> Result<rquickjs::qjs::JSValue, JsError> {
    let value = rquickjs::String::from_str(ctx.clone(), text)
        .map_err(|error| JsError::generic(error.to_string()))?;
    Ok(value_into_raw(ctx, value.into_value()))
}

fn load_result_into_qjs(
    ctx: &rquickjs::Ctx<'_>,
    format: &str,
    source: &str,
) -> Result<rquickjs::qjs::JSValue, JsError> {
    use rquickjs::object::Property;

    let object =
        rquickjs::Object::new(ctx.clone()).map_err(|error| JsError::generic(error.to_string()))?;
    object
        .prop(
            "format",
            Property::from(format)
                .configurable()
                .enumerable()
                .writable(),
        )
        .map_err(|error| JsError::generic(error.to_string()))?;
    object
        .prop(
            "source",
            Property::from(source)
                .configurable()
                .enumerable()
                .writable(),
        )
        .map_err(|error| JsError::generic(error.to_string()))?;
    Ok(value_into_raw(ctx, object.into_value()))
}

const fn op_esm_load_default() -> OpDecl {
    OpDecl::direct_sync_with_shared_state_ref("op_esm_load_default", op_esm_load_default_impl)
}

fn op_esm_load_default_impl(
    ctx: &rquickjs::Ctx<'_>,
    state: &SharedOpState,
    args: &[rquickjs::qjs::JSValue],
) -> Result<rquickjs::qjs::JSValue, JsError> {
    let url = JsStrGuard::from_qjs(ctx, qjs_arg(args, 0))?;
    let specifier =
        Url::parse(url.as_str()).map_err(|error| JsError::generic(error.to_string()))?;
    if specifier.scheme() == "node" {
        let op_state = state.borrow();
        let builtins = op_state.borrow::<BuiltinSources>();
        if let Some(source) = builtins.get(specifier.as_str()) {
            crate::record_builtin_trace(specifier.as_str());
            return load_result_into_qjs(ctx, "builtin", source);
        }
    }
    // Clone the cheap Arc-backed handles and release OpState before calling
    // back into JS to strip host TypeScript.
    let (fs, builtins, format) = {
        let op_state = state.borrow();
        let fs = op_state.borrow::<ModuleFs>().clone();
        let builtins = op_state.borrow::<BuiltinSources>().clone();
        let format = op_state
            .try_borrow::<Rc<EsmLoader>>()
            .and_then(|loader| loader.resolved_format(&specifier));
        (fs, builtins, format)
    };
    let host = JsModuleHost::new(ctx);
    let (format, source) =
        crate::esm::default_source(&fs, &builtins, &specifier, None, format, None, Some(&host))?;
    load_result_into_qjs(ctx, format, &source)
}

#[op2]
#[string]
fn op_esm_format(state: Rc<RefCell<OpState>>, #[string] url: &str) -> String {
    let Ok(specifier) = Url::parse(url) else {
        return String::new();
    };
    let op_state = state.borrow();
    let fs = op_state.borrow::<ModuleFs>();
    let builtins = op_state.borrow::<BuiltinSources>();
    let format = op_state
        .try_borrow::<Rc<EsmLoader>>()
        .and_then(|loader| loader.resolved_format(&specifier));
    crate::esm::default_format(fs, builtins, &specifier, format)
        .unwrap_or_default()
        .to_owned()
}

#[op2]
#[string]
fn op_builtin_modules(state: Rc<RefCell<OpState>>) -> String {
    let state = state.borrow();
    let builtins = state.borrow::<BuiltinSources>();
    builtins.names().join("\0")
}

#[op2]
#[string]
fn op_require_target(
    state: Rc<RefCell<OpState>>,
    #[string] specifier: &str,
    #[string] parent: &str,
) -> String {
    let op_state = state.borrow();
    let builtins = op_state.borrow::<BuiltinSources>();
    match classify_builtin(builtins, specifier) {
        Builtin::Present(name) => {
            crate::record_builtin_trace(&name);
            return format!("b\0{name}\0{name}\0");
        }
        Builtin::Missing(_) | Builtin::UnknownNode => {
            return format!(
                "e\0ERR_UNKNOWN_BUILTIN_MODULE\0{}\0",
                missing_builtin_message(specifier)
            );
        }
        Builtin::Absent => {}
    }
    let fs = op_state.borrow::<ModuleFs>();

    match resolve_required_file(fs, specifier, parent, None) {
        Ok(resolved) => {
            thinpack_core::trace::record_module(&resolved.path);
            require_target(&resolved, fs)
        }
        Err(error) => resolve_error(&error, fs),
    }
}

#[cfg(feature = "esm-hooks")]
#[op2]
fn op_esm_async_active(state: Rc<RefCell<OpState>>) -> bool {
    state
        .borrow()
        .try_borrow::<Rc<EsmLoader>>()
        .is_some_and(|loader| loader.async_active())
}

#[cfg(feature = "esm-hooks")]
#[op2]
fn op_esm_set_sync_hooks_active(state: &OpState) {
    if let Some(loader) = state.try_borrow::<Rc<EsmLoader>>() {
        loader.activate_sync_hooks();
    }
}

#[cfg(feature = "esm-hooks")]
#[op2]
#[string]
fn op_esm_async_resolve(
    state: Rc<RefCell<OpState>>,
    #[string] specifier: &str,
    #[string] parent: &str,
    #[string] attributes: &str,
    #[string] conditions: &str,
) -> String {
    match loader(&state)
        .and_then(|loader| loader.async_resolve(specifier, parent, attributes, conditions))
    {
        Ok(url) => format!("ok\0{url}"),
        Err(error) => error.encode(),
    }
}

#[op2]
#[cfg(feature = "esm-hooks")]
fn op_esm_async_load(
    state: Rc<RefCell<OpState>>,
    #[string] url: &str,
    #[string] format: &str,
    #[string] attributes: &str,
    #[string] conditions: &str,
) -> OpValue {
    match loader(&state).and_then(|loader| loader.async_load(url, format, attributes, conditions)) {
        Ok((format, source)) => OpValue::Array(vec![OpValue::Text(format), OpValue::Text(source)]),
        Err(error) => OpValue::Text(error.encode()),
    }
}

#[op2]
#[string]
#[cfg(feature = "esm-hooks")]
fn op_esm_register(
    state: Rc<RefCell<OpState>>,
    #[string] url: &str,
    #[buffer(copy)] data: Vec<u8>,
) -> String {
    match loader(&state).and_then(|loader| loader.register(url, data)) {
        Ok(()) => "ok".to_owned(),
        Err(error) => error.encode(),
    }
}

#[cfg(feature = "esm-hooks")]
pub(crate) struct PendingHookData(pub(crate) Vec<u8>);

#[cfg(feature = "esm-hooks")]
#[op2]
#[buffer]
fn op_esm_take_hook_data(state: &mut OpState) -> Vec<u8> {
    state
        .take::<PendingHookData>()
        .map_or_else(Vec::new, |data| data.0)
}

#[cfg(feature = "esm-hooks")]
fn loader(state: &Rc<RefCell<OpState>>) -> Result<Rc<EsmLoader>, HookError> {
    state
        .borrow()
        .try_borrow::<Rc<EsmLoader>>()
        .cloned()
        .ok_or_else(|| HookError::new("Error", "the ESM loader hook host is not installed"))
}

#[op2]
#[string]
fn op_entry(state: Rc<RefCell<OpState>>) -> String {
    let op_state = state.borrow();
    let fs = op_state.borrow::<ModuleFs>();
    match op_state.borrow::<Main>() {
        Main::File(path) => {
            thinpack_core::trace::record_module(path);
            file_url(path).map_or_else(
                || invalid_url(&fs.js_path(path)),
                |url| format!("f\0{}\0{url}\0", fs.js_path(path)),
            )
        }
        Main::Eval(source) => {
            // Node names CommonJS `-e` scripts `[eval]` in `__filename` and stack
            // frames; relative requests still resolve from the cwd.
            let filename = std::env::current_dir()
                .map_or_else(|_| "[eval]".into(), |directory| directory.join("[eval]"));
            let url = file_url(&filename).map_or_else(|| "thinpack:eval".to_owned(), String::from);
            format!("v\0[eval]\0{url}\0{source}")
        }
        Main::WorkerEval(source) => {
            // Node names eval workers `[worker eval]` in `__filename`, `__dirname`
            // and stack traces; relative requests still resolve from the cwd.
            format!("v\0[worker eval]\0[worker eval]\0{source}")
        }
    }
}

fn require_target(resolved: &Resolved, fs: &ModuleFs) -> String {
    let path = fs.js_path(&resolved.path);

    let Some(url) = file_url(&resolved.path) else {
        return invalid_url(&path);
    };

    let format = match crate::esm::refine_format(&resolved.path, resolved.format, fs) {
        Ok(format) => format,
        Err(error) => return resolve_error(&error, fs),
    };

    let kind = if crate::unstripped_typescript(fs, &resolved.path).is_some() {
        if crate::is_strippable_typescript(&resolved.path) {
            match format {
                Format::Esm => 'M',
                _ => 'T',
            }
        } else {
            't'
        }
    } else {
        match format {
            Format::CommonJs => 'f',
            Format::Json => 'j',
            Format::Esm => 'm',
            Format::Native => 'n',
        }
    };
    format!("{kind}\0{path}\0{url}\0")
}

/// Loads and evaluates precompiled `CommonJS` factory bytecode embedded in the
/// packed payload, returning `undefined` when unavailable or invalid so the
/// loader falls back cleanly to source.
const fn op_require_bytecode() -> OpDecl {
    OpDecl::direct_sync_with_shared_state_ref("op_require_bytecode", op_require_bytecode_impl)
}

fn op_require_bytecode_impl(
    ctx: &rquickjs::Ctx<'_>,
    state: &SharedOpState,
    args: &[rquickjs::qjs::JSValue],
) -> Result<rquickjs::qjs::JSValue, JsError> {
    let url = JsStrGuard::from_qjs(ctx, qjs_arg(args, 0))?;
    let url = url.as_str();
    if url.starts_with("node:") {
        let builtins = state.borrow().borrow::<BuiltinSources>().clone();
        let Some(bytes) = builtins.get_bytecode(url) else {
            return Ok(rquickjs::qjs::JS_UNDEFINED);
        };
        crate::record_builtin_trace(url);
        let factory = thinpack_engine::eval_bytecode_script(ctx, bytes).map_err(|error| {
            if matches!(error, rquickjs::Error::Exception) {
                thinpack_engine::exception_details(&ctx.catch())
            } else {
                JsError::generic(error.to_string())
            }
        })?;
        return Ok(factory.unwrap_or(rquickjs::qjs::JS_UNDEFINED));
    }
    let Some(path) = Url::parse(url)
        .ok()
        .and_then(|parsed| path_from_url(&parsed))
    else {
        return Ok(rquickjs::qjs::JS_UNDEFINED);
    };
    let vfs = {
        let state = state.borrow();
        let ModuleFs::Packed(vfs) = state.borrow::<ModuleFs>() else {
            return Ok(rquickjs::qjs::JS_UNDEFINED);
        };
        if !path.starts_with(thinpack_vfs::ROOT) {
            return Ok(rquickjs::qjs::JS_UNDEFINED);
        }
        std::sync::Arc::clone(vfs)
    };
    let Some(bytes) = crate::read_vfs_bytecode(&vfs, &path, thinpack_vfs::BytecodeKind::Script)
    else {
        return Ok(rquickjs::qjs::JS_UNDEFINED);
    };
    let factory = thinpack_engine::eval_bytecode_script(ctx, &bytes).map_err(|error| {
        if matches!(error, rquickjs::Error::Exception) {
            thinpack_engine::exception_details(&ctx.catch())
        } else {
            JsError::generic(error.to_string())
        }
    })?;
    let Some(factory) = factory else {
        return Ok(rquickjs::qjs::JS_UNDEFINED);
    };
    // Drop any one-shot ESM->CJS facade source stashed for this URL since
    // precompiled bytecode satisfied the load without calling `op_require_source`.
    if let Some(loader) = state.borrow().try_borrow::<Rc<EsmLoader>>() {
        let _ = loader.take_cjs_source(url);
    }
    Ok(factory)
}

/// Reads a cache miss using its resolved URL, which also serves as the script origin.
const fn op_require_source() -> OpDecl {
    OpDecl::direct_sync_with_shared_state_ref("op_require_source", op_require_source_impl)
}

fn op_require_source_impl(
    ctx: &rquickjs::Ctx<'_>,
    state: &SharedOpState,
    args: &[rquickjs::qjs::JSValue],
) -> Result<rquickjs::qjs::JSValue, JsError> {
    let url = JsStrGuard::from_qjs(ctx, qjs_arg(args, 0))?;
    let url = url.as_str();
    let json = bool::from_qjs(ctx, qjs_arg(args, 1))?;
    let state = state.borrow();
    if url.starts_with("node:") {
        let source = state.borrow::<BuiltinSources>().get(url).ok_or_else(|| {
            JsError::from(LoaderError::new(
                "ERR_UNKNOWN_BUILTIN_MODULE",
                missing_builtin_message(url),
            ))
        })?;
        crate::record_builtin_trace(url);
        return str_into_qjs(ctx, source);
    }

    if !json
        && let Some(mut source) = state
            .try_borrow::<Rc<EsmLoader>>()
            .and_then(|loader| loader.take_cjs_source(url))
    {
        crate::strip_hashbang_in_place(&mut source);
        let source = crate::source_transform::transform_source_owned(source);
        return str_into_qjs(ctx, &source);
    }

    let path = Url::parse(url)
        .ok()
        .and_then(|url| path_from_url(&url))
        .ok_or_else(|| {
            JsError::from(LoaderError::new(
                "ERR_INVALID_URL",
                format!("{url} is not a file URL"),
            ))
        })?;
    let fs = state.borrow::<ModuleFs>();
    let read_error = |message| {
        JsError::from(LoaderError::new(
            "ERR_MODULE_READ",
            format!("{}: {message}", fs.js_path(&path)),
        ))
    };
    let bytes = fs
        .read_cow(&path)
        .map_err(|error| read_error(error.to_string()))?;
    thinpack_core::trace::record_module(&path);
    let skip_transform = json || crate::unstripped_typescript(fs, &path).is_some();
    match bytes {
        Cow::Borrowed(slice) => {
            let text = std::str::from_utf8(slice)
                .map_err(|_| read_error("module is not valid UTF-8".to_owned()))?;
            let stripped = if json {
                Cow::Borrowed(text)
            } else {
                crate::strip_hashbang(text)
            };
            if skip_transform {
                str_into_qjs(ctx, &stripped)
            } else {
                let transformed = crate::source_transform::transform_source(&stripped);
                str_into_qjs(ctx, &transformed)
            }
        }
        Cow::Owned(mut owned) => {
            if !json && owned.starts_with(b"#!") {
                owned[0] = b'/';
                owned[1] = b'/';
            }
            let source = String::from_utf8(owned)
                .map_err(|_| read_error("module is not valid UTF-8".to_owned()))?;
            if skip_transform {
                str_into_qjs(ctx, &source)
            } else {
                let transformed = crate::source_transform::transform_source_owned(source);
                str_into_qjs(ctx, &transformed)
            }
        }
    }
}

/// Reads a native addon from the same file-system view as `op_require_source`.
#[op2]
#[buffer]
fn op_require_source_bytes(
    state: Rc<RefCell<OpState>>,
    #[string] url: &str,
) -> Result<Vec<u8>, JsErrorBox> {
    let path = Url::parse(url)
        .ok()
        .and_then(|url| path_from_url(&url))
        .ok_or_else(|| {
            JsErrorBox::from_err(LoaderError::new(
                "ERR_INVALID_URL",
                format!("{url} is not a file URL"),
            ))
        })?;
    let state = state.borrow();
    let fs = state.borrow::<ModuleFs>();
    let bytes = fs.read(&path).map_err(|error| {
        JsErrorBox::from_err(LoaderError::new(
            "ERR_MODULE_READ",
            format!("{}: {error}", fs.js_path(&path)),
        ))
    })?;
    thinpack_core::trace::record_module(&path);
    Ok(bytes)
}

fn invalid_url(path: &str) -> String {
    format!("e\0ERR_INVALID_URL\0{path} cannot be converted to a file URL\0")
}

const fn resolve_code(error: &thinpack_resolve::Error) -> &'static str {
    use thinpack_resolve::Error;

    match error {
        Error::NotFound => "MODULE_NOT_FOUND",
        Error::NotExported { .. } => "ERR_PACKAGE_PATH_NOT_EXPORTED",
        Error::InvalidPackage { .. } => "ERR_INVALID_PACKAGE_CONFIG",
        Error::Io { .. } => "ERR_MODULE_READ",
    }
}

fn resolve_error(error: &thinpack_resolve::Error, fs: &ModuleFs) -> String {
    format!(
        "e\0{}\0{}\0",
        resolve_code(error),
        error.message(|path| fs.js_path(path))
    )
}

/// Rewrites Unicode `/v` regex literals for `QuickJS` compatibility. Returns
/// an empty string when the source needs no rewrite.
#[op2]
#[string]
fn op_rewrite_source(#[string] source: &str) -> String {
    match crate::source_transform::rewrite_source(source) {
        Cow::Borrowed(_) => String::new(),
        Cow::Owned(rewritten) => rewritten,
    }
}

/// Wraps safe branch blocks in arrow IIFEs when a generated function would
/// exceed `QuickJS`'s 16-bit lexical-scope id. Returns an empty string when the
/// source needs no rewrite.
#[op2]
#[string]
fn op_transform_large_scope_source(#[string] source: &str) -> String {
    crate::source_transform::transform_large_scopes(source).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::windows_drive_rooted_payload_path;

    #[test]
    fn windows_drive_rooted_virtual_payload_paths_are_remapped() {
        assert_eq!(
            windows_drive_rooted_payload_path(r"C:\__thinpack__\cmds\hello.js").as_deref(),
            Some("/__thinpack__/cmds/hello.js")
        );
        assert_eq!(
            windows_drive_rooted_payload_path("d:/__THINPACK__/main.js").as_deref(),
            Some("/__thinpack__/main.js")
        );
        assert_eq!(
            windows_drive_rooted_payload_path(r"C:\__thinpack__extra\x.js"),
            None
        );
        assert_eq!(
            windows_drive_rooted_payload_path(r"C:\tmp\__thinpack__\x.js"),
            None
        );
        assert_eq!(windows_drive_rooted_payload_path(r"C:\app\main.js"), None);
        assert_eq!(
            windows_drive_rooted_payload_path("/__thinpack__/main.js"),
            None
        );
    }

    #[test]
    fn op_loader_resolve_builtin_enforces_visibility_and_prefix_rules() {
        use std::borrow::Cow;

        use thinpack_engine::{Extension, ExtensionFileSource, OpValue};

        use crate::tests::harness::eval_runtime;

        const MOCK_BUILTINS: &[ExtensionFileSource] = &[
            ExtensionFileSource::new("node:fs", "module.exports = { mock: 'fs' };"),
            ExtensionFileSource::new("node:sqlite", "module.exports = { mock: 'sqlite' };"),
            ExtensionFileSource::new(
                "node:thinpack/internal/errors",
                "module.exports = { internal: true };",
            ),
        ];
        let mut runtime = eval_runtime(vec![Extension {
            name: "mock_builtins_for_resolve",
            lazy_loaded_js_files: Cow::Borrowed(MOCK_BUILTINS),
            ..Default::default()
        }]);

        let check = |runtime: &mut thinpack_core::Runtime, specifier: &str| {
            let script = format!(
                "globalThis.__thinpack.core.ops.op_loader_resolve_builtin({})",
                thinpack_core::js_string_literal(specifier)
            );
            match runtime
                .core_mut()
                .evaluate_named("<resolve-builtin>", &script)
                .expect("call op_loader_resolve_builtin")
            {
                OpValue::Text(text) => text,
                other => panic!("expected text, got {other:?}"),
            }
        };

        assert_eq!(check(&mut runtime, "fs"), "node:fs");
        assert_eq!(check(&mut runtime, "node:fs"), "node:fs");
        assert_eq!(check(&mut runtime, "path"), "");
        assert_eq!(check(&mut runtime, "node:path"), "");
        assert_eq!(check(&mut runtime, "node:sqlite"), "node:sqlite");
        for node_only in ["sqlite", "sea", "test", "test/reporters", "ffi"] {
            assert_eq!(
                check(&mut runtime, node_only),
                "",
                "bare `{node_only}` must not resolve"
            );
        }
        assert_eq!(check(&mut runtime, "nonexistent"), "");
        assert_eq!(check(&mut runtime, "node:nonexistent"), "");
        assert_eq!(check(&mut runtime, "node:thinpack/internal/errors"), "");
        assert_eq!(check(&mut runtime, "thinpack/internal/errors"), "");
    }

    #[test]
    fn compile_failure_suggests_mts_for_typescript_files() {
        use std::borrow::Cow;

        use thinpack_engine::Extension;
        use thinpack_ops::{OpDecl, op2};

        use crate::tests::harness::{FixtureDir, eval_runtime, path_literal};

        #[op2]
        #[string]
        fn op_module_strip_typescript_types(
            #[string] code: &str,
            #[string] _filename: &str,
        ) -> String {
            code.replace(": number", "")
        }

        const OPS: &[OpDecl] = &[op_module_strip_typescript_types()];

        let dir = FixtureDir::new("compile-failure-ts-hint");
        let _pkg = dir.write("package.json", r#"{"type":"commonjs"}"#);
        let ts_entry = dir.write("bad.ts", "export const x: number = 1;\n");
        let cts_entry = dir.write("bad.cts", "export const x: number = 1;\n");
        let commonjs_entry = dir.write("bad.cjs", "export const x = 1;\n");

        let mut runtime = eval_runtime(vec![Extension {
            name: "mock_ts_strip_hint",
            ops: Cow::Borrowed(OPS),
            ..Default::default()
        }]);
        runtime
            .execute_script(
                "<check-ts-hint>",
                &format!(
                    r#"
const assertHint = (filePath, expectedExt) => {{
  let caught;
  try {{ require(filePath); }} catch (error) {{ caught = error; }}
  if (!(caught instanceof SyntaxError)) {{
    throw new Error('expected SyntaxError for ' + filePath + ', got ' + caught);
  }}
  const expected = 'rename it to ' + expectedExt + ' or add "type": "module" to the nearest package.json.';
  if (!String(caught.stack).includes(expected)) {{
    throw new Error('missing hint `' + expected + '` in stack:\n' + caught.stack);
  }}
}};
assertHint({ts_entry}, '.mts');
assertHint({cts_entry}, '.mts');
assertHint({commonjs_entry}, '.mjs');
"#,
                    ts_entry = path_literal(&ts_entry),
                    cts_entry = path_literal(&cts_entry),
                    commonjs_entry = path_literal(&commonjs_entry),
                ),
            )
            .expect("verify .ts/.cts/.cjs compileFailure hints");
    }
}
