#![expect(
    clippy::undocumented_unsafe_blocks,
    reason = "this crate is the Node-API C ABI bridge; every QuickJS call operates on checked live env and handle pointers described in the crate overview"
)]

//! Node-API host bridge for dynamically loaded native addons.
//!
//! Native addons are shared libraries that either export
//! `napi_register_module_v1` (symbol-based registration) or call
//! `napi_module_register` from a library constructor (the legacy
//! `NAPI_MODULE`/`NAPI_MODULE_X` registration path). This module exports the
//! subset of Node-API used by the runtime's supported addons and maps it onto
//! the active `QuickJS` context. The addon bytes come from the runtime file
//! system (host or packed payload), so a packed executable can load a native
//! addon embedded in its payload without an external `.node` file. No WAMR or
//! native-library auto-discovery is involved.

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void};
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::ptr;

use libloading::Library;
use rquickjs::{Ctx, Exception, Value, qjs};

mod async_work;
mod buffers;
mod env;
mod errors;
mod external;
mod functions;
mod objects;
mod threadsafe;
mod values;
mod wrap;

pub use self::env::{HandleSlot, NapiEnv};

/// Converts WTF-8 bytes produced by `QuickJS` into UTF-8, replacing lone
/// surrogates and other invalid sequences with U+FFFD.
#[must_use]
pub fn wtf8_to_string(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                if valid > 0 {
                    // SAFETY: `Utf8Error::valid_up_to` guarantees `rest[..valid]` is valid UTF-8.
                    let text = unsafe { std::str::from_utf8_unchecked(&rest[..valid]) };
                    out.push_str(text);
                }
                let invalid = &rest[valid..];
                if invalid.len() >= 3
                    && invalid[0] == 0xED
                    && (0xA0..=0xBF).contains(&invalid[1])
                    && (0x80..=0xBF).contains(&invalid[2])
                {
                    out.push('\u{FFFD}');
                    rest = &invalid[3..];
                } else {
                    let invalid_len = error.error_len().unwrap_or(invalid.len());
                    out.push('\u{FFFD}');
                    rest = &invalid[invalid_len..];
                }
            }
        }
    }
    out
}

/// Process-local state for Node-API addons loaded by one engine runtime.
#[derive(Default)]
pub struct NativeAddonState {
    #[expect(
        clippy::vec_box,
        reason = "N-API env pointers passed to addons must remain stable across growth"
    )]
    envs: Vec<Box<NapiEnv>>,
    modules: Vec<NapiModule>,
    libraries: Vec<Library>,
    temp_files: Vec<StagedAddon>,
}

impl fmt::Debug for NativeAddonState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeAddonState")
            .field("envs", &self.envs.len())
            .field("modules", &self.modules.len())
            .field("libraries", &self.libraries.len())
            .field("temp_files", &self.temp_files.len())
            .finish()
    }
}

pub type RegisterFn = unsafe extern "C" fn(*mut NapiEnv, *mut HandleSlot) -> *mut HandleSlot;

/// Node's `napi_module` registration record (`node_api.h`). The constructor of
/// an addon built with the legacy `NAPI_MODULE` macro passes this struct to
/// `napi_module_register` while `dlopen` is running.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct NapiModule {
    nm_version: i32,
    nm_flags: u32,
    nm_filename: *const c_char,
    nm_register_func: Option<RegisterFn>,
    nm_modname: *const c_char,
    nm_priv: *mut c_void,
    reserved: [*mut c_void; 4],
}

thread_local! {
    static PENDING_NAPI_MODULE: Cell<Option<NapiModule>> = const { Cell::new(None) };
}

fn take_pending_napi_module() -> Option<NapiModule> {
    PENDING_NAPI_MODULE.with(|pending| pending.replace(None))
}

fn legacy_register_function(module: NapiModule) -> Result<(NapiModule, RegisterFn), &'static str> {
    let Some(register) = module.nm_register_func else {
        return Err("Module has no declared entry point.");
    };
    Ok((module, register))
}

