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
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::fmt;
use std::io::Write as _;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

use libloading::Library;
use rquickjs::{Ctx, Exception, Value, qjs};

const NAPI_OK: i32 = 0;
const NAPI_INVALID_ARG: i32 = 1;
const NAPI_OBJECT_EXPECTED: i32 = 2;
const NAPI_STRING_EXPECTED: i32 = 3;
const NAPI_FUNCTION_EXPECTED: i32 = 5;
const NAPI_NUMBER_EXPECTED: i32 = 6;
const NAPI_BOOLEAN_EXPECTED: i32 = 7;
const NAPI_ARRAY_EXPECTED: i32 = 8;
const NAPI_GENERIC_FAILURE: i32 = 9;
const NAPI_PENDING_EXCEPTION: i32 = 10;

const NAPI_UNDEFINED: i32 = 0;
const NAPI_NULL: i32 = 1;
const NAPI_BOOLEAN: i32 = 2;
const NAPI_NUMBER: i32 = 3;
const NAPI_STRING: i32 = 4;
const NAPI_SYMBOL: i32 = 5;
const NAPI_OBJECT: i32 = 6;
const NAPI_FUNCTION: i32 = 7;
const NAPI_BIGINT: i32 = 9;

const NAPI_WRITABLE: u32 = 1 << 0;
const NAPI_ENUMERABLE: u32 = 1 << 1;
const NAPI_CONFIGURABLE: u32 = 1 << 2;
const NAPI_STATIC: u32 = 1 << 10;

const NAPI_AUTO_LENGTH: usize = usize::MAX;

const PROP_CONFIGURABLE: c_int = 1;
const PROP_WRITABLE: c_int = 2;
const PROP_ENUMERABLE: c_int = 4;

type NapiFinalize = Option<unsafe extern "C" fn(*mut NapiEnv, *mut c_void, *mut c_void)>;
type NapiCleanupHook = Option<unsafe extern "C" fn(*mut c_void)>;
type NapiAsyncExecute = Option<unsafe extern "C" fn(*mut NapiEnv, *mut c_void)>;
type NapiAsyncComplete = Option<unsafe extern "C" fn(*mut NapiEnv, c_int, *mut c_void)>;

static NEXT_ENV_ID: AtomicU32 = AtomicU32::new(1);
static NEXT_FUNCTION_ID: AtomicU32 = AtomicU32::new(1);

thread_local! {
    static ENV_REGISTRY: RefCell<HashMap<u32, *mut NapiEnv>> = RefCell::new(HashMap::new());
    static FUNCTION_REGISTRY: RefCell<HashMap<u32, FunctionEntry>> = RefCell::new(HashMap::new());
}

#[derive(Clone, Copy)]
struct FunctionEntry {
    env: *mut NapiEnv,
    callback: Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>,
    data: *mut c_void,
    is_constructor: bool,
    function_ptr: usize,
    function_value: Option<qjs::JSValue>,
}

pub(crate) struct HandleSlot {
    value: qjs::JSValue,
}

pub(crate) struct RefSlot {
    value: qjs::JSValue,
    refcount: u32,
}

pub(crate) struct Deferred {
    resolve: qjs::JSValue,
    reject: qjs::JSValue,
}

pub(crate) struct AsyncWork {
    execute: NapiAsyncExecute,
    complete: NapiAsyncComplete,
    _resource: Option<qjs::JSValue>,
    _name: Option<qjs::JSValue>,
    data: *mut c_void,
}

struct WrapEntry {
    native: *mut c_void,
    finalize: NapiFinalize,
    hint: *mut c_void,
}

#[derive(Default)]
struct EnvState {
    handles: Vec<*mut HandleSlot>,
    scope_marks: Vec<usize>,
    pending_exception: Option<qjs::JSValue>,
    wraps: HashMap<i32, WrapEntry>,
    next_wrap_id: i32,
    references: HashMap<usize, Box<RefSlot>>,
    deferreds: HashMap<usize, Box<Deferred>>,
    async_works: HashMap<usize, Box<AsyncWork>>,
    cleanup_hooks: Vec<(NapiCleanupHook, *mut c_void)>,
    function_ids: Vec<u32>,
}

pub(crate) struct NapiEnv {
    id: u32,
    ctx: *mut qjs::JSContext,
    state: RefCell<EnvState>,
    wrap_symbol: qjs::JSValue,
    wrap_atom: qjs::JSAtom,
}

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

    pub(crate) fn next_temp_path() -> PathBuf {
        static NEXT_TEMP: AtomicU32 = AtomicU32::new(1);
        let serial = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "thinpack-napi-{}-{serial}.node",
            std::process::id()
        ))
    }

    pub(crate) fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        filename: &str,
        bytes: &[u8],
    ) -> rquickjs::Result<Value<'js>> {
        let failed = |message: String| -> rquickjs::Error {
            Exception::throw_message(ctx, &format!("{filename}: {message}"))
        };
        let (library, temp_path) = Self::open_library(filename, bytes).map_err(failed)?;
        if let Some(path) = temp_path {
            self.temp_files.push(path);
        }
        let register: unsafe extern "C" fn(*mut NapiEnv, *mut HandleSlot) -> *mut HandleSlot = unsafe {
            *library
                .get::<unsafe extern "C" fn(*mut NapiEnv, *mut HandleSlot) -> *mut HandleSlot>(
                    b"napi_register_module_v1\0",
                )
                .map_err(|error| failed(format!("not a Node-API addon: {error}")))?
        };
        let env_ptr = self.create_env(ctx)?;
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
        self.libraries.push(library);
        Ok(value)
    }

    fn open_library(_filename: &str, bytes: &[u8]) -> Result<(Library, Option<PathBuf>), String> {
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
        file.write_all(bytes)
            .map_err(|error| format!("cannot write native addon: {error}"))?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700));
        }
        // SAFETY: the file contains the caller-provided addon bytes and the
        // path is a fresh temporary file owned by this runtime.
        let library = unsafe { Library::new(&path) }
            .map_err(|error| format!("cannot load native addon: {error}"))?;
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&path);
            Ok((library, None))
        }
        #[cfg(not(unix))]
        {
            Ok((library, Some(path)))
        }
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
        let id = NEXT_ENV_ID.fetch_add(1, Ordering::Relaxed);
        let env = Box::new(NapiEnv {
            id,
            ctx: ctx_ptr,
            state: RefCell::new(EnvState::default()),
            wrap_symbol: symbol,
            wrap_atom: atom,
        });
        let pointer = Box::into_raw(env);
        ENV_REGISTRY.with(|registry| {
            registry.borrow_mut().insert(id, pointer);
        });
        self.envs.push(unsafe { Box::from_raw(pointer) });
        Ok(pointer)
    }
}

impl NapiEnv {
    const fn ptr(&self) -> *mut Self {
        let pointer: *const Self = self;
        pointer.cast_mut()
    }

    fn push_scope(&self) {
        let mut state = self.state.borrow_mut();
        let mark = state.handles.len();
        state.scope_marks.push(mark);
    }

    fn pop_scope(&self) {
        let dropped = {
            let mut state = self.state.borrow_mut();
            let Some(mark) = state.scope_marks.pop() else {
                return;
            };
            state.handles.split_off(mark)
        };
        for handle in dropped {
            let value = unsafe { (*handle).value };
            unsafe {
                qjs::JS_FreeValue(self.ctx, value);
                drop(Box::from_raw(handle));
            }
        }
    }

    fn make_handle(&self, value: qjs::JSValue) -> *mut HandleSlot {
        let handle = Box::into_raw(Box::new(HandleSlot { value }));
        self.state.borrow_mut().handles.push(handle);
        handle
    }

    fn make_handle_dup(&self, value: qjs::JSValue) -> *mut HandleSlot {
        let duplicate = unsafe { qjs::JS_DupValue(self.ctx, value) };
        self.make_handle(duplicate)
    }

    fn value(handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
        if handle.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        // SAFETY: non-null `napi_value` values are allocated by `make_handle`.
        Ok(unsafe { (*handle).value })
    }

    fn result_handle(&self, result: *mut *mut HandleSlot, value: qjs::JSValue) -> Result<(), i32> {
        if result.is_null() {
            unsafe {
                qjs::JS_FreeValue(self.ctx, value);
            }
            return Err(NAPI_INVALID_ARG);
        }
        unsafe {
            *result = self.make_handle(value);
        }
        Ok(())
    }

    fn capture_exception(&self) -> i32 {
        let exception = unsafe { qjs::JS_GetException(self.ctx) };
        self.set_pending_exception(exception);
        NAPI_PENDING_EXCEPTION
    }

