// `op2` hands the state handle to the op by value; every op body only borrows it.
#![expect(
    clippy::needless_pass_by_value,
    reason = "op2 requires `Rc<RefCell<OpState>>` as the state argument"
)]

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use deno_core::error::CoreErrorKind;
use deno_core::v8;
use deno_core::{ModuleSpecifier, OpDecl, OpState, op2};
use deno_error::JsErrorBox;
use thinpack_core::{BuiltinSources, Invocation, IsMainIsolate, file_url, path_from_url};
use thinpack_resolve::{FileSystem, Format, Resolved};
use url::Url;

#[cfg(feature = "esm-hooks")]
use crate::error::HookError;
use crate::error::LoaderError;
use crate::{EsmLoader, Main, ModuleFs, missing_builtin_message, posix_separators};

pub(crate) const OPS: &[OpDecl] = &[
    op_thinpack_invocation(),
    op_thinpack_is_main_isolate(),
    op_loader_is_packed(),
    op_require_target(),
    op_require_source(),
    op_require_esm(),
    op_entry(),
    op_module_file_url(),
    op_builtin_modules(),
    op_require_resolve(),
    op_require_resolve_paths(),
    op_module_lookup_paths(),
    op_module_global_paths(),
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
];

#[op2]
#[string]
fn op_thinpack_invocation(state: &OpState) -> Option<String> {
    state.try_borrow::<Invocation>().map(|inv| inv.0.clone())
}

#[op2(fast)]
fn op_thinpack_is_main_isolate(state: &OpState) -> bool {
    state
        .try_borrow::<IsMainIsolate>()
        .is_some_and(|main| main.0)
}