/// Registers a Node-API addon constructed with the legacy `NAPI_MODULE` macro.
///
/// Node's loader stashes the module on the thread that opened the shared
/// library and consumes it immediately after `dlopen` returns; the addon
/// constructor calls this function before any JavaScript runs.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_module_register(module: *mut NapiModule) {
    if module.is_null() {
        return;
    }
    // SAFETY: Node-API addons pass a pointer to their static `napi_module`
    // record. Copy it while the shared object is being loaded so registration
    // does not depend on later stack or library state.
    let module = unsafe { *module };
    PENDING_NAPI_MODULE.with(|pending| pending.set(Some(module)));
}

struct StagedAddon {
    path: PathBuf,
    #[cfg(windows)]
    _file: std::fs::File,
    // Declared after `_file` so Windows closes the file handle before removing
    // the temporary directory.
    _directory: tempfile::TempDir,
}

#[cfg(unix)]
fn write_staged_file(file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;

    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)
}

#[cfg(not(unix))]
fn write_staged_file(file: &mut std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    file.write_all(bytes)
}

impl NativeAddonState {
    pub fn clear(&mut self) {
        for env in self.envs.drain(..) {
            env.destroy();
        }
        // Keep the shared objects mapped until every addon environment has run
        // its cleanup hooks and finalizers.
        self.modules.clear();
        self.libraries.clear();
        self.temp_files.clear();
    }

    /// Opens a native addon shared library and prepares an environment for it.
    ///
    /// # Errors
    ///
    /// Returns a JS exception if staging, loading, symbol lookup, or environment
    /// creation fails.
    pub fn open_and_prepare(
        state: &RefCell<Self>,
        ctx: &Ctx<'_>,
        filename: &str,
        bytes: &[u8],
    ) -> rquickjs::Result<(*mut NapiEnv, RegisterFn)> {
        let failed = |message: String| -> rquickjs::Error {
            Exception::throw_message(ctx, &format!("{filename}: {message}"))
        };
        // A legacy addon registers itself from a library constructor while
        // `dlopen` runs. Clear any stale registration, then consume the one
        // made by this library after it opens.
        let _ = take_pending_napi_module();
        let opened = Self::open_library(bytes);
        let pending = take_pending_napi_module();
        let (library, staged) = opened.map_err(failed)?;
        let (module, register) = if let Some(module) = pending {
            match legacy_register_function(module) {
                Ok((module, register)) => (Some(module), register),
                Err(message) => {
                    drop(library);
                    drop(staged);
                    return Err(failed(message.to_owned()));
                }
            }
        } else {
            let register_result = unsafe {
                library
                    .get::<RegisterFn>(b"napi_register_module_v1\0")
                    .map(|symbol| *symbol)
            };
            let register = match register_result {
                Ok(register) => register,
                Err(error) => {
                    drop(library);
                    drop(staged);
                    return Err(failed(format!("not a Node-API addon: {error}")));
                }
            };
            (None, register)
        };
        let env_ptr = Self::prepare_env(state, ctx, library, staged, module, filename)?;
        Ok((env_ptr, register))
    }

    fn prepare_env(
        state: &RefCell<Self>,
        ctx: &Ctx<'_>,
        library: Library,
        staged: Option<StagedAddon>,
        module: Option<NapiModule>,
        filename: &str,
    ) -> rquickjs::Result<*mut NapiEnv> {
        let mut guard = state.borrow_mut();
        let env_ptr = match guard.create_env(ctx, filename) {
            Ok(env_ptr) => env_ptr,
            Err(error) => {
                drop(guard);
                drop(library);
                drop(staged);
                return Err(error);
            }
        };
        // Retain the shared library before running addon initialization so any wraps,
        // finalizers, or cleanup hooks installed before a throw stay backed by mapped
        // code until `clear()` runs teardown.
        if let Some(module) = module {
            guard.modules.push(module);
        }
        if let Some(staged) = staged {
            guard.temp_files.push(staged);
        }
        guard.libraries.push(library);
        Ok(env_ptr)
    }