    fn set_pending_exception(&self, exception: qjs::JSValue) {
        let old = self.state.borrow_mut().pending_exception.replace(exception);
        if let Some(old) = old {
            unsafe {
                qjs::JS_FreeValue(self.ctx, old);
            }
        }
    }

    fn take_pending_exception(&self) -> Option<qjs::JSValue> {
        self.state.borrow_mut().pending_exception.take()
    }

    fn check_rc(&self, rc: c_int) -> Result<(), i32> {
        if rc < 0 {
            Err(self.capture_exception())
        } else {
            Ok(())
        }
    }

    fn check_owned(&self, value: qjs::JSValue) -> Result<qjs::JSValue, i32> {
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
            Err(self.capture_exception())
        } else {
            Ok(value)
        }
    }

    fn destroy(&self) {
        let hooks = std::mem::take(&mut self.state.borrow_mut().cleanup_hooks);
        for (hook, arg) in hooks.into_iter().rev() {
            if let Some(hook) = hook {
                // SAFETY: cleanup hooks were registered by the loaded addon and
                // run while its environment is still alive, matching Node.
                unsafe { hook(arg) };
            }
        }
        let wraps = self
            .state
            .borrow_mut()
            .wraps
            .drain()
            .map(|(_, wrap)| wrap)
            .collect::<Vec<_>>();
        let env_ptr = self.ptr();
        for wrap in wraps {
            if let Some(finalize) = wrap.finalize {
                // SAFETY: the addon registered this finalizer for its native
                // object; the environment is still live and teardown is the
                // Node-API finalization point.
                unsafe { finalize(env_ptr, wrap.native, wrap.hint) };
            }
        }
        let references = self
            .state
            .borrow_mut()
            .references
            .drain()
            .collect::<Vec<_>>();
        for (_, reference) in references {
            unsafe {
                qjs::JS_FreeValue(self.ctx, reference.value);
            }
        }
        let deferreds = self
            .state
            .borrow_mut()
            .deferreds
            .drain()
            .collect::<Vec<_>>();
        for (_, deferred) in deferreds {
            unsafe {
                qjs::JS_FreeValue(self.ctx, deferred.resolve);
                qjs::JS_FreeValue(self.ctx, deferred.reject);
            }
        }
        let async_works = self
            .state
            .borrow_mut()
            .async_works
            .drain()
            .collect::<Vec<_>>();
        drop(async_works);
        let handles = std::mem::take(&mut self.state.borrow_mut().handles);
        for handle in handles {
            let value = unsafe { (*handle).value };
            unsafe {
                qjs::JS_FreeValue(self.ctx, value);
                drop(Box::from_raw(handle));
            }
        }
        if let Some(exception) = self.state.borrow_mut().pending_exception.take() {
            unsafe {
                qjs::JS_FreeValue(self.ctx, exception);
            }
        }
        unsafe {
            qjs::JS_FreeValue(self.ctx, self.wrap_symbol);
        }
        let function_ids = std::mem::take(&mut self.state.borrow_mut().function_ids);
        FUNCTION_REGISTRY.with(|registry| {
            let mut registry = registry.borrow_mut();
            for id in function_ids {
                if let Some(entry) = registry.remove(&id)
                    && let Some(value) = entry.function_value
                {
                    unsafe {
                        qjs::JS_FreeValue(self.ctx, value);
                    }
                }
            }
        });
        ENV_REGISTRY.with(|registry| {
            registry.borrow_mut().remove(&self.id);
        });
    }
}

fn make_function(
    env: &NapiEnv,
    callback: Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>,
    data: *mut c_void,
    name: Option<&[u8]>,
    is_constructor: bool,
) -> Result<qjs::JSValue, i32> {
    let callback = callback.ok_or(NAPI_INVALID_ARG)?;
    let id = NEXT_FUNCTION_ID.fetch_add(1, Ordering::Relaxed);
    let mut entry = FunctionEntry {
        env: env.ptr(),
        callback: Some(callback),
        data,
        is_constructor,
        function_ptr: 0,
        function_value: None,
    };
    let c_name = name
        .filter(|bytes| !bytes.is_empty())
        .map(CString::new)
        .transpose()
        .map_err(|_| NAPI_INVALID_ARG)?;
    let mut data_value = qjs::JS_MKVAL(qjs::JS_TAG_INT, id.cast_signed());
    let value = unsafe {
        qjs::JS_NewCFunctionData2(
            env.ctx,
            Some(js_trampoline_data),
            c_name.as_ref().map_or(ptr::null(), |name| name.as_ptr()),
            0,
            0,
            1,
            &raw mut data_value,
        )
    };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
        return Err(env.capture_exception());
    }
    if is_constructor {
        unsafe {
            qjs::JS_SetConstructorBit(env.ctx, value, true);
        }
        entry.function_ptr = unsafe { qjs::JS_VALUE_GET_PTR(value) } as usize;
        entry.function_value = Some(unsafe { qjs::JS_DupValue(env.ctx, value) });
    }
    FUNCTION_REGISTRY.with(|registry| {
        registry.borrow_mut().insert(id, entry);
    });
    env.state.borrow_mut().function_ids.push(id);
    Ok(value)
}

unsafe extern "C" fn js_trampoline_data(
    ctx: *mut qjs::JSContext,
    this_val: qjs::JSValue,
    argc: c_int,
    arguments: *mut qjs::JSValue,
    _magic: c_int,
    func_data: *mut qjs::JSValue,
) -> qjs::JSValue {
    if func_data.is_null() {
        return qjs::JS_UNDEFINED;
    }
    // SAFETY: QuickJS passes the function data array created by `make_function`.
    let raw_id = unsafe { qjs::JS_VALUE_GET_INT(*func_data) };
    let Ok(id) = u32::try_from(raw_id) else {
        return qjs::JS_UNDEFINED;
    };
    let Some(entry) = FUNCTION_REGISTRY.with(|registry| registry.borrow().get(&id).copied()) else {
        return qjs::JS_UNDEFINED;
    };
    if entry.env.is_null() {
        return qjs::JS_UNDEFINED;
    }
    // SAFETY: the environment pointer stays valid while the engine runtime owns
    // the loaded addon; the runtime's drop clears the registry first.
    let env = unsafe { &*entry.env };
    let constructing = entry.is_constructor && unsafe { qjs::JS_IsFunction(ctx, this_val) };
    let mut owned_this = None;
    let actual_this = if constructing {
        let proto = unsafe { qjs::JS_GetPropertyStr(ctx, this_val, c"prototype".as_ptr()) };
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(proto) } == qjs::JS_TAG_EXCEPTION {
            return qjs::JS_EXCEPTION;
        }
        let object = unsafe { qjs::JS_NewObjectProto(ctx, proto) };
        unsafe {
            qjs::JS_FreeValue(ctx, proto);
        }
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(object) } == qjs::JS_TAG_EXCEPTION {
            return qjs::JS_EXCEPTION;
        }
        owned_this = Some(object);
        object
    } else {
        this_val
    };
    env.push_scope();
    let mut info = CallbackInfo {
        this_val: actual_this,
        argc: usize::try_from(argc).unwrap_or(0),
        argv: arguments,
        data: entry.data,
        new_target: constructing.then_some(this_val),
    };
    let result_handle = entry.callback.map_or(ptr::null_mut(), |callback| {
        // SAFETY: the addon's callback has the Node-API ABI and receives a
        // live callback-info record for the duration of this call.
        unsafe { callback(entry.env, &raw mut info) }
    });
    let result = if result_handle.is_null() {
        None
    } else {
        // SAFETY: the callback returns handles allocated in the current scope.
        unsafe { (*result_handle).value }.into()
    };
    let result = result.map(|value| unsafe { qjs::JS_DupValue(ctx, value) });
    let pending = env.take_pending_exception();
    env.pop_scope();
    if let Some(exception) = pending {
        if let Some(result) = result {
            unsafe {
                qjs::JS_FreeValue(ctx, result);
            }
        }
        if let Some(owned) = owned_this {
            unsafe {
                qjs::JS_FreeValue(ctx, owned);
            }
        }
        unsafe {
            qjs::JS_Throw(ctx, exception);
        }
        return qjs::JS_EXCEPTION;
    }
    if constructing {
        if let Some(result) = result
            && unsafe { qjs::JS_VALUE_GET_TAG(result) } == qjs::JS_TAG_OBJECT
        {
            if let Some(owned) = owned_this {
                unsafe {
                    qjs::JS_FreeValue(ctx, owned);
                }
            }
            return result;
        }
        if let Some(result) = result {
            unsafe {
                qjs::JS_FreeValue(ctx, result);
            }
        }
        return owned_this.unwrap_or(qjs::JS_UNDEFINED);
    }
    result.unwrap_or(qjs::JS_UNDEFINED)
}

