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
mod tests {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::NativeAddonState;
    use super::env::{
        CallbackInfo, HandleSlot, NAPI_AUTO_LENGTH, NAPI_INVALID_ARG, NAPI_OK, NapiEnv,
    };
    use super::functions::{napi_create_function, napi_define_class, napi_get_cb_info};
    use super::objects::{napi_create_object, napi_set_named_property};
    use super::values::{
        napi_create_int32, napi_create_string_utf8, napi_get_global, napi_get_value_int32,
        napi_get_value_string_latin1, napi_get_value_string_utf8,
    };
    use super::wrap::{napi_add_env_cleanup_hook, napi_remove_env_cleanup_hook};

    unsafe extern "C" fn add_callback(
        env: *mut NapiEnv,
        info: *mut CallbackInfo,
    ) -> *mut HandleSlot {
        let mut argc = 2_usize;
        let mut handles = [ptr::null_mut(); 2];
        napi_get_cb_info(
            env,
            info,
            &raw mut argc,
            handles.as_mut_ptr(),
            ptr::null_mut(),
            ptr::null_mut(),
        );
        let mut left = 0;
        let mut right = 0;
        napi_get_value_int32(env, handles[0], &raw mut left);
        napi_get_value_int32(env, handles[1], &raw mut right);
        let mut output = ptr::null_mut();
        napi_create_int32(env, left + right, &raw mut output);
        output
    }