#[op2(fast)]
fn op_loader_is_packed(state: &OpState) -> bool {
    matches!(state.borrow::<ModuleFs>(), ModuleFs::Packed(_))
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
    if builtin_name(specifier).is_some_and(|name| builtins.contains(&name)) {
        return Ok(specifier.to_owned());
    }
    if specifier.starts_with("node:") || is_node_builtin(builtins, specifier) {
        return Err(JsErrorBox::from_err(LoaderError::new(
            "ERR_UNKNOWN_BUILTIN_MODULE",
            missing_builtin_message(specifier),
        )));
    }
    let fs = op_state.borrow::<ModuleFs>();
    match resolve_required_file(fs, specifier, parent, search) {
        Ok(resolved) => Ok(fs.js_path(&resolved.path)),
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

fn resolve_required_file(
    fs: &ModuleFs,
    specifier: &str,
    parent: &str,
    search: Option<&[PathBuf]>,
) -> Result<Resolved, thinpack_resolve::Error> {
    let parent_path = Path::new(parent);
    let conditions = fs.conditions(false);
    search.map_or_else(
        || thinpack_resolve::resolve_with_conditions(specifier, parent_path, fs, &conditions),
        |paths| {
            thinpack_resolve::resolve_from_paths(specifier, parent_path, paths, fs, &conditions)
        },
    )
}

// These builtins require the `node:` prefix.
const NODE_SCHEME_ONLY: &[&str] = &["ffi", "sea", "sqlite", "test"];

fn builtin_name(specifier: &str) -> Option<Cow<'_, str>> {
    if specifier.starts_with("node:") {
        return Some(Cow::Borrowed(specifier));
    }
    if specifier.starts_with("thinpack/") || NODE_SCHEME_ONLY.contains(&specifier) {
        return None;
    }
    Some(Cow::Owned(format!("node:{specifier}")))
}

pub(crate) fn is_node_builtin(builtins: &BuiltinSources, specifier: &str) -> bool {
    builtin_name(specifier).is_some_and(|name| {
        builtins.contains(&name) || thinpack_caps::module_of_builtin(&name).is_some()
    })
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
    let paths = if is_relative_specifier(specifier) {
        vec![fs.js_path(parent_directory(parent))]
    } else {
        let mut paths = if parent.is_empty() {
            Vec::new()
        } else {
            let directory = parent_directory(parent);
            let packed = fs.is_packed(directory);
            thinpack_resolve::node_module_paths(directory)
                .into_iter()
                .map(|path| {
                    let path = path.display().to_string();
                    // The lookup includes /node_modules above the /app mount.
                    if packed { posix_separators(path) } else { path }
                })
                .collect()
        };
        paths.extend(
            global_paths
                .split('\0')
                .filter(|path| !path.is_empty())
                .map(str::to_owned),
        );
        paths
    };
    if paths.is_empty() {
        return "n".to_owned();
    }
    let mut reply = String::from("p");
    for path in paths {
        reply.push('\0');
        reply.push_str(&path);
    }
    reply
}

fn is_relative_specifier(specifier: &str) -> bool {
    let bytes = specifier.as_bytes();
    bytes.first() == Some(&b'.')
        && (bytes.len() == 1
            || matches!(bytes[1], b'.' | b'/')
            || (cfg!(windows) && bytes[1] == b'\\'))
}

fn parent_directory(parent: &str) -> &Path {
    Path::new(parent)
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[op2]
#[string]
fn op_module_global_paths() -> String {
    module_global_paths().join("\0")
}

fn module_global_paths() -> Vec<String> {
    let mut paths = Vec::new();
    if let Some(value) = std::env::var_os("NODE_PATH") {
        let delimiter = if cfg!(windows) { ';' } else { ':' };
        paths.extend(
            value
                .to_string_lossy()
                .split(delimiter)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned),
        );
    }
    let home_name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    if let Some(home) = std::env::var_os(home_name).filter(|value| !value.is_empty()) {
        let home = absolute(Path::new(&home));
        paths.push(home.join(".node_modules").to_string_lossy().into_owned());
        paths.push(home.join(".node_libraries").to_string_lossy().into_owned());
    }
    if let Ok(executable) = std::env::current_exe() {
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
/// rooted at `/app` on every platform; relative host paths resolve against the
/// cwd, as they do in Node.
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
        Url::from_file_path(cwd.join("[cwd]"))
            .map_err(|()| JsErrorBox::generic("the cwd cannot be represented as a URL"))?
            .to_string()
    } else {
        parent.to_owned()
    };
    op_state.try_borrow::<Rc<EsmLoader>>().map_or_else(
        || {
            let builtins = op_state.borrow::<BuiltinSources>();
            crate::esm::resolve(fs, builtins, specifier, &referrer).map(|(url, _)| url.to_string())
        },
        |loader| {
            loader
                .resolve_default(specifier, &referrer)
                .map(|url| url.to_string())
        },
    )
}

#[op2]
#[string]
fn op_esm_load_default(
    state: Rc<RefCell<OpState>>,
    #[string] url: &str,
) -> Result<String, JsErrorBox> {
    let specifier =
        ModuleSpecifier::parse(url).map_err(|error| JsErrorBox::generic(error.to_string()))?;
    let op_state = state.borrow();
    let fs = op_state.borrow::<ModuleFs>();
    let builtins = op_state.borrow::<BuiltinSources>();
    let format = op_state
        .try_borrow::<Rc<EsmLoader>>()
        .and_then(|loader| loader.resolved_format(&specifier));
    let (format, source) = crate::esm::default_source(fs, builtins, &specifier, None, format)?;
    Ok(format!("{format}\0{source}"))
}

#[op2]
#[string]
fn op_esm_format(state: Rc<RefCell<OpState>>, #[string] url: &str) -> String {
    let Ok(specifier) = ModuleSpecifier::parse(url) else {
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
    let fs = op_state.borrow::<ModuleFs>();

    if let Some(name) = builtin_name(specifier)
        && builtins.contains(&name)
    {
        return format!("b\0{name}\0{name}\0");
    }
    if specifier.starts_with("node:") || is_node_builtin(builtins, specifier) {
        return format!(
            "e\0ERR_UNKNOWN_BUILTIN_MODULE\0{}\0",
            missing_builtin_message(specifier)
        );
    }

    match resolve_required_file(fs, specifier, parent, None) {
        Ok(resolved) => require_target(&resolved, fs),
        Err(error) => resolve_error(&error, fs),
    }
}

#[cfg(feature = "esm-hooks")]
#[op2(fast)]
fn op_esm_async_active(state: Rc<RefCell<OpState>>) -> bool {
    state
        .borrow()
        .try_borrow::<Rc<EsmLoader>>()
        .is_some_and(|loader| loader.async_active())
}

#[cfg(feature = "esm-hooks")]
#[op2(fast)]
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
#[string]
#[cfg(feature = "esm-hooks")]
fn op_esm_async_load(
    state: Rc<RefCell<OpState>>,
    #[string] url: &str,
    #[string] format: &str,
    #[string] attributes: &str,
    #[string] conditions: &str,
) -> String {
    match loader(&state).and_then(|loader| loader.async_load(url, format, attributes, conditions)) {
        Ok((format, source)) => format!("ok\0{format}\0{source}"),
        Err(error) => error.encode(),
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
fn loader(state: &Rc<RefCell<OpState>>) -> Result<Rc<EsmLoader>, HookError> {
    state
        .borrow()
        .try_borrow::<Rc<EsmLoader>>()
        .cloned()
        .ok_or_else(|| HookError::new("Error", "the ESM loader hook host is not installed"))
}

#[op2(reentrant)]
fn op_require_esm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Rc<RefCell<OpState>>,
    #[string] specifier: &str,
) -> Result<v8::Local<'s, v8::Value>, JsErrorBox> {
    let loader = state.borrow().try_borrow::<Rc<EsmLoader>>().cloned();
    let _require = loader.as_deref().map(EsmLoader::enter_require);
    deno_core::require_esm(scope, specifier)
        .map(|namespace| v8::Local::<v8::Object>::new(scope, namespace).into())
        .map_err(|error| {
            // The engine reports top-level await as a plain generic error with
            // no code; tag it with the standard `code\0detail` prefix so the
            // loader can recognise it without matching the message prose.
            match error.0.as_ref() {
                CoreErrorKind::TLA => {
                    JsErrorBox::new("Error", format!("ERR_REQUIRE_ASYNC_MODULE\0{error}"))
                }
                _ => JsErrorBox::generic(error.to_string()),
            }
        })
}

#[op2]
#[string]
fn op_entry(state: Rc<RefCell<OpState>>) -> String {
    let op_state = state.borrow();
    let fs = op_state.borrow::<ModuleFs>();
    match op_state.borrow::<Main>() {
        Main::File(path) => file_url(path).map_or_else(
            || invalid_url(&fs.js_path(path)),
            |url| format!("f\0{}\0{url}\0", fs.js_path(path)),
        ),
        Main::Eval(source) => {
            let filename = std::env::current_dir()
                .map_or_else(|_| "[eval]".into(), |directory| directory.join("[eval]"));
            let url = file_url(&filename).map_or_else(|| "thinpack:eval".to_owned(), String::from);
            format!("v\0{}\0{url}\0{source}", fs.js_path(&filename))
        }
    }
}

/// The stack origin for source compiled from memory by `Module.prototype._compile`.
#[op2]
#[string]
fn op_module_file_url(#[string] filename: &str) -> String {
    file_url(Path::new(filename)).map_or_else(|| "thinpack:compile".to_owned(), String::from)
}

fn require_target(resolved: &Resolved, fs: &ModuleFs) -> String {
    let path = fs.js_path(&resolved.path);

    if let Some(message) = crate::unstripped_typescript(fs, &resolved.path) {
        return format!("e\0ERR_UNKNOWN_FILE_EXTENSION\0{message}\0");
    }

    let Some(url) = file_url(&resolved.path) else {
        return invalid_url(&path);
    };

    let kind = match resolved.format {
        Format::CommonJs => 'f',
        Format::Json => 'j',
        Format::Esm => 'm',
    };
    format!("{kind}\0{path}\0{url}\0")
}

/// Reads a cache miss using its resolved URL, which also serves as the script origin.
#[op2]
#[string]
fn op_require_source(
    state: Rc<RefCell<OpState>>,
    #[string] url: &str,
    json: bool,
) -> Result<String, JsErrorBox> {
    let state = state.borrow();
    if url.starts_with("node:") {
        return state
            .borrow::<BuiltinSources>()
            .get(url)
            .map(str::to_owned)
            .ok_or_else(|| {
                JsErrorBox::from_err(LoaderError::new(
                    "ERR_UNKNOWN_BUILTIN_MODULE",
                    missing_builtin_message(url),
                ))
            });
    }

    let path = Url::parse(url)
        .ok()
        .and_then(|url| path_from_url(&url))
        .ok_or_else(|| {
            JsErrorBox::from_err(LoaderError::new(
                "ERR_INVALID_URL",
                format!("{url} is not a file URL"),
            ))
        })?;
    let fs = state.borrow::<ModuleFs>();
    let read_error = |message| {
        JsErrorBox::from_err(LoaderError::new(
            "ERR_MODULE_READ",
            format!("{}: {message}", fs.js_path(&path)),
        ))
    };
    let bytes = fs
        .read(&path)
        .map_err(|error| read_error(error.to_string()))?;
    let source =
        String::from_utf8(bytes).map_err(|_| read_error("module is not valid UTF-8".to_owned()))?;
    Ok(if json {
        source
    } else {
        match crate::strip_hashbang(&source) {
            Cow::Borrowed(_) => source,
            Cow::Owned(source) => source,
        }
    })
}

fn invalid_url(path: &str) -> String {
    format!("e\0ERR_INVALID_URL\0{path} cannot be converted to a file URL\0")
}

const fn resolve_code(error: &thinpack_resolve::Error) -> &'static str {
    use thinpack_resolve::Error;

    match error {
        Error::NotFound => "MODULE_NOT_FOUND",
        Error::NotExported { .. } => "ERR_PACKAGE_PATH_NOT_EXPORTED",
        Error::Unsupported { .. } => "ERR_UNKNOWN_FILE_EXTENSION",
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