pub(crate) struct CallbackInfo {
    this_val: qjs::JSValue,
    argc: usize,
    argv: *mut qjs::JSValue,
    data: *mut c_void,
    new_target: Option<qjs::JSValue>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NapiPropertyDescriptor {
    utf8name: *const c_char,
    name: *mut HandleSlot,
    method: Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>,
    getter: Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>,
    setter: Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>,
    value: *mut HandleSlot,
    attributes: u32,
    data: *mut c_void,
}

fn property_atom(env: &NapiEnv, descriptor: &NapiPropertyDescriptor) -> Result<qjs::JSAtom, i32> {
    if !descriptor.utf8name.is_null() {
        let atom = unsafe { qjs::JS_NewAtom(env.ctx, descriptor.utf8name) };
        if atom == 0 {
            return Err(env.capture_exception());
        }
        return Ok(atom);
    }
    if !descriptor.name.is_null() {
        let key = NapiEnv::value(descriptor.name)?;
        let atom = unsafe { qjs::JS_ValueToAtom(env.ctx, key) };
        if atom == 0 {
            return Err(env.capture_exception());
        }
        return Ok(atom);
    }
    Err(NAPI_INVALID_ARG)
}

const fn attribute_flags(attributes: u32) -> c_int {
    let mut flags = 0;
    if attributes & NAPI_WRITABLE != 0 {
        flags |= PROP_WRITABLE;
    }
    if attributes & NAPI_ENUMERABLE != 0 {
        flags |= PROP_ENUMERABLE;
    }
    if attributes & NAPI_CONFIGURABLE != 0 {
        flags |= PROP_CONFIGURABLE;
    }
    flags
}

fn define_property(
    env: &NapiEnv,
    target: qjs::JSValue,
    descriptor: &NapiPropertyDescriptor,
) -> Result<(), i32> {
    let atom = property_atom(env, descriptor)?;
    let flags = attribute_flags(descriptor.attributes);
    let rc = if descriptor.getter.is_some() || descriptor.setter.is_some() {
        let getter = if let Some(getter) = descriptor.getter {
            make_function(env, Some(getter), descriptor.data, None, false)?
        } else {
            qjs::JS_UNDEFINED
        };
        let setter = if let Some(setter) = descriptor.setter {
            match make_function(env, Some(setter), descriptor.data, None, false) {
                Ok(setter) => setter,
                Err(status) => {
                    unsafe {
                        qjs::JS_FreeValue(env.ctx, getter);
                    }
                    unsafe {
                        qjs::JS_FreeAtom(env.ctx, atom);
                    }
                    return Err(status);
                }
            }
        } else {
            qjs::JS_UNDEFINED
        };
        // SAFETY: `JS_DefinePropertyGetSet` consumes the getter and setter.
        unsafe { qjs::JS_DefinePropertyGetSet(env.ctx, target, atom, getter, setter, flags) }
    } else if let Some(method) = descriptor.method {
        let function = make_function(env, Some(method), descriptor.data, None, false)?;
        // SAFETY: `JS_DefinePropertyValue` consumes the function value.
        unsafe { qjs::JS_DefinePropertyValue(env.ctx, target, atom, function, flags) }
    } else {
        let value = if descriptor.value.is_null() {
            qjs::JS_UNDEFINED
        } else {
            let raw = NapiEnv::value(descriptor.value)?;
            unsafe { qjs::JS_DupValue(env.ctx, raw) }
        };
        // SAFETY: `JS_DefinePropertyValue` consumes the duplicated value.
        unsafe { qjs::JS_DefinePropertyValue(env.ctx, target, atom, value, flags) }
    };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        Err(env.capture_exception())
    } else {
        Ok(())
    }
}

fn env_from_pointer(env: *mut NapiEnv) -> Option<&'static NapiEnv> {
    if env.is_null() {
        return None;
    }
    // SAFETY: callers hold a live `napi_env` pointer for the duration of the
    // call; the boxed environment is not moved or dropped while registered.
    Some(unsafe { &*env })
}

const fn descriptor_slice<'a>(
    properties: *const NapiPropertyDescriptor,
    count: usize,
) -> Result<&'a [NapiPropertyDescriptor], i32> {
    if count == 0 {
        return Ok(&[]);
    }
    if properties.is_null() {
        return Err(NAPI_INVALID_ARG);
    }
    // SAFETY: the addon passes `count` initialized descriptors during the call.
    Ok(unsafe { std::slice::from_raw_parts(properties, count) })
}

fn qjs_len(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

fn usize_len(length: u64) -> usize {
    usize::try_from(length).unwrap_or(usize::MAX)
}

const fn c_bytes<'a>(pointer: *const c_char, length: usize) -> Result<&'a [u8], i32> {
    if pointer.is_null() {
        if length == 0 || length == NAPI_AUTO_LENGTH {
            return Ok(&[]);
        }
        return Err(NAPI_INVALID_ARG);
    }
    let length = if length == NAPI_AUTO_LENGTH {
        // SAFETY: Node-API requires a NUL-terminated string for AUTO_LENGTH.
        unsafe { CStr::from_ptr(pointer) }.to_bytes().len()
    } else {
        length
    };
    // SAFETY: the addon guarantees `pointer` is readable for `length` bytes.
    Ok(unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) })
}

fn value_type(env: &NapiEnv, value: qjs::JSValue) -> i32 {
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    match tag {
        qjs::JS_TAG_NULL => NAPI_NULL,
        qjs::JS_TAG_BOOL => NAPI_BOOLEAN,
        qjs::JS_TAG_INT | qjs::JS_TAG_FLOAT64 => NAPI_NUMBER,
        qjs::JS_TAG_STRING | qjs::JS_TAG_STRING_ROPE => NAPI_STRING,
        qjs::JS_TAG_SYMBOL => NAPI_SYMBOL,
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => NAPI_BIGINT,
        qjs::JS_TAG_OBJECT => {
            if unsafe { qjs::JS_IsFunction(env.ctx, value) } {
                NAPI_FUNCTION
            } else {
                NAPI_OBJECT
            }
        }
        _ => NAPI_UNDEFINED,
    }
}

fn require_object(_env: &NapiEnv, handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
    let value = NapiEnv::value(handle)?;
    if unsafe { qjs::JS_VALUE_GET_TAG(value) } != qjs::JS_TAG_OBJECT {
        return Err(NAPI_OBJECT_EXPECTED);
    }
    Ok(value)
}

fn require_string(_env: &NapiEnv, handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
    let value = NapiEnv::value(handle)?;
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag != qjs::JS_TAG_STRING && tag != qjs::JS_TAG_STRING_ROPE {
        return Err(NAPI_STRING_EXPECTED);
    }
    Ok(value)
}

fn create_error_with_message(
    env: &NapiEnv,
    code: Option<qjs::JSValue>,
    message: qjs::JSValue,
) -> Result<qjs::JSValue, i32> {
    let error = unsafe { qjs::JS_NewError(env.ctx) };
    let error = env.check_owned(error)?;
    let message = unsafe { qjs::JS_DupValue(env.ctx, message) };
    let rc = unsafe { qjs::JS_SetPropertyStr(env.ctx, error, c"message".as_ptr(), message) };
    env.check_rc(rc)?;
    if let Some(code) = code {
        let duplicate = unsafe { qjs::JS_DupValue(env.ctx, code) };
        let rc = unsafe { qjs::JS_SetPropertyStr(env.ctx, error, c"code".as_ptr(), duplicate) };
        if rc < 0 {
            unsafe {
                qjs::JS_FreeValue(env.ctx, error);
            }
            return Err(env.capture_exception());
        }
    }
    Ok(error)
}