    unsafe extern "C" fn cleanup_a(arg: *mut c_void) {
        let counter = unsafe { &*arg.cast::<AtomicUsize>() };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    unsafe extern "C" fn cleanup_b(arg: *mut c_void) {
        let counter = unsafe { &*arg.cast::<AtomicUsize>() };
        counter.fetch_add(10, Ordering::Relaxed);
    }

    #[test]
    fn functions_and_scalar_values_roundtrip() {
        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            let mut function = ptr::null_mut();
            assert_eq!(
                napi_create_function(
                    env,
                    c"add".as_ptr(),
                    NAPI_AUTO_LENGTH,
                    Some(add_callback),
                    ptr::null_mut(),
                    &raw mut function,
                ),
                NAPI_OK
            );
            let mut global = ptr::null_mut();
            assert_eq!(napi_get_global(env, &raw mut global), NAPI_OK);
            assert_eq!(
                napi_set_named_property(env, global, c"add".as_ptr(), function),
                NAPI_OK
            );
            let result: i32 = ctx.eval("add(20, 22)").expect("call addon function");
            assert_eq!(result, 42);

            let mut string = ptr::null_mut();
            assert_eq!(
                napi_create_string_utf8(
                    env,
                    c"h\xc3\xa9".as_ptr(),
                    NAPI_AUTO_LENGTH,
                    &raw mut string
                ),
                NAPI_OK
            );
            let mut buffer = [0_i8; 8];
            let mut length = 0_usize;
            assert_eq!(
                napi_get_value_string_utf8(
                    env,
                    string,
                    buffer.as_mut_ptr(),
                    buffer.len(),
                    &raw mut length
                ),
                NAPI_OK
            );
            assert_eq!(length, 3);
            let bytes = buffer[..4]
                .iter()
                .map(|&byte| byte.cast_unsigned())
                .collect::<Vec<_>>();
            assert_eq!(bytes, b"h\xc3\xa9\0");

            let mut latin1_len = 0_usize;
            assert_eq!(
                napi_get_value_string_latin1(env, string, ptr::null_mut(), 0, &raw mut latin1_len),
                NAPI_OK
            );
            assert_eq!(latin1_len, 2);
            state.clear();
        });
    }

    #[test]
    fn function_and_class_names_stop_at_a_nul_byte() {
        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            let mut global = ptr::null_mut();
            assert_eq!(napi_get_global(env, &raw mut global), NAPI_OK);

            let trailing_nul = b"decompress\0";
            let mut function = ptr::null_mut();
            assert_eq!(
                napi_create_function(
                    env,
                    trailing_nul.as_ptr().cast(),
                    trailing_nul.len(),
                    Some(add_callback),
                    ptr::null_mut(),
                    &raw mut function,
                ),
                NAPI_OK
            );
            assert_eq!(
                napi_set_named_property(env, global, c"decompress".as_ptr(), function),
                NAPI_OK
            );
            let function_name: String = ctx.eval("decompress.name").expect("read function name");
            assert_eq!(function_name, "decompress");

            let embedded_nul = b"com\0press";
            let mut truncated = ptr::null_mut();
            assert_eq!(
                napi_create_function(
                    env,
                    embedded_nul.as_ptr().cast(),
                    embedded_nul.len(),
                    Some(add_callback),
                    ptr::null_mut(),
                    &raw mut truncated,
                ),
                NAPI_OK
            );
            assert_eq!(
                napi_set_named_property(env, global, c"truncated".as_ptr(), truncated),
                NAPI_OK
            );
            let truncated_name: String = ctx.eval("truncated.name").expect("read truncated name");
            assert_eq!(truncated_name, "com");

            let class_name = b"Widget\0";
            let mut class = ptr::null_mut();
            assert_eq!(
                napi_define_class(
                    env,
                    class_name.as_ptr().cast(),
                    class_name.len(),
                    Some(add_callback),
                    ptr::null_mut(),
                    0,
                    ptr::null(),
                    &raw mut class,
                ),
                NAPI_OK
            );
            assert_eq!(
                napi_set_named_property(env, global, c"Widget".as_ptr(), class),
                NAPI_OK
            );
            let evaluated_class: String = ctx.eval("Widget.name").expect("read class name");
            assert_eq!(evaluated_class, "Widget");
            state.clear();
        });
    }

    #[test]
    fn remove_env_cleanup_hook_matches_function_pointer_and_argument() {
        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        let counter = AtomicUsize::new(0);
        let arg = (&raw const counter).cast_mut().cast::<c_void>();
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            assert_eq!(
                napi_add_env_cleanup_hook(env, Some(cleanup_a), arg),
                NAPI_OK
            );
            assert_eq!(
                napi_add_env_cleanup_hook(env, Some(cleanup_b), arg),
                NAPI_OK
            );
            // Removing `cleanup_a` must remove `cleanup_a`, not `cleanup_b` even though
            // both share the same `arg`.
            assert_eq!(
                napi_remove_env_cleanup_hook(env, Some(cleanup_a), arg),
                NAPI_OK
            );
            assert_eq!(
                napi_remove_env_cleanup_hook(env, Some(cleanup_a), arg),
                NAPI_INVALID_ARG
            );
            state.clear();
        });
        assert_eq!(counter.load(Ordering::Relaxed), 10);
    }

    unsafe extern "C" fn count_finalize(_env: *mut NapiEnv, data: *mut c_void, _hint: *mut c_void) {
        let counter = unsafe { &*data.cast::<AtomicUsize>() };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    #[test]
    fn remove_wrap_detaches_without_calling_finalizer_and_failed_wrap_does_not_leak() {
        use super::env::NAPI_GENERIC_FAILURE;
        use super::wrap::{napi_remove_wrap, napi_unwrap, napi_wrap};

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        let finalized = AtomicUsize::new(0);
        let data = (&raw const finalized).cast_mut().cast::<c_void>();
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let mut object = ptr::null_mut();
            assert_eq!(napi_create_object(env, &raw mut object), NAPI_OK);
            assert_eq!(
                napi_wrap(
                    env,
                    object,
                    data,
                    Some(count_finalize),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ),
                NAPI_OK
            );
            let mut unwrapped = ptr::null_mut();
            assert_eq!(napi_unwrap(env, object, &raw mut unwrapped), NAPI_OK);
            assert_eq!(unwrapped, data);

            let mut removed = ptr::null_mut();
            assert_eq!(napi_remove_wrap(env, object, &raw mut removed), NAPI_OK);
            assert_eq!(removed, data);
            // Removing the wrap must NOT invoke the finalizer.
            assert_eq!(finalized.load(Ordering::Relaxed), 0);
            assert_eq!(
                napi_unwrap(env, object, &raw mut unwrapped),
                NAPI_INVALID_ARG
            );

            // Wrapping a frozen object fails to define the internal property and
            // must not leak a wrap entry whose finalizer runs on teardown.
            let frozen: rquickjs::Value<'_> = ctx.eval("Object.freeze({})").expect("frozen object");
            let frozen_handle = unsafe { (*env).make_handle_dup(frozen.as_raw()) };
            assert_eq!(
                napi_wrap(
                    env,
                    frozen_handle,
                    data,
                    Some(count_finalize),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ),
                NAPI_GENERIC_FAILURE
            );

            state.clear();
        });
        assert_eq!(finalized.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn get_value_string_respects_zero_size_and_utf8_char_boundaries() {
        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            // "h" (1 byte) + "é" (2 bytes) + "😀" (4 bytes) = 7 UTF-8 bytes, 3 chars.
            let text = "h\u{00e9}\u{1f600}";
            let mut string = ptr::null_mut();
            assert_eq!(
                napi_create_string_utf8(env, text.as_ptr().cast(), text.len(), &raw mut string),
                NAPI_OK
            );

            // Null buffer returns full UTF-8 byte length.
            let mut len = 99_usize;
            assert_eq!(
                napi_get_value_string_utf8(env, string, ptr::null_mut(), 0, &raw mut len),
                NAPI_OK
            );
            assert_eq!(len, 7);

            // Non-null buffer with buffer_size == 0 writes 0 bytes and leaves buffer untouched.
            let mut sentinel = [0x5a_i8; 8];
            len = 99;
            assert_eq!(
                napi_get_value_string_utf8(env, string, sentinel.as_mut_ptr(), 0, &raw mut len),
                NAPI_OK
            );
            assert_eq!(len, 0);
            assert_eq!(sentinel, [0x5a_i8; 8]);

            // buffer_size == 1 writes only the NUL terminator.
            assert_eq!(
                napi_get_value_string_utf8(env, string, sentinel.as_mut_ptr(), 1, &raw mut len),
                NAPI_OK
            );
            assert_eq!(len, 0);
            assert_eq!(sentinel[0], 0);

            // buffer_size == 3 allows at most 2 bytes: must truncate at "h" (1 byte)
            // instead of splitting "é" mid-codepoint.
            let mut buf = [0x5a_i8; 8];
            assert_eq!(
                napi_get_value_string_utf8(env, string, buf.as_mut_ptr(), 3, &raw mut len),
                NAPI_OK
            );
            assert_eq!(len, 1);
            assert_eq!(buf[0].cast_unsigned(), b'h');
            assert_eq!(buf[1], 0);

            // buffer_size == 6 allows at most 5 bytes: must truncate at "hé" (3 bytes)
            // instead of splitting the 4-byte emoji.
            let mut buf = [0x5a_i8; 8];
            assert_eq!(
                napi_get_value_string_utf8(env, string, buf.as_mut_ptr(), 6, &raw mut len),
                NAPI_OK
            );
            assert_eq!(len, 3);
            let copied: Vec<u8> = buf[..4].iter().map(|&b| b.cast_unsigned()).collect();
            assert_eq!(copied, b"h\xc3\xa9\0");

            // Latin-1: null buffer returns char count; non-null buffer with size 0 returns 0.
            let mut latin1_len = 99_usize;
            assert_eq!(
                napi_get_value_string_latin1(env, string, ptr::null_mut(), 0, &raw mut latin1_len),
                NAPI_OK
            );
            assert_eq!(latin1_len, 3);

            let mut latin1_buf = [0x5a_i8; 4];
            latin1_len = 99;
            assert_eq!(
                napi_get_value_string_latin1(
                    env,
                    string,
                    latin1_buf.as_mut_ptr(),
                    0,
                    &raw mut latin1_len
                ),
                NAPI_OK
            );
            assert_eq!(latin1_len, 0);
            assert_eq!(latin1_buf, [0x5a_i8; 4]);

            state.clear();
        });
    }

    #[test]
    fn buffers_and_typed_arrays_roundtrip() {
        use super::buffers::{
            napi_create_buffer_copy, napi_get_buffer_info, napi_get_typedarray_info,
        };
        use super::env::{NAPI_INVALID_ARG, NAPI_OK};

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let source = [1_u8, 2, 3, 4];
            let mut copied_data = ptr::null_mut();
            let mut buffer = ptr::null_mut();
            assert_eq!(
                napi_create_buffer_copy(
                    env,
                    source.len(),
                    source.as_ptr().cast(),
                    &raw mut copied_data,
                    &raw mut buffer,
                ),
                NAPI_OK
            );
            assert!(!copied_data.is_null());
            let mut data = ptr::null_mut();
            let mut length = 0_usize;
            assert_eq!(
                napi_get_buffer_info(env, buffer, &raw mut data, &raw mut length),
                NAPI_OK
            );
            assert_eq!(data, copied_data);
            assert_eq!(length, source.len());
            assert_eq!(
                unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) },
                source
            );

            let subarray: rquickjs::Value<'_> = ctx
                .eval("globalThis.__ta = new Uint16Array([10, 20, 30, 40]); __ta.subarray(1, 3)")
                .expect("subarray eval");
            let typedarray = unsafe { (*env).make_handle_dup(subarray.as_raw()) };
            let mut ty = -1_i32;
            let mut ta_length = 0_usize;
            let mut ta_data = ptr::null_mut();
            let mut arraybuffer = ptr::null_mut();
            let mut byte_offset = 0_usize;
            assert_eq!(
                napi_get_typedarray_info(
                    env,
                    typedarray,
                    &raw mut ty,
                    &raw mut ta_length,
                    &raw mut ta_data,
                    &raw mut arraybuffer,
                    &raw mut byte_offset,
                ),
                NAPI_OK
            );
            assert_eq!(ty, 4); // napi_uint16_array
            assert_eq!(ta_length, 2);
            assert_eq!(byte_offset, 2);
            assert!(!arraybuffer.is_null());
            assert_eq!(
                unsafe { std::slice::from_raw_parts(ta_data.cast::<u16>(), 2) },
                [20, 30]
            );

            let wrong_type: rquickjs::Value<'_> = ctx.eval("({})").expect("object eval");
            let wrong_handle = unsafe { (*env).make_handle_dup(wrong_type.as_raw()) };
            assert_eq!(
                napi_get_typedarray_info(
                    env,
                    wrong_handle,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ),
                NAPI_INVALID_ARG
            );
            assert_eq!(
                napi_get_buffer_info(env, wrong_handle, &raw mut data, &raw mut length),
                NAPI_INVALID_ARG
            );
            state.clear();
        });
    }

    #[test]
    fn strings_scripts_and_handle_scopes_roundtrip() {
        use super::buffers::{napi_create_string_utf16, napi_run_script};
        use super::env::{
            NAPI_AUTO_LENGTH, NAPI_OK, napi_close_handle_scope, napi_open_handle_scope,
        };
        use super::values::{
            napi_create_string_utf8, napi_get_value_int32, napi_get_value_string_utf8,
        };

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let units = [0x0048_u16, 0x00E9, 0xD83D, 0xDE00, 0];
            let mut utf16 = ptr::null_mut();
            assert_eq!(
                napi_create_string_utf16(env, units.as_ptr(), NAPI_AUTO_LENGTH, &raw mut utf16),
                NAPI_OK
            );
            let mut utf8 = [0_i8; 16];
            let mut utf8_len = 0_usize;
            assert_eq!(
                napi_get_value_string_utf8(
                    env,
                    utf16,
                    utf8.as_mut_ptr(),
                    utf8.len(),
                    &raw mut utf8_len
                ),
                NAPI_OK
            );
            let bytes = utf8[..utf8_len]
                .iter()
                .map(|byte| byte.cast_unsigned())
                .collect::<Vec<_>>();
            assert_eq!(
                std::str::from_utf8(&bytes).expect("utf8"),
                "H\u{e9}\u{1f600}"
            );

            let mut script_source = ptr::null_mut();
            assert_eq!(
                napi_create_string_utf8(
                    env,
                    c"6 * 7".as_ptr(),
                    NAPI_AUTO_LENGTH,
                    &raw mut script_source
                ),
                NAPI_OK
            );
            let mut script_result = ptr::null_mut();
            assert_eq!(
                napi_run_script(env, script_source, &raw mut script_result),
                NAPI_OK
            );
            let mut script_value = 0_i32;
            assert_eq!(
                napi_get_value_int32(env, script_result, &raw mut script_value),
                NAPI_OK
            );
            assert_eq!(script_value, 42);

            let mut scope = ptr::null_mut();
            assert_eq!(napi_open_handle_scope(env, &raw mut scope), NAPI_OK);
            assert_eq!(napi_close_handle_scope(env, scope), NAPI_OK);
            state.clear();
        });
    }

    #[test]
    fn external_buffers_and_threadsafe_functions_finalize() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::buffers::napi_create_external_buffer;
        use super::env::{NAPI_OK, NapiEnv};
        use super::threadsafe::{
            napi_call_threadsafe_function, napi_create_threadsafe_function,
            napi_release_threadsafe_function, napi_unref_threadsafe_function,
        };

        unsafe extern "C" fn finalize_external(
            _env: *mut NapiEnv,
            _data: *mut c_void,
            hint: *mut c_void,
        ) {
            let counter = unsafe { &*hint.cast::<AtomicUsize>() };
            counter.fetch_add(1, Ordering::Relaxed);
        }

        unsafe extern "C" fn tsfn_call(
            _env: *mut NapiEnv,
            _callback: *mut HandleSlot,
            context: *mut c_void,
            data: *mut c_void,
        ) {
            let calls = unsafe { &*context.cast::<AtomicUsize>() };
            calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(data, 0x1234_usize as *mut c_void);
        }

        unsafe extern "C" fn tsfn_finalize(
            _env: *mut NapiEnv,
            data: *mut c_void,
            _hint: *mut c_void,
        ) {
            let finalized = unsafe { &*data.cast::<AtomicUsize>() };
            finalized.fetch_add(1, Ordering::Relaxed);
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let external_finalized = AtomicUsize::new(0);
            let mut external_data = vec![5_u8, 6, 7];
            let mut external = ptr::null_mut();
            assert_eq!(
                napi_create_external_buffer(
                    env,
                    external_data.len(),
                    external_data.as_mut_ptr().cast(),
                    Some(finalize_external),
                    (&raw const external_finalized).cast_mut().cast(),
                    &raw mut external,
                ),
                NAPI_OK
            );

            let tsfn_calls = AtomicUsize::new(0);
            let tsfn_finalized = AtomicUsize::new(0);
            let mut tsfn = ptr::null_mut();
            assert_eq!(
                napi_create_threadsafe_function(
                    env,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    1,
                    (&raw const tsfn_finalized).cast_mut().cast(),
                    Some(tsfn_finalize),
                    (&raw const tsfn_calls).cast_mut().cast(),
                    Some(tsfn_call),
                    &raw mut tsfn,
                ),
                NAPI_OK
            );
            assert!(!tsfn.is_null());
            assert_eq!(
                napi_call_threadsafe_function(tsfn, 0x1234_usize as *mut c_void, 0),
                NAPI_OK
            );
            assert_eq!(tsfn_calls.load(Ordering::Relaxed), 1);
            assert_eq!(napi_unref_threadsafe_function(env, tsfn), NAPI_OK);
            assert_eq!(napi_release_threadsafe_function(tsfn, 0), NAPI_OK);
            assert_eq!(tsfn_finalized.load(Ordering::Relaxed), 1);

            state.clear();
            assert_eq!(external_finalized.load(Ordering::Relaxed), 1);
            let _ = external;
        });
    }

    #[test]
    fn addon_register_does_not_hold_state_borrow_across_reentrant_env_creation() {
        use std::cell::RefCell;
        use std::rc::Rc;

        thread_local! {
            static ACTIVE_STATE: RefCell<Option<Rc<RefCell<NativeAddonState>>>> =
                const { RefCell::new(None) };
        }

        unsafe extern "C" fn reentrant_register(
            env: *mut NapiEnv,
            exports: *mut HandleSlot,
        ) -> *mut HandleSlot {
            // Simulate re-entrant addon loading mutating `NativeAddonState` while
            // the outer `napi_register_module_v1` is still running, growing `envs`
            // multiple times to ensure `env` stays stable.
            ACTIVE_STATE.with(|slot| {
                let state = slot.borrow().as_ref().map(Rc::clone).expect("active state");
                let mut guard = state.borrow_mut();
                let ctx_ptr = unsafe { (*env).ctx };
                for _ in 0..8 {
                    let env = NapiEnv::new(ctx_ptr, "/app/reentrant.node")
                        .expect("reentrant Node-API environment");
                    guard.envs.push(Box::new(env));
                }
            });
            let mut value = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 99, &raw mut value), NAPI_OK);
            assert_eq!(
                napi_set_named_property(env, exports, c"answer".as_ptr(), value),
                NAPI_OK
            );
            exports
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let state = Rc::new(RefCell::new(NativeAddonState::default()));
            let env_ptr = state
                .borrow_mut()
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            ACTIVE_STATE.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&state)));
            let exports =
                unsafe { NativeAddonState::invoke_register(&ctx, env_ptr, reentrant_register) }
                    .expect("reentrant register");
            ACTIVE_STATE.with(|slot| *slot.borrow_mut() = None);
            let answer: i32 = exports
                .as_object()
                .expect("exports object")
                .get("answer")
                .expect("answer property");
            assert_eq!(answer, 99);
            assert_eq!(state.borrow().envs.len(), 9);
            state.borrow_mut().clear();
        });
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive Node-API bridge scenario verifies async contexts, threadsafe functions, and cleanup hooks"
    )]
    fn async_context_threadsafe_helpers_and_async_cleanup_hooks_roundtrip() {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::async_work::{
            NapiCallbackScope, napi_add_async_cleanup_hook, napi_async_destroy, napi_async_init,
            napi_close_callback_scope, napi_make_callback, napi_open_callback_scope,
            napi_remove_async_cleanup_hook,
        };
        use super::env::{NAPI_AUTO_LENGTH, NAPI_FUNCTION_EXPECTED, NAPI_OK, NapiEnv};
        use super::functions::napi_create_function;
        use super::threadsafe::{
            NapiThreadsafeCallJs, napi_acquire_threadsafe_function, napi_call_threadsafe_function,
            napi_create_threadsafe_function, napi_get_threadsafe_function_context,
            napi_ref_threadsafe_function, napi_release_threadsafe_function,
        };
        use super::values::{napi_create_int32, napi_create_string_utf8};

        unsafe extern "C" fn cleanup_hook(_handle: *mut c_void, arg: *mut c_void) {
            let counter = unsafe { &*arg.cast::<AtomicUsize>() };
            counter.fetch_add(1, Ordering::Relaxed);
        }

        unsafe extern "C" fn tsfn_call(
            _env: *mut NapiEnv,
            _callback: *mut HandleSlot,
            _context: *mut c_void,
            _data: *mut c_void,
        ) {
        }

        unsafe extern "C" fn tsfn_finalize(
            _env: *mut NapiEnv,
            data: *mut c_void,
            _hint: *mut c_void,
        ) {
            let counter = unsafe { &*data.cast::<AtomicUsize>() };
            counter.fetch_add(1, Ordering::Relaxed);
        }

        unsafe extern "C" fn callback(
            _env: *mut NapiEnv,
            _info: *mut super::env::CallbackInfo,
        ) -> *mut HandleSlot {
            ptr::null_mut()
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let mut resource_name = ptr::null_mut();
            assert_eq!(
                napi_create_string_utf8(
                    env,
                    c"test.resource".as_ptr(),
                    NAPI_AUTO_LENGTH,
                    &raw mut resource_name,
                ),
                NAPI_OK
            );
            let mut async_context = ptr::null_mut();
            assert_eq!(
                napi_async_init(env, ptr::null_mut(), resource_name, &raw mut async_context),
                NAPI_OK
            );
            let mut scope: *mut NapiCallbackScope = ptr::null_mut();
            assert_eq!(
                napi_open_callback_scope(env, ptr::null_mut(), async_context, &raw mut scope),
                NAPI_OK
            );
            assert_eq!(napi_close_callback_scope(env, scope), NAPI_OK);

            let mut callback_function = ptr::null_mut();
            assert_eq!(
                napi_create_function(
                    env,
                    c"callback".as_ptr(),
                    NAPI_AUTO_LENGTH,
                    Some(callback),
                    ptr::null_mut(),
                    &raw mut callback_function,
                ),
                NAPI_OK
            );
            let mut global = ptr::null_mut();
            assert_eq!(
                super::values::napi_get_global(env, &raw mut global),
                NAPI_OK
            );
            assert_eq!(
                napi_make_callback(
                    env,
                    async_context,
                    global,
                    callback_function,
                    0,
                    ptr::null(),
                    ptr::null_mut(),
                ),
                NAPI_OK
            );

            let mut number = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 7, &raw mut number), NAPI_OK);
            let argument = number;
            let mut result = ptr::null_mut();
            assert_eq!(
                napi_make_callback(
                    env,
                    async_context,
                    global,
                    callback_function,
                    1,
                    &raw const argument,
                    &raw mut result,
                ),
                NAPI_OK
            );
            assert!(!result.is_null());
            assert_eq!(
                napi_make_callback(
                    env,
                    ptr::null_mut(),
                    global,
                    number,
                    0,
                    ptr::null(),
                    ptr::null_mut(),
                ),
                NAPI_FUNCTION_EXPECTED
            );
            assert_eq!(napi_async_destroy(env, async_context), NAPI_OK);

            let threadsafe_finalized = AtomicUsize::new(0);
            let mut tsfn = ptr::null_mut();
            let context_value = 0x1234_usize as *mut c_void;
            let call_js: NapiThreadsafeCallJs = Some(tsfn_call);
            assert_eq!(
                napi_create_threadsafe_function(
                    env,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    1,
                    (&raw const threadsafe_finalized).cast_mut().cast(),
                    Some(tsfn_finalize),
                    context_value,
                    call_js,
                    &raw mut tsfn,
                ),
                NAPI_OK
            );
            let mut read_context = ptr::null_mut();
            assert_eq!(
                napi_get_threadsafe_function_context(tsfn, &raw mut read_context),
                NAPI_OK
            );
            assert_eq!(read_context, context_value);
            assert_eq!(napi_acquire_threadsafe_function(tsfn), NAPI_OK);
            assert_eq!(napi_ref_threadsafe_function(env, tsfn), NAPI_OK);
            assert_eq!(
                napi_call_threadsafe_function(tsfn, ptr::null_mut(), 0),
                NAPI_OK
            );
            assert_eq!(napi_release_threadsafe_function(tsfn, 0), NAPI_OK);
            assert_eq!(threadsafe_finalized.load(Ordering::Relaxed), 0);
            assert_eq!(napi_release_threadsafe_function(tsfn, 0), NAPI_OK);
            assert_eq!(threadsafe_finalized.load(Ordering::Relaxed), 1);

            let hook_calls = AtomicUsize::new(0);
            let hook_arg = (&raw const hook_calls).cast_mut().cast::<c_void>();
            let mut remove_handle = ptr::null_mut();
            assert_eq!(
                napi_add_async_cleanup_hook(
                    env,
                    Some(cleanup_hook),
                    hook_arg,
                    &raw mut remove_handle
                ),
                NAPI_OK
            );
            assert!(!remove_handle.is_null());
            let mut second_handle = ptr::null_mut();
            assert_eq!(
                napi_add_async_cleanup_hook(
                    env,
                    Some(cleanup_hook),
                    hook_arg,
                    &raw mut second_handle
                ),
                NAPI_OK
            );
            assert_eq!(napi_remove_async_cleanup_hook(remove_handle), NAPI_OK);
            state.clear();
            assert_eq!(hook_calls.load(Ordering::Relaxed), 1);
            assert_eq!(napi_remove_async_cleanup_hook(second_handle), NAPI_OK);
        });
    }

    #[test]
    fn exported_napi_symbols_match_linker_list() {
        use std::collections::BTreeSet;
        use std::fs;
        use std::path::Path;

        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut exported = BTreeSet::new();
        for entry in fs::read_dir(&directory).expect("read napi sources") {
            let path = entry.expect("directory entry").path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
                continue;
            }
            let source = fs::read_to_string(&path).expect("read napi source");
            for line in source.lines() {
                let Some(position) = line.find("extern \"C\" fn ") else {
                    continue;
                };
                let rest = &line[position + "extern \"C\" fn ".len()..];
                let name: String = rest
                    .chars()
                    .take_while(|character| character.is_ascii_alphanumeric() || *character == '_')
                    .collect();
                if name.starts_with("napi_") || name.starts_with("node_api_") {
                    exported.insert(name);
                }
            }
        }
        let list =
            fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("napi-symbols.txt"))
                .expect("read canonical Node-API symbol list");
        let listed: BTreeSet<String> = list
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        assert_eq!(exported, listed);
    }

    #[test]
    fn last_error_module_version_instance_data_and_external_memory_roundtrip() {
        use std::ffi::{CStr, c_void};
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::env::{NAPI_NUMBER_EXPECTED, NAPI_OK, NapiEnv, NapiExtendedErrorInfo};
        use super::env::{
            napi_adjust_external_memory, napi_get_instance_data, napi_get_node_version,
            napi_set_instance_data, node_api_get_module_file_name,
        };
        use super::errors::napi_get_last_error_info;
        use super::values::{napi_create_string_utf8, napi_get_undefined, napi_get_value_int32};

        unsafe extern "C" fn instance_finalize(
            _env: *mut NapiEnv,
            data: *mut c_void,
            _hint: *mut c_void,
        ) {
            let counter = unsafe { &*data.cast::<AtomicUsize>() };
            counter.fetch_add(1, Ordering::Relaxed);
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let mut filename = ptr::null();
            assert_eq!(
                node_api_get_module_file_name(env, &raw mut filename),
                NAPI_OK
            );
            assert_eq!(
                unsafe { CStr::from_ptr(filename) }
                    .to_str()
                    .expect("utf8 filename"),
                "file:///app/test.node"
            );

            let mut version = ptr::null();
            assert_eq!(napi_get_node_version(env, &raw mut version), NAPI_OK);
            let version = unsafe { &*version };
            assert_eq!((version.major, version.minor, version.patch), (26, 13, 1));
            assert_eq!(
                unsafe { CStr::from_ptr(version.release) }
                    .to_str()
                    .expect("release"),
                "node"
            );

            let mut memory = 0_i64;
            assert_eq!(
                napi_adjust_external_memory(env, 100, &raw mut memory),
                NAPI_OK
            );
            assert_eq!(memory, 100);
            assert_eq!(
                napi_adjust_external_memory(env, -40, &raw mut memory),
                NAPI_OK
            );
            assert_eq!(memory, 60);

            let finalized = AtomicUsize::new(0);
            let data = (&raw const finalized).cast_mut().cast::<c_void>();
            assert_eq!(
                napi_set_instance_data(env, data, Some(instance_finalize), ptr::null_mut(),),
                NAPI_OK
            );
            let mut read_data = ptr::null_mut();
            assert_eq!(napi_get_instance_data(env, &raw mut read_data), NAPI_OK);
            assert_eq!(read_data, data);

            let mut number_string = ptr::null_mut();
            assert_eq!(
                napi_create_string_utf8(
                    env,
                    c"not a number".as_ptr(),
                    NAPI_AUTO_LENGTH,
                    &raw mut number_string
                ),
                NAPI_OK
            );
            let mut number = 0_i32;
            assert_eq!(
                napi_get_value_int32(env, number_string, &raw mut number),
                NAPI_NUMBER_EXPECTED
            );
            let mut info_ptr: *const NapiExtendedErrorInfo = ptr::null();
            assert_eq!(napi_get_last_error_info(env, &raw mut info_ptr), NAPI_OK);
            let info = unsafe { &*info_ptr };
            assert_eq!(info.error_code, NAPI_NUMBER_EXPECTED);
            assert_eq!(
                unsafe { CStr::from_ptr(info.error_message) }
                    .to_str()
                    .expect("error message"),
                "A number was expected"
            );

            let mut value = ptr::null_mut();
            assert_eq!(napi_get_undefined(env, &raw mut value), NAPI_OK);
            assert_eq!(napi_get_last_error_info(env, &raw mut info_ptr), NAPI_OK);
            let info = unsafe { &*info_ptr };
            assert_eq!(info.error_code, NAPI_OK);
            assert!(info.error_message.is_null());

            state.clear();
            assert_eq!(finalized.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive Node-API bridge scenario verifies the family end to end"
    )]
    fn buffers_typed_arrays_dataviews_and_external_arraybuffers_roundtrip() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::buffers::{
            napi_create_arraybuffer, napi_create_buffer, napi_create_dataview,
            napi_create_external_arraybuffer, napi_create_typedarray, napi_detach_arraybuffer,
            napi_get_arraybuffer_info, napi_get_dataview_info, napi_get_typedarray_info,
            napi_is_arraybuffer, napi_is_buffer, napi_is_dataview, napi_is_detached_arraybuffer,
            napi_is_typedarray, node_api_create_buffer_from_arraybuffer,
        };
        use super::env::{NAPI_INVALID_ARG, NAPI_OK, NAPI_PENDING_EXCEPTION};
        use super::errors::napi_get_and_clear_last_exception;

        unsafe extern "C" fn finalize_counter(
            _env: *mut NapiEnv,
            _data: *mut c_void,
            hint: *mut c_void,
        ) {
            let counter = unsafe { &*hint.cast::<AtomicUsize>() };
            counter.fetch_add(1, Ordering::Relaxed);
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let mut arraybuffer = ptr::null_mut();
            let mut data = ptr::null_mut();
            assert_eq!(
                napi_create_arraybuffer(env, 8, &raw mut data, &raw mut arraybuffer),
                NAPI_OK
            );
            assert!(!data.is_null());
            let mut is_arraybuffer = false;
            assert_eq!(
                napi_is_arraybuffer(env, arraybuffer, &raw mut is_arraybuffer),
                NAPI_OK
            );
            assert!(is_arraybuffer);
            let mut read_data = ptr::null_mut();
            let mut length = 0_usize;
            assert_eq!(
                napi_get_arraybuffer_info(env, arraybuffer, &raw mut read_data, &raw mut length),
                NAPI_OK
            );
            assert_eq!(read_data, data);
            assert_eq!(length, 8);

            let mut typedarray = ptr::null_mut();
            assert_eq!(
                napi_create_typedarray(env, 4, 4, arraybuffer, 0, &raw mut typedarray),
                NAPI_OK
            );
            let mut is_typedarray = false;
            assert_eq!(
                napi_is_typedarray(env, typedarray, &raw mut is_typedarray),
                NAPI_OK
            );
            assert!(is_typedarray);
            let mut ty = 0_i32;
            let mut ta_length = 0_usize;
            let mut ta_data = ptr::null_mut();
            let mut ta_buffer = ptr::null_mut();
            let mut ta_offset = 0_usize;
            assert_eq!(
                napi_get_typedarray_info(
                    env,
                    typedarray,
                    &raw mut ty,
                    &raw mut ta_length,
                    &raw mut ta_data,
                    &raw mut ta_buffer,
                    &raw mut ta_offset,
                ),
                NAPI_OK
            );
            assert_eq!((ty, ta_length, ta_offset), (4, 4, 0));
            assert_eq!(ta_data, data);
            assert!(!ta_buffer.is_null());

            let mut dataview = ptr::null_mut();
            assert_eq!(
                napi_create_dataview(env, 4, arraybuffer, 2, &raw mut dataview),
                NAPI_OK
            );
            let mut is_dataview = false;
            assert_eq!(
                napi_is_dataview(env, dataview, &raw mut is_dataview),
                NAPI_OK
            );
            assert!(is_dataview);
            let mut view_length = 0_usize;
            let mut view_data = ptr::null_mut();
            let mut view_buffer = ptr::null_mut();
            let mut view_offset = 0_usize;
            assert_eq!(
                napi_get_dataview_info(
                    env,
                    dataview,
                    &raw mut view_length,
                    &raw mut view_data,
                    &raw mut view_buffer,
                    &raw mut view_offset,
                ),
                NAPI_OK
            );
            assert_eq!((view_length, view_offset), (4, 2));
            assert_eq!(view_data, unsafe { data.cast::<u8>().add(2).cast() });
            assert!(!view_buffer.is_null());

            let mut buffer = ptr::null_mut();
            let mut buffer_data = ptr::null_mut();
            assert_eq!(
                napi_create_buffer(env, 4, &raw mut buffer_data, &raw mut buffer),
                NAPI_OK
            );
            assert!(!buffer_data.is_null());
            let mut is_buffer = false;
            assert_eq!(
                napi_is_buffer(env, buffer, &raw mut is_buffer),
                NAPI_OK
            );
            assert!(is_buffer);
            assert_eq!(
                napi_is_buffer(env, typedarray, &raw mut is_buffer),
                NAPI_OK
            );
            assert!(!is_buffer);

            let mut view = ptr::null_mut();
            assert_eq!(
                node_api_create_buffer_from_arraybuffer(
                    env,
                    arraybuffer,
                    2,
                    4,
                    &raw mut view,
                ),
                NAPI_OK
            );
            let mut view_bytes = ptr::null_mut();
            let mut view_length = 0_usize;
            assert_eq!(
                super::buffers::napi_get_buffer_info(
                    env,
                    view,
                    &raw mut view_bytes,
                    &raw mut view_length,
                ),
                NAPI_OK
            );
            assert_eq!(view_length, 4);
            assert_eq!(
                view_bytes,
                unsafe { data.cast::<u8>().add(2).cast::<c_void>() }
            );
            let mut too_long = ptr::null_mut();
            assert_eq!(
                node_api_create_buffer_from_arraybuffer(
                    env,
                    arraybuffer,
                    6,
                    4,
                    &raw mut too_long,
                ),
                NAPI_PENDING_EXCEPTION
            );
            let mut exception = ptr::null_mut();
            assert_eq!(
                napi_get_and_clear_last_exception(env, &raw mut exception),
                NAPI_OK
            );

            let mut detached = false;
            assert_eq!(
                napi_detach_arraybuffer(env, arraybuffer),
                NAPI_OK
            );
            assert_eq!(
                napi_is_detached_arraybuffer(env, arraybuffer, &raw mut detached),
                NAPI_OK
            );
            assert!(detached);
            let mut other_detached = false;
            assert_eq!(
                napi_is_detached_arraybuffer(env, typedarray, &raw mut other_detached),
                NAPI_OK
            );
            assert!(!other_detached);
            let _ = NAPI_INVALID_ARG;

            let finalized = AtomicUsize::new(0);
            let mut external = ptr::null_mut();
            let mut external_data = vec![1_u8, 2, 3];
            assert_eq!(
                napi_create_external_arraybuffer(
                    env,
                    external_data.as_mut_ptr().cast(),
                    external_data.len(),
                    Some(finalize_counter),
                    (&raw const finalized).cast_mut().cast(),
                    &raw mut external,
                ),
                NAPI_OK
            );
            let mut external_buffer = ptr::null_mut();
            assert_eq!(
                napi_get_arraybuffer_info(
                    env,
                    external,
                    &raw mut external_buffer,
                    &raw mut length,
                ),
                NAPI_OK
            );
            assert_eq!(length, 3);
            state.clear();
            assert_eq!(finalized.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive Node-API bridge scenario verifies the family end to end"
    )]
    fn external_values_type_tags_finalizers_and_escapable_scopes_roundtrip() {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::env::{
            NAPI_ESCAPE_CALLED_TWICE, NAPI_EXTERNAL, NAPI_INVALID_ARG, NAPI_OBJECT_EXPECTED,
            NAPI_OK, NapiEnv, NapiTypeTag,
        };
        use super::env::{
            napi_close_escapable_handle_scope, napi_escape_handle, napi_open_escapable_handle_scope,
        };
        use super::external::{
            napi_add_finalizer, napi_check_object_type_tag, napi_create_external,
            napi_get_value_external, napi_type_tag_object,
        };
        use super::objects::{napi_create_object, napi_get_named_property};
        use super::values::{napi_create_int32, napi_get_value_int32, napi_typeof};

        unsafe extern "C" fn finalize_counter(
            _env: *mut NapiEnv,
            _data: *mut c_void,
            hint: *mut c_void,
        ) {
            let counter = unsafe { &*hint.cast::<AtomicUsize>() };
            counter.fetch_add(1, Ordering::Relaxed);
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let finalized = AtomicUsize::new(0);
            let pointer = (&raw const finalized).cast_mut().cast::<c_void>();
            let mut external = ptr::null_mut();
            assert_eq!(
                napi_create_external(
                    env,
                    pointer,
                    Some(finalize_counter),
                    pointer,
                    &raw mut external,
                ),
                NAPI_OK
            );
            let mut ty = 0_i32;
            assert_eq!(napi_typeof(env, external, &raw mut ty), NAPI_OK);
            assert_eq!(ty, NAPI_EXTERNAL);
            let mut read = ptr::null_mut();
            assert_eq!(
                napi_get_value_external(env, external, &raw mut read),
                NAPI_OK
            );
            assert_eq!(read, pointer);
            let mut object = ptr::null_mut();
            assert_eq!(napi_create_object(env, &raw mut object), NAPI_OK);
            assert_eq!(
                napi_get_value_external(env, object, &raw mut read),
                NAPI_INVALID_ARG
            );

            let tag = NapiTypeTag {
                lower: 0x1122_3344_5566_7788,
                upper: 0x99aa_bbcc_ddee_ff00,
            };
            assert_eq!(napi_type_tag_object(env, object, &raw const tag), NAPI_OK);
            assert_eq!(
                napi_type_tag_object(env, object, &raw const tag),
                NAPI_INVALID_ARG
            );
            let mut matches = false;
            assert_eq!(
                napi_check_object_type_tag(env, object, &raw const tag, &raw mut matches),
                NAPI_OK
            );
            assert!(matches);
            let other = NapiTypeTag { lower: 1, upper: 2 };
            assert_eq!(
                napi_check_object_type_tag(env, object, &raw const other, &raw mut matches),
                NAPI_OK
            );
            assert!(!matches);
            let mut int = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 1, &raw mut int), NAPI_OK);
            assert_eq!(
                napi_check_object_type_tag(env, int, &raw const tag, &raw mut matches),
                NAPI_OBJECT_EXPECTED
            );

            let first = AtomicUsize::new(0);
            let second = AtomicUsize::new(0);
            let first_ptr = (&raw const first).cast_mut().cast::<c_void>();
            let second_ptr = (&raw const second).cast_mut().cast::<c_void>();
            assert_eq!(
                napi_add_finalizer(
                    env,
                    object,
                    first_ptr,
                    Some(finalize_counter),
                    first_ptr,
                    ptr::null_mut(),
                ),
                NAPI_OK
            );
            assert_eq!(
                napi_add_finalizer(
                    env,
                    object,
                    second_ptr,
                    Some(finalize_counter),
                    second_ptr,
                    ptr::null_mut(),
                ),
                NAPI_OK
            );

            let object_value: rquickjs::Value<'_> =
                ctx.eval("({ answer: 42 })").expect("object eval");
            let object_handle = unsafe { (*env).make_handle_dup(object_value.as_raw()) };
            let mut scope = ptr::null_mut();
            assert_eq!(
                napi_open_escapable_handle_scope(env, &raw mut scope),
                NAPI_OK
            );
            let mut escaped = ptr::null_mut();
            assert_eq!(
                napi_escape_handle(env, scope, object_handle, &raw mut escaped),
                NAPI_OK
            );
            let mut again = ptr::null_mut();
            assert_eq!(
                napi_escape_handle(env, scope, object_handle, &raw mut again),
                NAPI_ESCAPE_CALLED_TWICE
            );
            assert_eq!(napi_close_escapable_handle_scope(env, scope), NAPI_OK);
            let mut answer = ptr::null_mut();
            assert_eq!(
                napi_get_named_property(env, escaped, c"answer".as_ptr(), &raw mut answer),
                NAPI_OK
            );
            let mut number = 0_i32;
            assert_eq!(napi_get_value_int32(env, answer, &raw mut number), NAPI_OK);
            assert_eq!(number, 42);

            state.clear();
            assert_eq!(finalized.load(Ordering::Relaxed), 1);
            assert_eq!(first.load(Ordering::Relaxed), 1);
            assert_eq!(second.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    fn external_finalizer_can_release_reference_to_itself_during_teardown() {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

        use super::env::{
            NAPI_OK, NapiEnv, RefSlot, napi_close_handle_scope, napi_open_handle_scope,
        };
        use super::external::napi_create_external;
        use super::wrap::{napi_create_reference, napi_delete_reference};

        struct FinalizerData {
            reference: *mut RefSlot,
            calls: AtomicUsize,
            status: AtomicI32,
        }

        unsafe extern "C" fn finalize_self_reference(
            env: *mut NapiEnv,
            data: *mut c_void,
            _hint: *mut c_void,
        ) {
            let data = unsafe { &*data.cast::<FinalizerData>() };
            data.calls.fetch_add(1, Ordering::Relaxed);
            let status = napi_delete_reference(env, data.reference);
            data.status.store(status, Ordering::Relaxed);
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            let data = Box::into_raw(Box::new(FinalizerData {
                reference: ptr::null_mut(),
                calls: AtomicUsize::new(0),
                status: AtomicI32::new(-1),
            }));
            let mut scope = ptr::null_mut();
            assert_eq!(napi_open_handle_scope(env, &raw mut scope), NAPI_OK);
            let mut external = ptr::null_mut();
            assert_eq!(
                napi_create_external(
                    env,
                    data.cast(),
                    Some(finalize_self_reference),
                    ptr::null_mut(),
                    &raw mut external,
                ),
                NAPI_OK
            );
            let mut reference = ptr::null_mut();
            assert_eq!(
                napi_create_reference(env, external, 1, &raw mut reference),
                NAPI_OK
            );
            unsafe {
                (*data).reference = reference;
            }
            // Drop the creation handle so the reference is the only owner of the
            // external value when teardown runs its finalizer.
            assert_eq!(napi_close_handle_scope(env, scope), NAPI_OK);

            state.clear();
            let data = unsafe { Box::from_raw(data) };
            assert_eq!(data.status.load(Ordering::Relaxed), NAPI_OK);
            assert_eq!(data.calls.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one cohesive Node-API bridge scenario verifies the family end to end"
    )]
    fn bigint_date_symbol_utf16_and_property_names_roundtrip() {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use super::async_work::{napi_create_promise, napi_is_promise};
        use super::env::{NAPI_AUTO_LENGTH, NAPI_BIGINT_EXPECTED, NAPI_OK, NapiEnv};
        use super::functions::napi_instanceof;
        use super::objects::{
            napi_get_all_property_names, napi_get_array_length, napi_get_element,
            napi_object_freeze, napi_object_seal,
        };
        use super::values::{
            napi_create_bigint_int64, napi_create_bigint_uint64, napi_create_bigint_words,
            napi_create_date, napi_create_string_utf8, napi_create_symbol, napi_get_date_value,
            napi_get_value_bigint_int64, napi_get_value_bigint_uint64, napi_get_value_bigint_words,
            napi_get_value_string_utf16, napi_is_date, napi_strict_equals,
            node_api_create_external_string_utf16, node_api_symbol_for,
        };

        unsafe extern "C" fn finalize_counter(
            _env: *mut NapiEnv,
            _data: *mut c_void,
            hint: *mut c_void,
        ) {
            let counter = unsafe { &*hint.cast::<AtomicUsize>() };
            counter.fetch_add(1, Ordering::Relaxed);
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            let text = "H\u{e9}\u{1f600}";
            let mut string = ptr::null_mut();
            assert_eq!(
                napi_create_string_utf8(
                    env,
                    text.as_ptr().cast(),
                    text.len(),
                    &raw mut string,
                ),
                NAPI_OK
            );
            let mut units = [0_u16; 8];
            let mut unit_count = 0_usize;
            assert_eq!(
                napi_get_value_string_utf16(
                    env,
                    string,
                    units.as_mut_ptr(),
                    units.len(),
                    &raw mut unit_count,
                ),
                NAPI_OK
            );
            assert_eq!(unit_count, 4);
            assert_eq!(&units[..4], &[0x48, 0xe9, 0xd83d, 0xde00]);
            let mut query = 0_usize;
            assert_eq!(
                napi_get_value_string_utf16(
                    env,
                    string,
                    ptr::null_mut(),
                    0,
                    &raw mut query,
                ),
                NAPI_OK
            );
            assert_eq!(query, 4);

            let mut date = ptr::null_mut();
            assert_eq!(
                napi_create_date(env, 12345.0, &raw mut date),
                NAPI_OK
            );
            let mut is_date = false;
            assert_eq!(napi_is_date(env, date, &raw mut is_date), NAPI_OK);
            assert!(is_date);
            let mut time = 0_f64;
            assert_eq!(napi_get_date_value(env, date, &raw mut time), NAPI_OK);
            assert_eq!(time, 12345.0);

            let mut bigint = ptr::null_mut();
            assert_eq!(
                napi_create_bigint_int64(env, -42, &raw mut bigint),
                NAPI_OK
            );
            let mut signed = 0_i64;
            let mut lossless = false;
            assert_eq!(
                napi_get_value_bigint_int64(
                    env,
                    bigint,
                    &raw mut signed,
                    &raw mut lossless,
                ),
                NAPI_OK
            );
            assert_eq!(signed, -42);
            assert!(lossless);
            assert_eq!(
                napi_create_bigint_uint64(env, u64::MAX, &raw mut bigint),
                NAPI_OK
            );
            let mut unsigned = 0_u64;
            assert_eq!(
                napi_get_value_bigint_uint64(
                    env,
                    bigint,
                    &raw mut unsigned,
                    &raw mut lossless,
                ),
                NAPI_OK
            );
            assert_eq!(unsigned, u64::MAX);
            assert!(lossless);
            assert_eq!(
                napi_get_value_bigint_int64(
                    env,
                    bigint,
                    &raw mut signed,
                    &raw mut lossless,
                ),
                NAPI_OK
            );
            assert_eq!(signed, -1);
            assert!(!lossless);

            let words = [0x1122_3344_5566_7788_u64, 0x99aa_bbcc_ddee_ff00_u64];
            assert_eq!(
                napi_create_bigint_words(
                    env,
                    1,
                    words.len(),
                    words.as_ptr(),
                    &raw mut bigint,
                ),
                NAPI_OK
            );
            let mut count = 2_usize;
            let mut output = [0_u64; 2];
            let mut sign = 0_i32;
            assert_eq!(
                napi_get_value_bigint_words(
                    env,
                    bigint,
                    &raw mut sign,
                    &raw mut count,
                    output.as_mut_ptr(),
                ),
                NAPI_OK
            );
            assert_eq!(sign, 1);
            assert_eq!(count, 2);
            assert_eq!(output, words);
            let mut query_count = 0_usize;
            assert_eq!(
                napi_get_value_bigint_words(
                    env,
                    bigint,
                    ptr::null_mut(),
                    &raw mut query_count,
                    ptr::null_mut(),
                ),
                NAPI_OK
            );
            assert_eq!(query_count, 2);
            let mut number = ptr::null_mut();
            assert_eq!(
                napi_create_bigint_int64(env, 1, &raw mut number),
                NAPI_OK
            );
            assert_eq!(
                napi_get_value_bigint_uint64(env, string, &raw mut unsigned, &raw mut lossless),
                NAPI_BIGINT_EXPECTED
            );
            let _ = number;

            let mut symbol = ptr::null_mut();
            assert_eq!(napi_create_symbol(env, ptr::null_mut(), &raw mut symbol), NAPI_OK);
            let mut other_symbol = ptr::null_mut();
            assert_eq!(
                node_api_symbol_for(env, c"key".as_ptr(), 3, &raw mut other_symbol),
                NAPI_OK
            );
            let mut same_symbol = ptr::null_mut();
            assert_eq!(
                node_api_symbol_for(env, c"key".as_ptr(), 3, &raw mut same_symbol),
                NAPI_OK
            );
            let mut equal = false;
            assert_eq!(
                napi_strict_equals(env, other_symbol, same_symbol, &raw mut equal),
                NAPI_OK
            );
            assert!(equal);
            assert_eq!(
                napi_strict_equals(env, symbol, other_symbol, &raw mut equal),
                NAPI_OK
            );
            assert!(!equal);

            let mut promise = ptr::null_mut();
            let mut deferred = ptr::null_mut();
            assert_eq!(
                napi_create_promise(env, &raw mut deferred, &raw mut promise),
                NAPI_OK
            );
            let mut is_promise = false;
            assert_eq!(
                napi_is_promise(env, promise, &raw mut is_promise),
                NAPI_OK
            );
            assert!(is_promise);
            assert_eq!(
                napi_is_promise(env, date, &raw mut is_promise),
                NAPI_OK
            );
            assert!(!is_promise);

            let finalized = AtomicUsize::new(0);
            let hint = (&raw const finalized).cast_mut().cast::<c_void>();
            let mut external_string = ptr::null_mut();
            let mut copied = false;
            let mut utf16 = [0x48_u16, 0x69, 0];
            assert_eq!(
                node_api_create_external_string_utf16(
                    env,
                    utf16.as_mut_ptr(),
                    NAPI_AUTO_LENGTH,
                    Some(finalize_counter),
                    hint,
                    &raw mut external_string,
                    &raw mut copied,
                ),
                NAPI_OK
            );
            assert!(copied);
            assert_eq!(finalized.load(Ordering::Relaxed), 1);

            let frozen: rquickjs::Value<'_> = ctx.eval("({ a: 1 })").expect("object");
            let frozen_handle = unsafe { (*env).make_handle_dup(frozen.as_raw()) };
            assert_eq!(napi_object_freeze(env, frozen_handle), NAPI_OK);
            assert_eq!(napi_object_seal(env, frozen_handle), NAPI_OK);
            let constructor: rquickjs::Value<'_> =
                ctx.eval("(function Foo() {})").expect("constructor");
            let constructor_handle = unsafe { (*env).make_handle_dup(constructor.as_raw()) };
            assert_eq!(
                napi_instanceof(env, frozen_handle, constructor_handle, &raw mut equal),
                NAPI_OK
            );
            assert!(!equal);

            let object_value: rquickjs::Value<'_> = ctx
                .eval("(() => { const o = { a: 1 }; Object.defineProperty(o, 'b', { value: 2, enumerable: false }); return o; })()")
                .expect("object with properties");
            let property_object = unsafe { (*env).make_handle_dup(object_value.as_raw()) };
            let mut names = ptr::null_mut();
            assert_eq!(
                napi_get_all_property_names(env, property_object, 1, 0, 1, &raw mut names),
                NAPI_OK
            );
            let mut names_length = 0_u32;
            assert_eq!(
                napi_get_array_length(env, names, &raw mut names_length),
                NAPI_OK
            );
            assert_eq!(names_length, 2);
            let mut first = ptr::null_mut();
            assert_eq!(
                napi_get_element(env, names, 0, &raw mut first),
                NAPI_OK
            );
            let mut first_len = 0_usize;
            let mut first_buf = [0_u8; 8];
            assert_eq!(
                super::values::napi_get_value_string_utf8(
                    env,
                    first,
                    first_buf.as_mut_ptr().cast(),
                    first_buf.len(),
                    &raw mut first_len,
                ),
                NAPI_OK
            );
            assert_eq!(&first_buf[..first_len], b"a");

            state.clear();
        });
    }

    #[cfg(unix)]
    #[test]
    fn unix_addon_staging_is_private_and_cleaned_up() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::sync::atomic::AtomicU32;

        static NEXT: AtomicU32 = AtomicU32::new(0);
        let parent = std::env::temp_dir().join(format!(
            "thinpack-napi-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&parent).expect("create test parent");

        let staged = NativeAddonState::stage_library_in(&parent, b"addon-bytes")
            .expect("stage native addon");
        let directory = staged.path.parent().expect("staged addon parent");
        let directory_metadata =
            std::fs::symlink_metadata(directory).expect("staged directory metadata");
        assert!(directory_metadata.is_dir());
        assert_eq!(directory_metadata.permissions().mode() & 0o777, 0o700);
        let file_metadata = std::fs::symlink_metadata(&staged.path).expect("staged file metadata");
        assert!(file_metadata.is_file());
        assert_eq!(file_metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            std::fs::read(&staged.path).expect("read staged addon"),
            b"addon-bytes"
        );

        let path = staged.path.clone();
        let directory = directory.to_path_buf();
        drop(staged);
        assert!(!path.exists());
        assert!(!directory.exists());
        std::fs::remove_dir(&parent).expect("remove test parent");
    }

    #[test]
    fn legacy_module_register_captures_module_and_invokes_register_function() {
        use std::ffi::c_void;

        use super::{
            NapiModule, legacy_register_function, napi_module_register, take_pending_napi_module,
        };

        unsafe extern "C" fn legacy_register_callback(
            env: *mut NapiEnv,
            exports: *mut HandleSlot,
        ) -> *mut HandleSlot {
            let mut value = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 42, &raw mut value), NAPI_OK);
            assert_eq!(
                napi_set_named_property(env, exports, c"legacy".as_ptr(), value),
                NAPI_OK
            );
            exports
        }

        let mut module = NapiModule {
            nm_version: 1,
            nm_flags: 0,
            nm_filename: c"/app/legacy.node".as_ptr(),
            nm_register_func: Some(legacy_register_callback),
            nm_modname: c"legacy".as_ptr(),
            nm_priv: ptr::null_mut(),
            reserved: [ptr::null_mut(); 4],
        };
        // SAFETY: `module` is a valid `napi_module` for the duration of the call.
        napi_module_register(&raw mut module);
        let pending = take_pending_napi_module().expect("pending legacy module");
        assert!(take_pending_napi_module().is_none());
        assert_eq!(pending.nm_version, 1);
        assert_eq!(pending.nm_flags, 0);
        assert_eq!(pending.nm_filename, c"/app/legacy.node".as_ptr());
        assert_eq!(pending.nm_modname, c"legacy".as_ptr());
        assert_eq!(pending.nm_priv, ptr::null_mut::<c_void>());
        let (_, register) =
            legacy_register_function(pending).expect("legacy module has a register function");

        // A null module or one without an entry point is rejected rather than
        // leaving a stale pending registration behind.
        // SAFETY: `napi_module_register` accepts a null module pointer.
        napi_module_register(ptr::null_mut());
        assert!(take_pending_napi_module().is_none());
        let mut missing_entry = NapiModule {
            nm_register_func: None,
            ..module
        };
        // SAFETY: `missing_entry` is a valid `napi_module` for the call.
        napi_module_register(&raw mut missing_entry);
        let missing_entry = take_pending_napi_module().expect("pending module without entry");
        assert_eq!(
            legacy_register_function(missing_entry).expect_err("missing entry point"),
            "Module has no declared entry point."
        );

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/legacy.node")
                .expect("Node-API environment");
            let exports = unsafe { NativeAddonState::invoke_register(&ctx, env, register) }
                .expect("legacy register function");
            let legacy: i32 = exports
                .as_object()
                .expect("exports object")
                .get("legacy")
                .expect("legacy property");
            assert_eq!(legacy, 42);
            state.clear();
        });
    }

    #[test]
    fn instance_data_finalizer_can_delete_reference_during_teardown() {
        use std::ffi::c_void;
        use std::sync::atomic::{AtomicI32, Ordering};

        use super::env::{NAPI_OK, NapiEnv, RefSlot, napi_set_instance_data};
        use super::wrap::{napi_create_reference, napi_delete_reference};

        struct FinalizerData {
            reference: *mut RefSlot,
            status: AtomicI32,
        }

        unsafe extern "C" fn finalize_reference(
            env: *mut NapiEnv,
            data: *mut c_void,
            _hint: *mut c_void,
        ) {
            let data = unsafe { &*data.cast::<FinalizerData>() };
            let status = napi_delete_reference(env, data.reference);
            data.status.store(status, Ordering::Relaxed);
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            let mut value = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 7, &raw mut value), NAPI_OK);
            let mut reference = ptr::null_mut();
            assert_eq!(
                napi_create_reference(env, value, 1, &raw mut reference),
                NAPI_OK
            );
            let data = Box::into_raw(Box::new(FinalizerData {
                reference,
                status: AtomicI32::new(-1),
            }));
            assert_eq!(
                napi_set_instance_data(
                    env,
                    data.cast(),
                    Some(finalize_reference),
                    ptr::null_mut(),
                ),
                NAPI_OK
            );
            state.clear();
            let data = unsafe { Box::from_raw(data) };
            assert_eq!(data.status.load(Ordering::Relaxed), NAPI_OK);
        });
    }

    #[test]
    fn failed_load_clears_pending_registration_and_retains_nothing() {
        use super::{NapiModule, napi_module_register, take_pending_napi_module};

        unsafe extern "C" fn legacy_register_callback(
            _env: *mut NapiEnv,
            exports: *mut HandleSlot,
        ) -> *mut HandleSlot {
            exports
        }

        let mut module = NapiModule {
            nm_version: 1,
            nm_flags: 0,
            nm_filename: c"/app/bad.node".as_ptr(),
            nm_register_func: Some(legacy_register_callback),
            nm_modname: c"bad".as_ptr(),
            nm_priv: ptr::null_mut(),
            reserved: [ptr::null_mut(); 4],
        };
        // SAFETY: `module` is a valid `napi_module` for the duration of the call.
        napi_module_register(&raw mut module);

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let state = std::cell::RefCell::new(NativeAddonState::default());
            let error = NativeAddonState::open_and_prepare(
                &state,
                &ctx,
                "/app/bad.node",
                b"not a shared object",
            );
            assert!(error.is_err());
            assert!(take_pending_napi_module().is_none());
            let state = state.borrow();
            assert!(state.envs.is_empty());
            assert!(state.modules.is_empty());
            assert!(state.libraries.is_empty());
            assert!(state.temp_files.is_empty());
        });
        assert!(take_pending_napi_module().is_none());
    }

    #[test]
    fn handle_arena_keeps_pointers_stable_and_tracks_escaped_lifetimes() {
        use super::env::{
            NAPI_OK, napi_close_escapable_handle_scope, napi_close_handle_scope,
            napi_escape_handle, napi_open_escapable_handle_scope, napi_open_handle_scope,
        };
        use super::external::napi_create_external;

        unsafe extern "C" fn finalize_counter(
            _env: *mut NapiEnv,
            data: *mut c_void,
            _hint: *mut c_void,
        ) {
            let counter = unsafe { &*data.cast::<AtomicUsize>() };
            counter.fetch_add(1, Ordering::Relaxed);
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");

            // Allocate across multiple 64-slot chunks and confirm every pointer and
            // slot value stays intact after chunk growth.
            let mut handles = Vec::with_capacity(150);
            for i in 0_i32..150 {
                let mut handle = ptr::null_mut();
                assert_eq!(napi_create_int32(env, i, &raw mut handle), NAPI_OK);
                handles.push(handle);
            }
            for (i, &handle) in handles.iter().enumerate() {
                let mut value = -1_i32;
                assert_eq!(napi_get_value_int32(env, handle, &raw mut value), NAPI_OK);
                assert_eq!(value, i32::try_from(i).expect("index fits i32"));
            }

            // Inner escape survives inner scope pop and is freed when its enclosing
            // scope pops; an escape from the outermost scope survives until destroy.
            let inner_finalized = AtomicUsize::new(0);
            let outer_finalized = AtomicUsize::new(0);
            let mut outer_scope = ptr::null_mut();
            assert_eq!(
                napi_open_escapable_handle_scope(env, &raw mut outer_scope),
                NAPI_OK
            );

            let mut inner_scope = ptr::null_mut();
            assert_eq!(
                napi_open_escapable_handle_scope(env, &raw mut inner_scope),
                NAPI_OK
            );
            let mut inner_ext = ptr::null_mut();
            assert_eq!(
                napi_create_external(
                    env,
                    (&raw const inner_finalized).cast_mut().cast(),
                    Some(finalize_counter),
                    ptr::null_mut(),
                    &raw mut inner_ext,
                ),
                NAPI_OK
            );
            let mut escaped_inner = ptr::null_mut();
            assert_eq!(
                napi_escape_handle(env, inner_scope, inner_ext, &raw mut escaped_inner),
                NAPI_OK
            );
            assert_eq!(napi_close_escapable_handle_scope(env, inner_scope), NAPI_OK);
            assert_eq!(inner_finalized.load(Ordering::Relaxed), 0);

            // Escaping directly in the outer scope after popping the inner scope
            // appends a lower owner_depth entry behind the higher one; popping the
            // outer scope must still free the inner escaped handle while keeping the
            // outer escaped handle alive until teardown.
            let mut outer_ext = ptr::null_mut();
            assert_eq!(
                napi_create_external(
                    env,
                    (&raw const outer_finalized).cast_mut().cast(),
                    Some(finalize_counter),
                    ptr::null_mut(),
                    &raw mut outer_ext,
                ),
                NAPI_OK
            );
            let mut escaped_outer = ptr::null_mut();
            assert_eq!(
                napi_escape_handle(env, outer_scope, outer_ext, &raw mut escaped_outer),
                NAPI_OK
            );
            assert_eq!(napi_close_escapable_handle_scope(env, outer_scope), NAPI_OK);
            assert_eq!(inner_finalized.load(Ordering::Relaxed), 1);
            assert_eq!(outer_finalized.load(Ordering::Relaxed), 0);

            // Verify ordinary scope open/close reuses arena slots without leaking.
            let len_before = unsafe { (*env).state.borrow().handles.len() };
            let mut tmp_scope = ptr::null_mut();
            assert_eq!(napi_open_handle_scope(env, &raw mut tmp_scope), NAPI_OK);
            let mut tmp = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 7, &raw mut tmp), NAPI_OK);
            assert_eq!(napi_close_handle_scope(env, tmp_scope), NAPI_OK);
            assert_eq!(unsafe { (*env).state.borrow().handles.len() }, len_before);

            state.clear();
            assert_eq!(outer_finalized.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    fn parse_bigint_words_fast_path_and_fallback_match_exact_values() {
        use super::env::OwnedValue;
        use super::values::parse_bigint_words;

        let cases: &[(&[u64], i32, &str)] = &[
            (&[], 0, "0"),
            (&[], 1, "0"),
            (&[0, 0], 1, "0"),
            (&[u64::MAX], 0, "18446744073709551615"),
            (&[1], 1, "-1"),
            (&[i64::MAX.cast_unsigned()], 1, "-9223372036854775807"),
            (&[1_u64 << 63], 1, "-9223372036854775808"),
            (&[(1_u64 << 63) + 1], 1, "-9223372036854775809"),
            (
                &[0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00],
                0,
                "204258382862869200743700091125539174280",
            ),
            (
                &[0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00],
                1,
                "-204258382862869200743700091125539174280",
            ),
        ];

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env_ptr = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            let env = unsafe { &*env_ptr };
            for &(words, sign_bit, expected) in cases {
                let raw = parse_bigint_words(env, words, sign_bit).expect("parse bigint words");
                let value = OwnedValue::new(env, raw);
                let expected_raw = unsafe {
                    rquickjs::qjs::JS_Eval(
                        env.ctx,
                        format!("{expected}n\0").as_ptr().cast(),
                        u64::try_from(expected.len() + 1).expect("length fits u64"),
                        c"<expected>".as_ptr(),
                        i32::try_from(rquickjs::qjs::JS_EVAL_TYPE_GLOBAL).unwrap_or(0),
                    )
                };
                let expected_val = OwnedValue::new(env, expected_raw);
                assert!(
                    unsafe {
                        rquickjs::qjs::JS_IsStrictEqual(env.ctx, value.raw(), expected_val.raw())
                    },
                    "words={words:?} sign_bit={sign_bit} expected={expected}"
                );
            }
            state.clear();
        });
    }

    #[test]
    fn create_object_with_properties_roundtrip() {
        use super::objects::node_api_create_object_with_properties;
        use super::values::node_api_symbol_for;

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            let mut global = ptr::null_mut();
            assert_eq!(napi_get_global(env, &raw mut global), NAPI_OK);

            let proto_val: rquickjs::Value<'_> = ctx
                .eval("({ setterHit: false, set a(v) { this.setterHit = true; } })")
                .expect("prototype object");
            let proto = unsafe { (*env).make_handle_dup(proto_val.as_raw()) };

            let mut key_a = ptr::null_mut();
            assert_eq!(
                napi_create_string_utf8(env, c"a".as_ptr(), NAPI_AUTO_LENGTH, &raw mut key_a),
                NAPI_OK
            );
            let mut key_sym = ptr::null_mut();
            assert_eq!(
                node_api_symbol_for(env, c"sym".as_ptr(), 3, &raw mut key_sym),
                NAPI_OK
            );
            let mut val_a = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 42, &raw mut val_a), NAPI_OK);
            let mut val_sym = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 99, &raw mut val_sym), NAPI_OK);

            let names = [key_a, key_sym];
            let values = [val_a, val_sym];
            let mut obj = ptr::null_mut();
            assert_eq!(
                node_api_create_object_with_properties(
                    env,
                    proto,
                    names.as_ptr(),
                    values.as_ptr(),
                    names.len(),
                    &raw mut obj,
                ),
                NAPI_OK
            );
            assert_eq!(
                napi_set_named_property(env, global, c"obj".as_ptr(), obj),
                NAPI_OK
            );
            assert_eq!(
                napi_set_named_property(env, global, c"proto".as_ptr(), proto),
                NAPI_OK
            );
            let check: bool = ctx
                .eval(
                    "Object.getPrototypeOf(obj) === proto && \
                     obj.a === 42 && \
                     obj[Symbol.for('sym')] === 99 && \
                     obj.setterHit === false && \
                     Object.getOwnPropertyDescriptor(obj, 'a').writable === true && \
                     Object.getOwnPropertyDescriptor(obj, 'a').enumerable === true && \
                     Object.getOwnPropertyDescriptor(obj, 'a').configurable === true",
                )
                .expect("verify object properties");
            assert!(check);

            state.clear();
        });
    }

    #[test]
    fn create_object_with_properties_null_proto_and_validation() {
        use super::env::NAPI_OBJECT_EXPECTED;
        use super::objects::{napi_get_prototype, node_api_create_object_with_properties};
        use super::values::napi_get_null;

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            let mut global = ptr::null_mut();
            assert_eq!(napi_get_global(env, &raw mut global), NAPI_OK);

            let mut null_proto_obj = ptr::null_mut();
            assert_eq!(
                node_api_create_object_with_properties(
                    env,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    &raw mut null_proto_obj,
                ),
                NAPI_OK
            );
            let mut out_proto = ptr::null_mut();
            assert_eq!(
                napi_get_prototype(env, null_proto_obj, &raw mut out_proto),
                NAPI_OK
            );
            assert_eq!(
                napi_set_named_property(env, global, c"nullObj".as_ptr(), null_proto_obj),
                NAPI_OK
            );
            assert!(
                ctx.eval::<bool, _>("Object.getPrototypeOf(nullObj) === null")
                    .expect("null proto check")
            );

            let mut js_null = ptr::null_mut();
            assert_eq!(napi_get_null(env, &raw mut js_null), NAPI_OK);
            let mut js_null_proto_obj = ptr::null_mut();
            assert_eq!(
                node_api_create_object_with_properties(
                    env,
                    js_null,
                    ptr::null(),
                    ptr::null(),
                    0,
                    &raw mut js_null_proto_obj,
                ),
                NAPI_OK
            );
            assert_eq!(
                napi_set_named_property(env, global, c"jsNullObj".as_ptr(), js_null_proto_obj),
                NAPI_OK
            );
            assert!(
                ctx.eval::<bool, _>("Object.getPrototypeOf(jsNullObj) === null")
                    .expect("JS null proto check")
            );

            let mut num = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 1, &raw mut num), NAPI_OK);
            assert_eq!(
                node_api_create_object_with_properties(
                    env,
                    num,
                    ptr::null(),
                    ptr::null(),
                    0,
                    &raw mut out_proto,
                ),
                NAPI_OBJECT_EXPECTED
            );
            let values = [num];
            assert_eq!(
                node_api_create_object_with_properties(
                    env,
                    null_proto_obj,
                    ptr::null(),
                    values.as_ptr(),
                    1,
                    &raw mut out_proto,
                ),
                NAPI_INVALID_ARG
            );

            state.clear();
        });
    }

    #[test]
    fn set_prototype_roundtrip() {
        use super::env::{NAPI_OBJECT_EXPECTED, NAPI_PENDING_EXCEPTION};
        use super::objects::{node_api_create_object_with_properties, node_api_set_prototype};
        use super::values::napi_get_null;

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            let mut global = ptr::null_mut();
            assert_eq!(napi_get_global(env, &raw mut global), NAPI_OK);

            let mut target = ptr::null_mut();
            assert_eq!(
                node_api_create_object_with_properties(
                    env,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    &raw mut target,
                ),
                NAPI_OK
            );
            let mut proto = ptr::null_mut();
            assert_eq!(napi_create_object(env, &raw mut proto), NAPI_OK);
            let mut js_null = ptr::null_mut();
            assert_eq!(napi_get_null(env, &raw mut js_null), NAPI_OK);
            let mut num = ptr::null_mut();
            assert_eq!(napi_create_int32(env, 7, &raw mut num), NAPI_OK);
            assert_eq!(
                napi_set_named_property(env, global, c"target".as_ptr(), target),
                NAPI_OK
            );
            assert_eq!(
                napi_set_named_property(env, global, c"proto".as_ptr(), proto),
                NAPI_OK
            );

            assert_eq!(node_api_set_prototype(env, target, proto), NAPI_OK);
            assert!(
                ctx.eval::<bool, _>("Object.getPrototypeOf(target) === proto")
                    .expect("updated proto")
            );
            assert_eq!(node_api_set_prototype(env, target, js_null), NAPI_OK);
            assert!(
                ctx.eval::<bool, _>("Object.getPrototypeOf(target) === null")
                    .expect("cleared proto")
            );
            assert_eq!(
                node_api_set_prototype(env, num, proto),
                NAPI_OBJECT_EXPECTED
            );
            assert_eq!(
                node_api_set_prototype(env, target, num),
                NAPI_OBJECT_EXPECTED
            );
            assert_eq!(
                node_api_set_prototype(env, target, ptr::null_mut()),
                NAPI_INVALID_ARG
            );
            // Creating a prototype cycle throws a JS TypeError.
            assert_eq!(node_api_set_prototype(env, target, proto), NAPI_OK);
            assert_eq!(
                node_api_set_prototype(env, proto, target),
                NAPI_PENDING_EXCEPTION
            );

            state.clear();
        });
    }

    #[test]
    fn post_finalizer_runs_on_next_job_turn_and_drains_once_on_teardown() {
        use std::cell::RefCell;

        use super::external::node_api_post_finalizer;

        struct Trace {
            events: RefCell<Vec<usize>>,
            reenter: bool,
        }

        unsafe extern "C" fn record_finalizer(
            env: *mut NapiEnv,
            data: *mut c_void,
            hint: *mut c_void,
        ) {
            let trace = unsafe { &*data.cast::<Trace>() };
            let id = hint as usize;
            trace.events.borrow_mut().push(id);
            if trace.reenter && id == 1 {
                assert_eq!(
                    node_api_post_finalizer(
                        env,
                        Some(record_finalizer),
                        data,
                        ptr::without_provenance_mut(3),
                    ),
                    NAPI_OK
                );
            }
        }

        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        let trace = Trace {
            events: RefCell::new(Vec::new()),
            reenter: true,
        };
        let trace_ptr = (&raw const trace).cast_mut().cast::<c_void>();
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state
                .create_env(&ctx, "/app/test.node")
                .expect("Node-API environment");
            assert_eq!(
                node_api_post_finalizer(env, None, ptr::null_mut(), ptr::null_mut()),
                NAPI_INVALID_ARG
            );
            assert_eq!(
                node_api_post_finalizer(
                    env,
                    Some(record_finalizer),
                    trace_ptr,
                    ptr::without_provenance_mut(1),
                ),
                NAPI_OK
            );
            assert_eq!(
                node_api_post_finalizer(
                    env,
                    Some(record_finalizer),
                    trace_ptr,
                    ptr::without_provenance_mut(2),
                ),
                NAPI_OK
            );
            // Must not run synchronously.
            assert!(trace.events.borrow().is_empty());

            let rt = unsafe { rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
            while unsafe { rquickjs::qjs::JS_IsJobPending(rt) } {
                let mut job_ctx = ptr::null_mut();
                assert_eq!(
                    unsafe { rquickjs::qjs::JS_ExecutePendingJob(rt, &raw mut job_ctx) },
                    1
                );
            }
            assert_eq!(*trace.events.borrow(), vec![1, 2, 3]);

            // Queue another finalizer and destroy the env before executing jobs.
            assert_eq!(
                node_api_post_finalizer(
                    env,
                    Some(record_finalizer),
                    trace_ptr,
                    ptr::without_provenance_mut(4),
                ),
                NAPI_OK
            );
            assert_eq!(*trace.events.borrow(), vec![1, 2, 3]);
            state.clear();
            assert_eq!(*trace.events.borrow(), vec![1, 2, 3, 4]);

            // Executing the leftover QuickJS job must be a safe no-op.
            while unsafe { rquickjs::qjs::JS_IsJobPending(rt) } {
                let mut job_ctx = ptr::null_mut();
                assert_eq!(
                    unsafe { rquickjs::qjs::JS_ExecutePendingJob(rt, &raw mut job_ctx) },
                    1
                );
            }
            assert_eq!(*trace.events.borrow(), vec![1, 2, 3, 4]);
        });
    }
}