    /// Invokes a native addon's registration entry point and returns its exports.
    ///
    /// # Safety
    ///
    /// `env_ptr` must be a live environment pointer returned by
    /// [`Self::open_and_prepare`] for `ctx` and must remain alive for the
    /// duration of `register`.
    ///
    /// # Errors
    ///
    /// Returns a JS exception if creating the exports object fails or if the
    /// addon leaves a pending exception.
    pub unsafe fn invoke_register<'js>(
        ctx: &Ctx<'js>,
        env_ptr: *mut NapiEnv,
        register: RegisterFn,
    ) -> rquickjs::Result<Value<'js>> {
        let env = unsafe { &*env_ptr };
        env.push_scope();
        let ctx_ptr = ctx.as_raw().as_ptr();
        let exports_value = unsafe { qjs::JS_NewObject(ctx_ptr) };
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(exports_value) } == qjs::JS_TAG_EXCEPTION {
            let exception = unsafe { qjs::JS_GetException(ctx_ptr) };
            let _ = env.pop_scope();
            unsafe {
                qjs::JS_Throw(ctx_ptr, exception);
            }
            return Err(rquickjs::Error::Exception);
        }
        let exports = env.make_handle(exports_value);
        let result = unsafe { register(env_ptr, exports) };
        if let Some(exception) = env.take_pending_exception() {
            let _ = env.pop_scope();
            unsafe {
                qjs::JS_Throw(ctx_ptr, exception);
            }
            return Err(rquickjs::Error::Exception);
        }
        let value_raw = if result.is_null() {
            env.make_handle(unsafe { qjs::JS_DupValue(ctx_ptr, (*exports).value) })
        } else {
            result
        };
        let raw = unsafe { (*value_raw).value };
        let owned = unsafe { qjs::JS_DupValue(ctx_ptr, raw) };
        let _ = env.pop_scope();
        // SAFETY: `owned` is a value owned by this context and stays alive until
        // wrapped in a `Value` tied to the same `ctx` lifetime.
        let value = unsafe { Value::from_raw(ctx.clone(), owned) };
        Ok(value)
    }

    fn stage_library_in(parent: &Path, bytes: &[u8]) -> Result<StagedAddon, String> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("thinpack-napi-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let directory = builder
            .tempdir_in(parent)
            .map_err(|error| format!("cannot stage native addon: {error}"))?;
        let path = directory.path().join("addon.node");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            options.mode(0o600);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;

            const FILE_SHARE_READ: u32 = 0x0000_0001;
            options.share_mode(FILE_SHARE_READ);
        }
        let mut file = options
            .open(&path)
            .map_err(|error| format!("cannot stage native addon: {error}"))?;
        write_staged_file(&mut file, bytes)
            .map_err(|error| format!("cannot write native addon: {error}"))?;
        #[cfg(windows)]
        return Ok(StagedAddon {
            path,
            _file: file,
            _directory: directory,
        });
        #[cfg(not(windows))]
        {
            drop(file);
            Ok(StagedAddon {
                path,
                _directory: directory,
            })
        }
    }

    fn open_library(bytes: &[u8]) -> Result<(Library, Option<StagedAddon>), String> {
        let staged = Self::stage_library_in(&std::env::temp_dir(), bytes)?;
        // SAFETY: the file contains the caller-provided addon bytes and lives in
        // a private temporary directory owned by this process.
        let library = unsafe { Library::new(&staged.path) }
            .map_err(|error| format!("cannot load native addon: {error}"))?;
        #[cfg(unix)]
        {
            drop(staged);
            Ok((library, None))
        }
        #[cfg(not(unix))]
        Ok((library, Some(staged)))
    }

    fn create_env(&mut self, ctx: &Ctx<'_>, filename: &str) -> rquickjs::Result<*mut NapiEnv> {
        let ctx_ptr = ctx.as_raw().as_ptr();
        let Ok(env) = NapiEnv::new(ctx_ptr, filename) else {
            if unsafe { qjs::JS_HasException(ctx_ptr) } {
                return Err(rquickjs::Error::Exception);
            }
            return Err(Exception::throw_message(
                ctx,
                "cannot create Node-API environment",
            ));
        };
        self.envs.push(Box::new(env));
        let env = self.envs.last_mut().expect("pushed NapiEnv");
        Ok(ptr::from_mut(env.as_mut()))
    }
}

#[cfg(test)]
mod tests;