fn throw_error_internal(env: &NapiEnv, kind: &str, code: Option<&[u8]>, message: &[u8]) -> i32 {
    let code = code.map(|bytes| unsafe {
        qjs::JS_NewStringLen(env.ctx, bytes.as_ptr().cast(), qjs_len(bytes.len()))
    });
    if let Some(code) = code
        && unsafe { qjs::JS_VALUE_GET_NORM_TAG(code) } == qjs::JS_TAG_EXCEPTION
    {
        let exception = unsafe { qjs::JS_GetException(env.ctx) };
        env.set_pending_exception(exception);
        return NAPI_PENDING_EXCEPTION;
    }
    let message =
        unsafe { qjs::JS_NewStringLen(env.ctx, message.as_ptr().cast(), qjs_len(message.len())) };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(message) } == qjs::JS_TAG_EXCEPTION {
        if let Some(code) = code {
            unsafe {
                qjs::JS_FreeValue(env.ctx, code);
            }
        }
        let exception = unsafe { qjs::JS_GetException(env.ctx) };
        env.set_pending_exception(exception);
        return NAPI_PENDING_EXCEPTION;
    }
    let error = unsafe { qjs::JS_NewError(env.ctx) };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(error) } == qjs::JS_TAG_EXCEPTION {
        unsafe {
            qjs::JS_FreeValue(env.ctx, message);
        }
        if let Some(code) = code {
            unsafe {
                qjs::JS_FreeValue(env.ctx, code);
            }
        }
        let exception = unsafe { qjs::JS_GetException(env.ctx) };
        env.set_pending_exception(exception);
        return NAPI_PENDING_EXCEPTION;
    }
    if kind != "Error" {
        let name = if kind == "TypeError" {
            c"TypeError".as_ptr()
        } else {
            c"RangeError".as_ptr()
        };
        if let Some(prototype) = type_prototype(env, name) {
            let rc = unsafe { qjs::JS_SetPrototype(env.ctx, error, prototype) };
            unsafe {
                qjs::JS_FreeValue(env.ctx, prototype);
            }
            if rc < 0 {
                unsafe {
                    qjs::JS_FreeValue(env.ctx, message);
                    qjs::JS_FreeValue(env.ctx, error);
                }
                if let Some(code) = code {
                    unsafe {
                        qjs::JS_FreeValue(env.ctx, code);
                    }
                }
                return env.capture_exception();
            }
        }
    }
    let rc = unsafe { qjs::JS_SetPropertyStr(env.ctx, error, c"message".as_ptr(), message) };
    if rc < 0 {
        unsafe {
            qjs::JS_FreeValue(env.ctx, error);
        }
        if let Some(code) = code {
            unsafe {
                qjs::JS_FreeValue(env.ctx, code);
            }
        }
        return env.capture_exception();
    }
    if let Some(code) = code {
        let rc = unsafe { qjs::JS_SetPropertyStr(env.ctx, error, c"code".as_ptr(), code) };
        if rc < 0 {
            unsafe {
                qjs::JS_FreeValue(env.ctx, error);
            }
            return env.capture_exception();
        }
    }
    env.set_pending_exception(error);
    NAPI_OK
}

