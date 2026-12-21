#![expect(
    clippy::undocumented_unsafe_blocks,
    reason = "this module is the Node-API C ABI bridge; every QuickJS call operates on checked live env and handle pointers described in the module overview"
)]

//! Node-API host bridge for dynamically loaded native addons.
//!
//! Native addons are shared libraries that export `napi_register_module_v1`
//! and resolve `napi_*` entry points from the host executable. This module
//! exports the subset of Node-API used by the runtime's supported addons and
//! maps it onto the active `QuickJS` context. The addon bytes come from the
//! runtime file system (host or packed payload), so a packed executable can
//! load a native addon embedded in its payload without an external `.node`
//! file. No WAMR or native-library auto-discovery is involved.

use std::cell::RefCell;
use std::fmt;
use std::io::Write as _;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::ptr;

use libloading::Library;
use rquickjs::{Ctx, Exception, Value, qjs};

mod async_work;
mod buffers;
mod env;
mod errors;
mod functions;
mod objects;
mod threadsafe;
mod values;
mod wrap;

use self::env::{HandleSlot, NapiEnv};

/// Process-local state for Node-API addons loaded by one engine runtime.
#[derive(Default)]
pub(crate) struct NativeAddonState {
    #[expect(
        clippy::vec_box,
        reason = "N-API env pointers passed to addons must remain stable across growth"
    )]
    envs: Vec<Box<NapiEnv>>,
    libraries: Vec<Library>,
    temp_files: Vec<PathBuf>,
}

impl fmt::Debug for NativeAddonState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeAddonState")
            .field("envs", &self.envs.len())
            .field("libraries", &self.libraries.len())
            .field("temp_files", &self.temp_files.len())
            .finish()
    }
}

type RegisterFn = unsafe extern "C" fn(*mut NapiEnv, *mut HandleSlot) -> *mut HandleSlot;

#[cfg(unix)]
fn random_suffix() -> Result<String, getrandom::Error> {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    let mut suffix = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        suffix.push(char::from(HEX[usize::from(byte >> 4)]));
        suffix.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(suffix)
}

#[cfg(unix)]
struct StagedAddon {
    path: PathBuf,
    directory: PathBuf,
}

#[cfg(unix)]
impl Drop for StagedAddon {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_dir(&self.directory);
    }
}

impl NativeAddonState {
    pub(crate) fn clear(&mut self) {
        for env in self.envs.drain(..) {
            env.destroy();
        }
        // Keep the shared objects mapped until every addon environment has run
        // its cleanup hooks and finalizers.
        self.libraries.clear();
        for path in self.temp_files.drain(..) {
            let _ = std::fs::remove_file(path);
        }
    }