fn type_prototype(env: &NapiEnv, name: *const c_char) -> Option<qjs::JSValue> {
    let global = unsafe { qjs::JS_GetGlobalObject(env.ctx) };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(global) } == qjs::JS_TAG_EXCEPTION {
        let exception = unsafe { qjs::JS_GetException(env.ctx) };
        unsafe {
            qjs::JS_FreeValue(env.ctx, exception);
        }
        return None;
    }
    let constructor = unsafe { qjs::JS_GetPropertyStr(env.ctx, global, name) };
    unsafe {
        qjs::JS_FreeValue(env.ctx, global);
    }
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(constructor) } == qjs::JS_TAG_EXCEPTION {
        let exception = unsafe { qjs::JS_GetException(env.ctx) };
        unsafe {
            qjs::JS_FreeValue(env.ctx, exception);
        }
        return None;
    }
    let prototype = unsafe { qjs::JS_GetPropertyStr(env.ctx, constructor, c"prototype".as_ptr()) };
    unsafe {
        qjs::JS_FreeValue(env.ctx, constructor);
    }
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(prototype) } == qjs::JS_TAG_EXCEPTION {
        let exception = unsafe { qjs::JS_GetException(env.ctx) };
        unsafe {
            qjs::JS_FreeValue(env.ctx, exception);
        }
        return None;
    }
    Some(prototype)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_undefined(
    env: *mut NapiEnv,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(qjs::JS_UNDEFINED);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_null(env: *mut NapiEnv, result: *mut *mut HandleSlot) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(qjs::JS_NULL);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_global(env: *mut NapiEnv, result: *mut *mut HandleSlot) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let global = unsafe { qjs::JS_GetGlobalObject(env.ctx) };
    let global = match env.check_owned(global) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, global) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_boolean(
    env: *mut NapiEnv,
    value: bool,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = if value { qjs::JS_TRUE } else { qjs::JS_FALSE };
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(value);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_object(
    env: *mut NapiEnv,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = unsafe { qjs::JS_NewObject(env.ctx) };
    let value = match env.check_owned(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, value) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_array(env: *mut NapiEnv, result: *mut *mut HandleSlot) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = unsafe { qjs::JS_NewArray(env.ctx) };
    let value = match env.check_owned(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, value) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_array_with_length(
    env: *mut NapiEnv,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let Ok(length) = i64::try_from(length) else {
        return NAPI_GENERIC_FAILURE;
    };
    let array = unsafe { qjs::JS_NewArray(env.ctx) };
    let array = match env.check_owned(array) {
        Ok(array) => array,
        Err(status) => return status,
    };
    let rc = unsafe { qjs::JS_SetLength(env.ctx, array, length) };
    if let Err(status) = env.check_rc(rc) {
        unsafe {
            qjs::JS_FreeValue(env.ctx, array);
        }
        return status;
    }
    match env.result_handle(result, array) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_int32(
    env: *mut NapiEnv,
    value: i32,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = qjs::JS_MKVAL(qjs::JS_TAG_INT, value);
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(value);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_uint32(
    env: *mut NapiEnv,
    value: u32,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = i32::try_from(value).map_or_else(
        |_| qjs::JS_NewFloat64(f64::from(value)),
        |value| qjs::JS_MKVAL(qjs::JS_TAG_INT, value),
    );
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(value);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
#[expect(
    clippy::cast_precision_loss,
    reason = "Node-API numbers are IEEE-754 doubles; QuickJS rounds integers past 2^53 the same way"
)]
pub(crate) extern "C" fn napi_create_int64(
    env: *mut NapiEnv,
    value: i64,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = i32::try_from(value).map_or_else(
        |_| qjs::JS_NewFloat64(value as f64),
        |value| qjs::JS_MKVAL(qjs::JS_TAG_INT, value),
    );
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(value);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_double(
    env: *mut NapiEnv,
    value: f64,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = qjs::JS_NewFloat64(value);
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(value);
    }
    NAPI_OK
}

fn make_string(env: &NapiEnv, bytes: &[u8]) -> Result<qjs::JSValue, i32> {
    let value = if bytes.is_empty() {
        unsafe { qjs::JS_NewStringLen(env.ctx, c"".as_ptr(), 0) }
    } else {
        unsafe { qjs::JS_NewStringLen(env.ctx, bytes.as_ptr().cast(), qjs_len(bytes.len())) }
    };
    env.check_owned(value)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_string_utf8(
    env: *mut NapiEnv,
    string: *const c_char,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let bytes = match c_bytes(string, length) {
        Ok(bytes) => bytes,
        Err(status) => return status,
    };
    let value = match make_string(env, bytes) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, value) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_string_latin1(
    env: *mut NapiEnv,
    string: *const c_char,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let bytes = match c_bytes(string, length) {
        Ok(bytes) => bytes,
        Err(status) => return status,
    };
    let text = bytes
        .iter()
        .map(|&byte| char::from(byte))
        .collect::<String>();
    let value = match make_string(env, text.as_bytes()) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, value) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_typeof(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut i32,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = value_type(env, raw);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_bool(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    let Some(_env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } != qjs::JS_TAG_BOOL {
        return NAPI_BOOLEAN_EXPECTED;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = qjs::JS_VALUE_GET_BOOL(raw);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_int32(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut i32,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) };
    if tag != qjs::JS_TAG_INT && tag != qjs::JS_TAG_FLOAT64 {
        return NAPI_NUMBER_EXPECTED;
    }
    let mut output = 0;
    let rc = unsafe { qjs::JS_ToInt32(env.ctx, &raw mut output, raw) };
    if let Err(status) = env.check_rc(rc) {
        return status;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = output;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_uint32(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut u32,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) };
    if tag != qjs::JS_TAG_INT && tag != qjs::JS_TAG_FLOAT64 {
        return NAPI_NUMBER_EXPECTED;
    }
    let mut output = 0_i32;
    let rc = unsafe { qjs::JS_ToInt32(env.ctx, &raw mut output, raw) };
    if let Err(status) = env.check_rc(rc) {
        return status;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = output.cast_unsigned();
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_int64(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut i64,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) };
    if tag != qjs::JS_TAG_INT && tag != qjs::JS_TAG_FLOAT64 {
        return NAPI_NUMBER_EXPECTED;
    }
    let mut output = 0_i64;
    let rc = unsafe { qjs::JS_ToInt64(env.ctx, &raw mut output, raw) };
    if let Err(status) = env.check_rc(rc) {
        return status;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = output;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_double(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut f64,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) };
    if tag != qjs::JS_TAG_INT && tag != qjs::JS_TAG_FLOAT64 {
        return NAPI_NUMBER_EXPECTED;
    }
    let mut output = 0_f64;
    let rc = unsafe { qjs::JS_ToFloat64(env.ctx, &raw mut output, raw) };
    if let Err(status) = env.check_rc(rc) {
        return status;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = output;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_string_utf8(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    buffer: *mut c_char,
    buffer_size: usize,
    result: *mut usize,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match require_string(env, value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let mut raw_length = 0_u64;
    let pointer = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut raw_length, raw, false) };
    if pointer.is_null() {
        return env.capture_exception();
    }
    let length = usize_len(raw_length);
    if buffer.is_null() || buffer_size == 0 {
        if !result.is_null() {
            // SAFETY: `result` is an out-parameter provided by the addon.
            unsafe {
                *result = length;
            }
        }
    } else {
        let copied = length.min(buffer_size - 1);
        // SAFETY: both pointers are valid for `copied` bytes and `buffer` has
        // room for the trailing NUL byte.
        unsafe {
            ptr::copy_nonoverlapping(pointer.cast::<u8>(), buffer.cast::<u8>(), copied);
            *buffer.add(copied) = 0;
        }
        if !result.is_null() {
            // SAFETY: `result` is an out-parameter provided by the addon.
            unsafe {
                *result = copied;
            }
        }
    }
    unsafe {
        qjs::JS_FreeCString(env.ctx, pointer);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_string_latin1(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    buffer: *mut c_char,
    buffer_size: usize,
    result: *mut usize,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match require_string(env, value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let mut raw_length = 0_u64;
    let pointer = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut raw_length, raw, false) };
    if pointer.is_null() {
        return env.capture_exception();
    }
    let length = usize_len(raw_length);
    // SAFETY: `JS_ToCStringLen2` returned a NUL-terminated UTF-8 buffer of
    // `length` bytes valid until `JS_FreeCString`.
    let utf8 = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) };
    let text = String::from_utf8_lossy(utf8);
    let latin1 = text
        .chars()
        .map(|ch| u8::try_from(u32::from(ch)).unwrap_or(b'?'))
        .collect::<Vec<_>>();
    if buffer.is_null() || buffer_size == 0 {
        if !result.is_null() {
            // SAFETY: `result` is an out-parameter provided by the addon.
            unsafe {
                *result = latin1.len();
            }
        }
    } else {
        let copied = latin1.len().min(buffer_size - 1);
        // SAFETY: both pointers are valid for `copied` bytes and `buffer` has
        // room for the trailing NUL byte.
        unsafe {
            ptr::copy_nonoverlapping(latin1.as_ptr(), buffer.cast::<u8>(), copied);
            *buffer.add(copied) = 0;
        }
        if !result.is_null() {
            // SAFETY: `result` is an out-parameter provided by the addon.
            unsafe {
                *result = copied;
            }
        }
    }
    unsafe {
        qjs::JS_FreeCString(env.ctx, pointer);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_coerce_to_string(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let converted = unsafe { qjs::JS_ToString(env.ctx, raw) };
    let converted = match env.check_owned(converted) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, converted) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_coerce_to_number(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let converted = unsafe { qjs::JS_ToNumber(env.ctx, raw) };
    let converted = match env.check_owned(converted) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, converted) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_coerce_to_bool(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let converted = unsafe { qjs::JS_ToBool(env.ctx, raw) };
    if converted < 0 {
        return env.capture_exception();
    }
    let value = if converted == 0 {
        qjs::JS_FALSE
    } else {
        qjs::JS_TRUE
    };
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(value);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_coerce_to_object(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let converted = unsafe { qjs::JS_ToObject(env.ctx, raw) };
    let converted = match env.check_owned(converted) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, converted) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_prototype(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let prototype = unsafe { qjs::JS_GetPrototype(env.ctx, object) };
    let prototype = match env.check_owned(prototype) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, prototype) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
#[expect(
    clippy::too_many_lines,
    reason = "property enumeration follows the Node-API prototype walk in one place"
)]
pub(crate) extern "C" fn napi_get_property_names(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let array = unsafe { qjs::JS_NewArray(env.ctx) };
    let array = match env.check_owned(array) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let mut current = unsafe { qjs::JS_DupValue(env.ctx, object) };
    let mut visited = std::collections::HashSet::new();
    let mut seen_names = std::collections::BTreeSet::new();
    let mut index = 0_u32;
    loop {
        let pointer = unsafe { qjs::JS_VALUE_GET_PTR(current) } as usize;
        if !visited.insert(pointer) {
            break;
        }
        let mut table: *mut qjs::JSPropertyEnum = ptr::null_mut();
        let mut length = 0_u32;
        let flags = qjs::JS_GPN_STRING_MASK | qjs::JS_GPN_ENUM_ONLY | qjs::JS_GPN_SET_ENUM;
        let rc = unsafe {
            qjs::JS_GetOwnPropertyNames(
                env.ctx,
                &raw mut table,
                &raw mut length,
                current,
                flags.cast_signed(),
            )
        };
        if rc < 0 {
            unsafe {
                qjs::JS_FreeValue(env.ctx, current);
                qjs::JS_FreeValue(env.ctx, array);
            }
            return env.capture_exception();
        }
        for position in 0..length as usize {
            // SAFETY: `JS_GetOwnPropertyNames` returned `length` initialized entries.
            let entry = unsafe { &*table.add(position) };
            if !entry.is_enumerable {
                continue;
            }
            let name = unsafe { qjs::JS_AtomToString(env.ctx, entry.atom) };
            if unsafe { qjs::JS_VALUE_GET_NORM_TAG(name) } == qjs::JS_TAG_EXCEPTION {
                unsafe {
                    qjs::JS_FreePropertyEnum(env.ctx, table, length);
                    qjs::JS_FreeValue(env.ctx, current);
                    qjs::JS_FreeValue(env.ctx, array);
                }
                return env.capture_exception();
            }
            let mut raw_text_length = 0_u64;
            let text_pointer =
                unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut raw_text_length, name, false) };
            let fresh = if text_pointer.is_null() {
                true
            } else {
                // SAFETY: `text_pointer` is valid for `text_length` bytes until freed.
                let bytes = unsafe {
                    std::slice::from_raw_parts(
                        text_pointer.cast::<u8>(),
                        usize_len(raw_text_length),
                    )
                };
                let fresh = seen_names.insert(bytes.to_vec());
                unsafe {
                    qjs::JS_FreeCString(env.ctx, text_pointer);
                }
                fresh
            };
            if fresh {
                let rc = unsafe { qjs::JS_SetPropertyUint32(env.ctx, array, index, name) };
                if rc < 0 {
                    unsafe {
                        qjs::JS_FreePropertyEnum(env.ctx, table, length);
                        qjs::JS_FreeValue(env.ctx, current);
                        qjs::JS_FreeValue(env.ctx, array);
                    }
                    return env.capture_exception();
                }
                index = index.saturating_add(1);
            } else {
                unsafe {
                    qjs::JS_FreeValue(env.ctx, name);
                }
            }
        }
        if !table.is_null() {
            unsafe {
                qjs::JS_FreePropertyEnum(env.ctx, table, length);
            }
        }
        let prototype = unsafe { qjs::JS_GetPrototype(env.ctx, current) };
        unsafe {
            qjs::JS_FreeValue(env.ctx, current);
        }
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(prototype) } == qjs::JS_TAG_EXCEPTION {
            unsafe {
                qjs::JS_FreeValue(env.ctx, array);
            }
            return env.capture_exception();
        }
        if unsafe { qjs::JS_VALUE_GET_TAG(prototype) } != qjs::JS_TAG_OBJECT {
            unsafe {
                qjs::JS_FreeValue(env.ctx, prototype);
            }
            break;
        }
        current = prototype;
    }
    match env.result_handle(result, array) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_set_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    value: *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let key = match NapiEnv::value(key) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let value = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let atom = unsafe { qjs::JS_ValueToAtom(env.ctx, key) };
    if atom == 0 {
        return env.capture_exception();
    }
    let duplicate = unsafe { qjs::JS_DupValue(env.ctx, value) };
    let rc = unsafe { qjs::JS_SetProperty(env.ctx, object, atom, duplicate) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        return env.capture_exception();
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let key = match NapiEnv::value(key) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let atom = unsafe { qjs::JS_ValueToAtom(env.ctx, key) };
    if atom == 0 {
        return env.capture_exception();
    }
    let value = unsafe { qjs::JS_GetProperty(env.ctx, object, atom) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    let value = match env.check_owned(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, value) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_has_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let key = match NapiEnv::value(key) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let atom = unsafe { qjs::JS_ValueToAtom(env.ctx, key) };
    if atom == 0 {
        return env.capture_exception();
    }
    let rc = unsafe { qjs::JS_HasProperty(env.ctx, object, atom) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        return env.capture_exception();
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = rc > 0;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_has_own_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let key = match NapiEnv::value(key) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let atom = unsafe { qjs::JS_ValueToAtom(env.ctx, key) };
    if atom == 0 {
        return env.capture_exception();
    }
    let rc = unsafe { qjs::JS_GetOwnProperty(env.ctx, ptr::null_mut(), object, atom) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        return env.capture_exception();
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = rc > 0;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_delete_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    key: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let key = match NapiEnv::value(key) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let atom = unsafe { qjs::JS_ValueToAtom(env.ctx, key) };
    if atom == 0 {
        return env.capture_exception();
    }
    let rc = unsafe { qjs::JS_DeleteProperty(env.ctx, object, atom, 0) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        return env.capture_exception();
    }
    if !result.is_null() {
        // SAFETY: `result` is an out-parameter provided by the addon.
        unsafe {
            *result = rc > 0;
        }
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_set_named_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    utf8name: *const c_char,
    value: *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if utf8name.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let atom = unsafe { qjs::JS_NewAtom(env.ctx, utf8name) };
    if atom == 0 {
        return env.capture_exception();
    }
    let duplicate = unsafe { qjs::JS_DupValue(env.ctx, value) };
    let rc = unsafe { qjs::JS_SetProperty(env.ctx, object, atom, duplicate) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        return env.capture_exception();
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_named_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    utf8name: *const c_char,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if utf8name.is_null() {
        return NAPI_INVALID_ARG;
    }
    let atom = unsafe { qjs::JS_NewAtom(env.ctx, utf8name) };
    if atom == 0 {
        return env.capture_exception();
    }
    let value = unsafe { qjs::JS_GetProperty(env.ctx, object, atom) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    let value = match env.check_owned(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, value) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_has_named_property(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    utf8name: *const c_char,
    result: *mut bool,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if utf8name.is_null() || result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let atom = unsafe { qjs::JS_NewAtom(env.ctx, utf8name) };
    if atom == 0 {
        return env.capture_exception();
    }
    let rc = unsafe { qjs::JS_HasProperty(env.ctx, object, atom) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        return env.capture_exception();
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = rc > 0;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_element(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    index: u32,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let value = unsafe { qjs::JS_GetPropertyUint32(env.ctx, object, index) };
    let value = match env.check_owned(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, value) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_set_element(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    index: u32,
    value: *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let value = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let duplicate = unsafe { qjs::JS_DupValue(env.ctx, value) };
    let rc = unsafe { qjs::JS_SetPropertyUint32(env.ctx, object, index, duplicate) };
    if rc < 0 {
        return env.capture_exception();
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_has_element(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    index: u32,
    result: *mut bool,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let atom = unsafe { qjs::JS_NewAtomUInt32(env.ctx, index) };
    if atom == 0 {
        return env.capture_exception();
    }
    let rc = unsafe { qjs::JS_HasProperty(env.ctx, object, atom) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        return env.capture_exception();
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = rc > 0;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_delete_element(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    index: u32,
    result: *mut bool,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let atom = unsafe { qjs::JS_NewAtomUInt32(env.ctx, index) };
    if atom == 0 {
        return env.capture_exception();
    }
    let rc = unsafe { qjs::JS_DeleteProperty(env.ctx, object, atom, 0) };
    unsafe {
        qjs::JS_FreeAtom(env.ctx, atom);
    }
    if rc < 0 {
        return env.capture_exception();
    }
    if !result.is_null() {
        // SAFETY: `result` is an out-parameter provided by the addon.
        unsafe {
            *result = rc > 0;
        }
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_array_length(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut u32,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if !unsafe { qjs::JS_IsArray(raw) } {
        return NAPI_ARRAY_EXPECTED;
    }
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let mut length = 0_i64;
    let rc = unsafe { qjs::JS_GetLength(env.ctx, raw, &raw mut length) };
    if rc < 0 {
        return env.capture_exception();
    }
    let Ok(length) = u32::try_from(length) else {
        return NAPI_GENERIC_FAILURE;
    };
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = length;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_is_array(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    let Some(_env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = qjs::JS_IsArray(raw);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_strict_equals(
    env: *mut NapiEnv,
    lhs: *mut HandleSlot,
    rhs: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let lhs = match NapiEnv::value(lhs) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let rhs = match NapiEnv::value(rhs) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = qjs::JS_IsStrictEqual(env.ctx, lhs, rhs);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_function(
    env: *mut NapiEnv,
    utf8name: *const c_char,
    length: usize,
    callback: Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>,
    data: *mut c_void,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let name = match c_bytes(utf8name, length) {
        Ok(bytes) => bytes,
        Err(status) => return status,
    };
    let function = match make_function(env, callback, data, Some(name), false) {
        Ok(value) => value,
        Err(status) => return status,
    };
    match env.result_handle(result, function) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_define_properties(
    env: *mut NapiEnv,
    object: *mut HandleSlot,
    property_count: usize,
    properties: *const NapiPropertyDescriptor,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let descriptors = match descriptor_slice(properties, property_count) {
        Ok(descriptors) => descriptors,
        Err(status) => return status,
    };
    for descriptor in descriptors {
        if let Err(status) = define_property(env, object, descriptor) {
            return status;
        }
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_define_class(
    env: *mut NapiEnv,
    utf8name: *const c_char,
    length: usize,
    constructor: Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>,
    data: *mut c_void,
    property_count: usize,
    properties: *const NapiPropertyDescriptor,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let descriptors = match descriptor_slice(properties, property_count) {
        Ok(descriptors) => descriptors,
        Err(status) => return status,
    };
    let name = match c_bytes(utf8name, length) {
        Ok(bytes) => bytes,
        Err(status) => return status,
    };
    let constructor = match make_function(env, constructor, data, Some(name), true) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let prototype = unsafe { qjs::JS_NewObject(env.ctx) };
    let prototype = match env.check_owned(prototype) {
        Ok(value) => value,
        Err(status) => {
            unsafe {
                qjs::JS_FreeValue(env.ctx, constructor);
            }
            return status;
        }
    };
    let rc = unsafe { qjs::JS_SetConstructor(env.ctx, constructor, prototype) };
    if rc < 0 {
        let status = env.capture_exception();
        unsafe {
            qjs::JS_FreeValue(env.ctx, constructor);
            qjs::JS_FreeValue(env.ctx, prototype);
        }
        return status;
    }
    for descriptor in descriptors {
        let target = if descriptor.attributes & NAPI_STATIC != 0 {
            constructor
        } else {
            prototype
        };
        if let Err(status) = define_property(env, target, descriptor) {
            unsafe {
                qjs::JS_FreeValue(env.ctx, constructor);
                qjs::JS_FreeValue(env.ctx, prototype);
            }
            return status;
        }
    }
    unsafe {
        qjs::JS_FreeValue(env.ctx, prototype);
    }
    match env.result_handle(result, constructor) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

fn callback_arguments(
    _env: &NapiEnv,
    argc: usize,
    argument_values: *const *mut HandleSlot,
) -> Result<Vec<qjs::JSValue>, i32> {
    if argc == 0 {
        return Ok(Vec::new());
    }
    if argument_values.is_null() {
        return Err(NAPI_INVALID_ARG);
    }
    let mut arguments = Vec::with_capacity(argc);
    // SAFETY: the addon supplied `argc` entries at `argument_values` for this call.
    for &handle in unsafe { std::slice::from_raw_parts(argument_values, argc) } {
        arguments.push(NapiEnv::value(handle)?);
    }
    Ok(arguments)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_call_function(
    env: *mut NapiEnv,
    recv: *mut HandleSlot,
    func: *mut HandleSlot,
    argc: usize,
    argument_values: *const *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let recv = match NapiEnv::value(recv) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let func = match NapiEnv::value(func) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if !unsafe { qjs::JS_IsFunction(env.ctx, func) } {
        return NAPI_FUNCTION_EXPECTED;
    }
    let arguments = match callback_arguments(env, argc, argument_values) {
        Ok(arguments) => arguments,
        Err(status) => return status,
    };
    let Ok(argc_i32) = i32::try_from(arguments.len()) else {
        return NAPI_INVALID_ARG;
    };
    let result_raw =
        unsafe { qjs::JS_Call(env.ctx, func, recv, argc_i32, arguments.as_ptr().cast_mut()) };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result_raw) } == qjs::JS_TAG_EXCEPTION {
        return env.capture_exception();
    }
    if result.is_null() {
        unsafe {
            qjs::JS_FreeValue(env.ctx, result_raw);
        }
        return NAPI_OK;
    }
    match env.result_handle(result, result_raw) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_new_instance(
    env: *mut NapiEnv,
    constructor: *mut HandleSlot,
    argc: usize,
    argument_values: *const *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let constructor = match NapiEnv::value(constructor) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let arguments = match callback_arguments(env, argc, argument_values) {
        Ok(arguments) => arguments,
        Err(status) => return status,
    };
    let Ok(argc_i32) = i32::try_from(arguments.len()) else {
        return NAPI_INVALID_ARG;
    };
    let instance = unsafe {
        qjs::JS_CallConstructor2(
            env.ctx,
            constructor,
            constructor,
            argc_i32,
            arguments.as_ptr().cast_mut(),
        )
    };
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(instance) } == qjs::JS_TAG_EXCEPTION {
        return env.capture_exception();
    }
    match env.result_handle(result, instance) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_cb_info(
    env: *mut NapiEnv,
    info: *mut CallbackInfo,
    argc: *mut usize,
    values: *mut *mut HandleSlot,
    this_arg: *mut *mut HandleSlot,
    data: *mut *mut c_void,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if info.is_null() {
        return NAPI_INVALID_ARG;
    }
    if !values.is_null() && argc.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `info` points to the live callback-info record for this callback.
    let info = unsafe { &*info };
    if !values.is_null() && !argc.is_null() {
        // SAFETY: `argc` is an in/out parameter provided by the addon.
        let capacity = unsafe { *argc };
        let copied = capacity.min(info.argc);
        if capacity > 0 {
            // SAFETY: both arrays have at least `capacity` entries.
            let output = unsafe { std::slice::from_raw_parts_mut(values, capacity) };
            for (index, slot) in output.iter_mut().enumerate() {
                if index < copied && !info.argv.is_null() {
                    // SAFETY: content of the callback argument array is readable.
                    let raw = unsafe { *info.argv.add(index) };
                    *slot = env.make_handle_dup(raw);
                } else {
                    *slot = env.make_handle(qjs::JS_UNDEFINED);
                }
            }
        }
    }
    if !argc.is_null() {
        // SAFETY: `argc` is an out-parameter provided by the addon.
        unsafe {
            *argc = info.argc;
        }
    }
    if !this_arg.is_null() {
        // SAFETY: `this_arg` is an out-parameter provided by the addon.
        unsafe {
            *this_arg = env.make_handle_dup(info.this_val);
        }
    }
    if !data.is_null() {
        // SAFETY: `data` is an out-parameter provided by the addon.
        unsafe {
            *data = info.data;
        }
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_new_target(
    env: *mut NapiEnv,
    info: *mut CallbackInfo,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if info.is_null() || result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `info` points to the live callback-info record for this callback.
    let info = unsafe { &*info };
    match info.new_target {
        Some(value) => {
            // SAFETY: `result` is an out-parameter provided by the addon.
            unsafe {
                *result = env.make_handle_dup(value);
            }
        }
        None => {
            // SAFETY: `result` is an out-parameter provided by the addon.
            unsafe {
                *result = ptr::null_mut();
            }
        }
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_reference(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    initial_refcount: u32,
    result: *mut *mut RefSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let mut reference = Box::new(RefSlot {
        value: unsafe { qjs::JS_DupValue(env.ctx, raw) },
        refcount: initial_refcount,
    });
    let pointer = (&raw mut *reference).cast::<RefSlot>();
    env.state
        .borrow_mut()
        .references
        .insert(pointer as usize, reference);
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = pointer;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_delete_reference(env: *mut NapiEnv, reference: *mut RefSlot) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if reference.is_null() {
        return NAPI_INVALID_ARG;
    }
    let removed = env
        .state
        .borrow_mut()
        .references
        .remove(&(reference as usize));
    removed.map_or(NAPI_INVALID_ARG, |entry| {
        unsafe {
            qjs::JS_FreeValue(env.ctx, entry.value);
        }
        NAPI_OK
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_reference_ref(
    env: *mut NapiEnv,
    reference: *mut RefSlot,
    result: *mut u32,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if reference.is_null() {
        return NAPI_INVALID_ARG;
    }
    let mut state = env.state.borrow_mut();
    let Some(entry) = state.references.get_mut(&(reference as usize)) else {
        return NAPI_INVALID_ARG;
    };
    entry.refcount = entry.refcount.saturating_add(1);
    let count = entry.refcount;
    drop(state);
    if !result.is_null() {
        // SAFETY: `result` is an out-parameter provided by the addon.
        unsafe {
            *result = count;
        }
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_reference_unref(
    env: *mut NapiEnv,
    reference: *mut RefSlot,
    result: *mut u32,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if reference.is_null() {
        return NAPI_INVALID_ARG;
    }
    let mut state = env.state.borrow_mut();
    let Some(entry) = state.references.get_mut(&(reference as usize)) else {
        return NAPI_INVALID_ARG;
    };
    if entry.refcount == 0 {
        return NAPI_GENERIC_FAILURE;
    }
    entry.refcount -= 1;
    let count = entry.refcount;
    drop(state);
    if !result.is_null() {
        // SAFETY: `result` is an out-parameter provided by the addon.
        unsafe {
            *result = count;
        }
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_reference_value(
    env: *mut NapiEnv,
    reference: *mut RefSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if reference.is_null() || result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let value = env
        .state
        .borrow()
        .references
        .get(&(reference as usize))
        .map(|entry| entry.value);
    let Some(value) = value else {
        return NAPI_INVALID_ARG;
    };
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle_dup(value);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_promise(
    env: *mut NapiEnv,
    deferred_result: *mut *mut Deferred,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if deferred_result.is_null() || result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let mut resolving = [qjs::JS_UNDEFINED, qjs::JS_UNDEFINED];
    let promise = unsafe { qjs::JS_NewPromiseCapability(env.ctx, resolving.as_mut_ptr()) };
    let promise = match env.check_owned(promise) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let mut deferred = Box::new(Deferred {
        resolve: resolving[0],
        reject: resolving[1],
    });
    let pointer = (&raw mut *deferred).cast::<Deferred>();
    env.state
        .borrow_mut()
        .deferreds
        .insert(pointer as usize, deferred);
    // SAFETY: both output pointers belong to the addon for this call.
    unsafe {
        *deferred_result = pointer;
        *result = env.make_handle(promise);
    }
    NAPI_OK
}

fn settle_deferred(
    env: &NapiEnv,
    deferred: *mut Deferred,
    value: *mut HandleSlot,
    resolve: bool,
) -> i32 {
    if deferred.is_null() {
        return NAPI_INVALID_ARG;
    }
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let removed = env
        .state
        .borrow_mut()
        .deferreds
        .remove(&(deferred as usize));
    let Some(entry) = removed else {
        return NAPI_INVALID_ARG;
    };
    let function = if resolve { entry.resolve } else { entry.reject };
    let ignored = if resolve { entry.reject } else { entry.resolve };
    let arguments = [raw];
    let result = unsafe {
        qjs::JS_Call(
            env.ctx,
            function,
            qjs::JS_UNDEFINED,
            1,
            arguments.as_ptr().cast_mut(),
        )
    };
    unsafe {
        qjs::JS_FreeValue(env.ctx, function);
        qjs::JS_FreeValue(env.ctx, ignored);
    }
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result) } == qjs::JS_TAG_EXCEPTION {
        return env.capture_exception();
    }
    unsafe {
        qjs::JS_FreeValue(env.ctx, result);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_resolve_deferred(
    env: *mut NapiEnv,
    deferred: *mut Deferred,
    resolution: *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    settle_deferred(env, deferred, resolution, true)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_reject_deferred(
    env: *mut NapiEnv,
    deferred: *mut Deferred,
    rejection: *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    settle_deferred(env, deferred, rejection, false)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_async_work(
    env: *mut NapiEnv,
    resource: *mut HandleSlot,
    name: *mut HandleSlot,
    execute: Option<unsafe extern "C" fn(*mut NapiEnv, *mut c_void)>,
    complete: Option<unsafe extern "C" fn(*mut NapiEnv, c_int, *mut c_void)>,
    data: *mut c_void,
    result: *mut *mut AsyncWork,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let _ = (resource, name);
    let mut work = Box::new(AsyncWork {
        execute,
        complete,
        _resource: None,
        _name: None,
        data,
    });
    let pointer = (&raw mut *work).cast::<AsyncWork>();
    env.state
        .borrow_mut()
        .async_works
        .insert(pointer as usize, work);
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = pointer;
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_queue_async_work(env: *mut NapiEnv, work: *mut AsyncWork) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if work.is_null() {
        return NAPI_INVALID_ARG;
    }
    let entry = env
        .state
        .borrow()
        .async_works
        .get(&(work as usize))
        .map(|work| (work.execute, work.complete, work.data));
    let Some((execute, complete, data)) = entry else {
        return NAPI_INVALID_ARG;
    };
    let env_ptr = env.ptr();
    if let Some(execute) = execute {
        // SAFETY: async work callbacks are addon functions registered with
        // `napi_create_async_work`; execution is synchronous on the JS thread.
        unsafe { execute(env_ptr, data) };
    }
    let complete_status = if env.state.borrow().pending_exception.is_some() {
        NAPI_PENDING_EXCEPTION
    } else {
        NAPI_OK
    };
    if let Some(complete) = complete {
        // SAFETY: the complete callback is the registered companion callback.
        unsafe { complete(env_ptr, complete_status, data) };
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_delete_async_work(env: *mut NapiEnv, work: *mut AsyncWork) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if work.is_null() {
        return NAPI_INVALID_ARG;
    }
    let removed = env.state.borrow_mut().async_works.remove(&(work as usize));
    if removed.is_some() {
        NAPI_OK
    } else {
        NAPI_INVALID_ARG
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_add_env_cleanup_hook(
    env: *mut NapiEnv,
    hook: Option<unsafe extern "C" fn(*mut c_void)>,
    argument: *mut c_void,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    env.state.borrow_mut().cleanup_hooks.push((hook, argument));
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_remove_env_cleanup_hook(
    env: *mut NapiEnv,
    hook: Option<unsafe extern "C" fn(*mut c_void)>,
    argument: *mut c_void,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let mut state = env.state.borrow_mut();
    let Some(index) = state
        .cleanup_hooks
        .iter()
        .rposition(|&(registered, arg)| registered.is_none() == hook.is_none() && arg == argument)
    else {
        return NAPI_INVALID_ARG;
    };
    state.cleanup_hooks.remove(index);
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_throw(env: *mut NapiEnv, error: *mut HandleSlot) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(error) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let duplicate = unsafe { qjs::JS_DupValue(env.ctx, raw) };
    env.set_pending_exception(duplicate);
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_throw_error(
    env: *mut NapiEnv,
    code: *const c_char,
    message: *const c_char,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let code = if code.is_null() {
        None
    } else {
        match c_bytes(code, NAPI_AUTO_LENGTH) {
            Ok(bytes) => Some(bytes),
            Err(status) => return status,
        }
    };
    let message = match c_bytes(message, NAPI_AUTO_LENGTH) {
        Ok(bytes) => bytes,
        Err(_) => b"",
    };
    throw_error_internal(env, "Error", code, message)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_throw_type_error(
    env: *mut NapiEnv,
    code: *const c_char,
    message: *const c_char,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let code = if code.is_null() {
        None
    } else {
        match c_bytes(code, NAPI_AUTO_LENGTH) {
            Ok(bytes) => Some(bytes),
            Err(status) => return status,
        }
    };
    let message = match c_bytes(message, NAPI_AUTO_LENGTH) {
        Ok(bytes) => bytes,
        Err(_) => b"",
    };
    throw_error_internal(env, "TypeError", code, message)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_throw_range_error(
    env: *mut NapiEnv,
    code: *const c_char,
    message: *const c_char,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let code = if code.is_null() {
        None
    } else {
        match c_bytes(code, NAPI_AUTO_LENGTH) {
            Ok(bytes) => Some(bytes),
            Err(status) => return status,
        }
    };
    let message = match c_bytes(message, NAPI_AUTO_LENGTH) {
        Ok(bytes) => bytes,
        Err(_) => b"",
    };
    throw_error_internal(env, "RangeError", code, message)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_error(
    env: *mut NapiEnv,
    code: *mut HandleSlot,
    message: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let message_raw = match NapiEnv::value(message) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let code_raw = if code.is_null() {
        None
    } else {
        match NapiEnv::value(code) {
            Ok(value)
                if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } != qjs::JS_TAG_UNDEFINED
                    && unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } != qjs::JS_TAG_NULL =>
            {
                Some(value)
            }
            Ok(_) => None,
            Err(status) => return status,
        }
    };
    let error = match create_error_with_message(env, code_raw, message_raw) {
        Ok(error) => error,
        Err(status) => return status,
    };
    match env.result_handle(result, error) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_is_error(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    let Some(_env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let raw = match NapiEnv::value(value) {
        Ok(value) => value,
        Err(status) => return status,
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = qjs::JS_IsError(raw);
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_is_exception_pending(env: *mut NapiEnv, result: *mut bool) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.state.borrow().pending_exception.is_some();
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_and_clear_last_exception(
    env: *mut NapiEnv,
    result: *mut *mut HandleSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let exception = env.take_pending_exception();
    if let Some(exception) = exception {
        return match env.result_handle(result, exception) {
            Ok(()) => NAPI_OK,
            Err(status) => status,
        };
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = env.make_handle(qjs::JS_UNDEFINED);
    }
    NAPI_OK
}

fn current_wrap_id(env: &NapiEnv, object: qjs::JSValue) -> Result<i32, i32> {
    let value = unsafe { qjs::JS_GetProperty(env.ctx, object, env.wrap_atom) };
    let value = env.check_owned(value)?;
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    let id = if tag == qjs::JS_TAG_INT {
        unsafe { qjs::JS_VALUE_GET_INT(value) }
    } else {
        -1
    };
    unsafe {
        qjs::JS_FreeValue(env.ctx, value);
    };
    if id < 0 {
        return Err(NAPI_INVALID_ARG);
    }
    Ok(id)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_wrap(
    env: *mut NapiEnv,
    js_object: *mut HandleSlot,
    native_object: *mut c_void,
    finalize_cb: Option<unsafe extern "C" fn(*mut NapiEnv, *mut c_void, *mut c_void)>,
    finalize_hint: *mut c_void,
    result: *mut *mut RefSlot,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    let object = match require_object(env, js_object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let existing_id = current_wrap_id(env, object).ok();
    let mut state = env.state.borrow_mut();
    if existing_id.is_some_and(|id| state.wraps.contains_key(&id)) {
        return NAPI_INVALID_ARG;
    }
    state.next_wrap_id = state.next_wrap_id.wrapping_add(1).max(1);
    let id = state.next_wrap_id;
    state.wraps.insert(
        id,
        WrapEntry {
            native: native_object,
            finalize: finalize_cb,
            hint: finalize_hint,
        },
    );
    drop(state);
    let value = qjs::JS_MKVAL(qjs::JS_TAG_INT, id);
    let rc = unsafe {
        qjs::JS_DefinePropertyValue(env.ctx, object, env.wrap_atom, value, PROP_CONFIGURABLE)
    };
    if rc < 0 {
        return env.capture_exception();
    }
    if !result.is_null() {
        let mut reference = Box::new(RefSlot {
            value: unsafe { qjs::JS_DupValue(env.ctx, object) },
            refcount: 0,
        });
        let pointer = (&raw mut *reference).cast::<RefSlot>();
        env.state
            .borrow_mut()
            .references
            .insert(pointer as usize, reference);
        // SAFETY: `result` is an out-parameter provided by the addon.
        unsafe {
            *result = pointer;
        }
    }
    NAPI_OK
}

fn unwrap_object(
    env: &NapiEnv,
    js_object: *mut HandleSlot,
    result: *mut *mut c_void,
    remove: bool,
) -> i32 {
    let object = match require_object(env, js_object) {
        Ok(value) => value,
        Err(status) => return status,
    };
    let id = match current_wrap_id(env, object) {
        Ok(id) => id,
        Err(status) => return status,
    };
    let entry = if remove {
        env.state.borrow_mut().wraps.remove(&id)
    } else {
        env.state.borrow().wraps.get(&id).map(|entry| WrapEntry {
            native: entry.native,
            finalize: entry.finalize,
            hint: entry.hint,
        })
    };
    let Some(entry) = entry else {
        return NAPI_INVALID_ARG;
    };
    if remove {
        let rc = unsafe { qjs::JS_DeleteProperty(env.ctx, object, env.wrap_atom, 0) };
        if rc < 0 {
            return env.capture_exception();
        }
        if let Some(finalize) = entry.finalize {
            // SAFETY: removing the wrap releases the native object and runs the
            // finalizer registered with `napi_wrap`.
            unsafe {
                finalize(env.ptr(), entry.native, entry.hint);
            }
        }
    }
    if !result.is_null() {
        // SAFETY: `result` is an out-parameter provided by the addon.
        unsafe {
            *result = entry.native;
        }
    }
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_unwrap(
    env: *mut NapiEnv,
    js_object: *mut HandleSlot,
    result: *mut *mut c_void,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    unwrap_object(env, js_object, result, false)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_remove_wrap(
    env: *mut NapiEnv,
    js_object: *mut HandleSlot,
    result: *mut *mut c_void,
) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    unwrap_object(env, js_object, result, true)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_version(env: *mut NapiEnv, result: *mut u32) -> i32 {
    let Some(_env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `result` is an out-parameter provided by the addon.
    unsafe {
        *result = 8;
    }
    NAPI_OK
}

#[cfg(test)]
mod tests {
    use super::*;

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
            state.clear();
        });
    }
}