    #[cfg(not(unix))]
    fn next_temp_path() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};

        static NEXT_TEMP: AtomicU32 = AtomicU32::new(1);
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "thinpack-napi-{}-{serial}.node",
            std::process::id()
        ))
    }

    pub(crate) fn load<'js>(
        state: &RefCell<Self>,
        ctx: &Ctx<'js>,
        filename: &str,
        bytes: &[u8],
    ) -> rquickjs::Result<Value<'js>> {
        let failed = |message: String| -> rquickjs::Error {
            Exception::throw_message(ctx, &format!("{filename}: {message}"))
        };
        let (library, temp_path) = Self::open_library(bytes).map_err(failed)?;
        let register_result = unsafe {
            library
                .get::<RegisterFn>(b"napi_register_module_v1\0")
                .map(|symbol| *symbol)
        };
        let register = match register_result {
            Ok(register) => register,
            Err(error) => {
                drop(library);
                if let Some(path) = temp_path {
                    let _ = std::fs::remove_file(path);
                }
                return Err(failed(format!("not a Node-API addon: {error}")));
            }
        };
        let env_ptr = Self::prepare_env(state, ctx, library, temp_path)?;
        // `RefCell<NativeAddonState>` is NOT borrowed during addon registration so
        // an addon's `napi_register_module_v1` may re-entrantly load another addon.
        Self::invoke_register(ctx, env_ptr, register)
    }

    fn prepare_env(
        state: &RefCell<Self>,
        ctx: &Ctx<'_>,
        library: Library,
        temp_path: Option<PathBuf>,
    ) -> rquickjs::Result<*mut NapiEnv> {
        let mut guard = state.borrow_mut();
        let env_ptr = match guard.create_env(ctx) {
            Ok(env_ptr) => env_ptr,
            Err(error) => {
                drop(guard);
                drop(library);
                if let Some(path) = temp_path {
                    let _ = std::fs::remove_file(path);
                }
                return Err(error);
            }
        };
        // Retain the shared library before running addon initialization so any wraps,
        // finalizers, or cleanup hooks installed before a throw stay backed by mapped
        // code until `clear()` runs teardown.
        if let Some(path) = temp_path {
            guard.temp_files.push(path);
        }
        guard.libraries.push(library);
        Ok(env_ptr)
    }

    fn invoke_register<'js>(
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
            env.pop_scope();
            unsafe {
                qjs::JS_Throw(ctx_ptr, exception);
            }
            return Err(rquickjs::Error::Exception);
        }
        let exports = env.make_handle(exports_value);
        let result = unsafe { register(env_ptr, exports) };
        if let Some(exception) = env.take_pending_exception() {
            env.pop_scope();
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
        env.pop_scope();
        // SAFETY: `owned` is a value owned by this context and stays alive until
        // wrapped in a `Value` tied to the same `ctx` lifetime.
        let value = unsafe { Value::from_raw(ctx.clone(), owned) };
        Ok(value)
    }

    #[cfg(unix)]
    fn stage_unix_library_in(parent: &Path, bytes: &[u8]) -> Result<StagedAddon, String> {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};

        for _ in 0..16 {
            let suffix =
                random_suffix().map_err(|error| format!("cannot stage native addon: {error}"))?;
            let directory = parent.join(format!("thinpack-napi-{suffix}"));
            match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("cannot stage native addon: {error}")),
            }
            let path = directory.join("addon.node");
            let mut file = match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) => {
                    let _ = std::fs::remove_dir(&directory);
                    return Err(format!("cannot stage native addon: {error}"));
                }
            };
            let staged = StagedAddon { path, directory };
            if let Err(error) = file
                .set_permissions(std::fs::Permissions::from_mode(0o600))
                .and_then(|()| file.write_all(bytes))
            {
                return Err(format!("cannot write native addon: {error}"));
            }
            drop(file);
            return Ok(staged);
        }
        Err("cannot stage native addon: exhausted temporary directory names".to_owned())
    }

    #[cfg(unix)]
    fn open_library(bytes: &[u8]) -> Result<(Library, Option<PathBuf>), String> {
        let staged = Self::stage_unix_library_in(&std::env::temp_dir(), bytes)?;
        // SAFETY: the file contains the caller-provided addon bytes and lives in
        // a private temporary directory owned by this process.
        let library = unsafe { Library::new(&staged.path) }
            .map_err(|error| format!("cannot load native addon: {error}"))?;
        drop(staged);
        Ok((library, None))
    }

    #[cfg(not(unix))]
    fn open_library(bytes: &[u8]) -> Result<(Library, Option<PathBuf>), String> {
        let (path, mut file) = loop {
            let path = Self::next_temp_path();
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            match options.open(&path) {
                Ok(file) => break (path, file),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(format!("cannot stage native addon: {error}")),
            }
        };
        if let Err(error) = file.write_all(bytes) {
            drop(file);
            let _ = std::fs::remove_file(&path);
            return Err(format!("cannot write native addon: {error}"));
        }
        drop(file);
        // SAFETY: the file contains the caller-provided addon bytes and the
        // path is a fresh temporary file owned by this runtime.
        let library = match unsafe { Library::new(&path) } {
            Ok(library) => library,
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(format!("cannot load native addon: {error}"));
            }
        };
        Ok((library, Some(path)))
    }

    fn create_env(&mut self, ctx: &Ctx<'_>) -> rquickjs::Result<*mut NapiEnv> {
        let ctx_ptr = ctx.as_raw().as_ptr();
        let symbol = unsafe { qjs::JS_NewSymbol(ctx_ptr, c"thinpack.napi.wrap".as_ptr(), false) };
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(symbol) } == qjs::JS_TAG_EXCEPTION {
            return Err(rquickjs::Error::Exception);
        }
        let atom = unsafe { qjs::JS_ValueToAtom(ctx_ptr, symbol) };
        if atom == 0 {
            unsafe {
                qjs::JS_FreeValue(ctx_ptr, symbol);
            }
            return Err(rquickjs::Error::Exception);
        }
        self.envs
            .push(Box::new(NapiEnv::new(ctx_ptr, symbol, atom)));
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
    use super::functions::{napi_create_function, napi_get_cb_info};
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
            let env = state.create_env(&ctx).expect("Node-API environment");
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
    fn remove_env_cleanup_hook_matches_function_pointer_and_argument() {
        let runtime = rquickjs::Runtime::new().expect("QuickJS runtime");
        let context = rquickjs::Context::full(&runtime).expect("QuickJS context");
        let counter = AtomicUsize::new(0);
        let arg = (&raw const counter).cast_mut().cast::<c_void>();
        context.with(|ctx| {
            let mut state = NativeAddonState::default();
            let env = state.create_env(&ctx).expect("Node-API environment");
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
            let env = state.create_env(&ctx).expect("Node-API environment");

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
            let env = state.create_env(&ctx).expect("Node-API environment");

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
            let env = state.create_env(&ctx).expect("Node-API environment");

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
            let env = state.create_env(&ctx).expect("Node-API environment");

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
            let env = state.create_env(&ctx).expect("Node-API environment");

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

        use rquickjs::qjs;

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
                    let symbol = unsafe {
                        qjs::JS_NewSymbol(ctx_ptr, c"thinpack.napi.wrap".as_ptr(), false)
                    };
                    let atom = unsafe { qjs::JS_ValueToAtom(ctx_ptr, symbol) };
                    guard
                        .envs
                        .push(Box::new(NapiEnv::new(ctx_ptr, symbol, atom)));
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
                .create_env(&ctx)
                .expect("Node-API environment");
            ACTIVE_STATE.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&state)));
            let exports = NativeAddonState::invoke_register(&ctx, env_ptr, reentrant_register)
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

        let staged = NativeAddonState::stage_unix_library_in(&parent, b"addon-bytes")
            .expect("stage native addon");
        let directory_metadata =
            std::fs::symlink_metadata(&staged.directory).expect("staged directory metadata");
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
        let directory = staged.directory.clone();
        drop(staged);
        assert!(!path.exists());
        assert!(!directory.exists());
        std::fs::remove_dir(&parent).expect("remove test parent");
    }
}
