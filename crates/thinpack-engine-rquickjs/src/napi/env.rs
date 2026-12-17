use std::cell::RefCell;
use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::PhantomData;
use std::rc::Weak;

use rquickjs::qjs;
use rustc_hash::FxHashMap;

use super::buffers::ExternalBufferState;
use super::functions::release_env_functions;
use super::threadsafe::ThreadsafeFunction;

pub(super) const NAPI_OK: i32 = 0;
pub(super) const NAPI_INVALID_ARG: i32 = 1;
pub(super) const NAPI_OBJECT_EXPECTED: i32 = 2;
pub(super) const NAPI_STRING_EXPECTED: i32 = 3;
pub(super) const NAPI_FUNCTION_EXPECTED: i32 = 5;
pub(super) const NAPI_NUMBER_EXPECTED: i32 = 6;
pub(super) const NAPI_BOOLEAN_EXPECTED: i32 = 7;
pub(super) const NAPI_ARRAY_EXPECTED: i32 = 8;
pub(super) const NAPI_GENERIC_FAILURE: i32 = 9;
pub(super) const NAPI_PENDING_EXCEPTION: i32 = 10;

pub(super) const NAPI_UNDEFINED: i32 = 0;
pub(super) const NAPI_NULL: i32 = 1;
pub(super) const NAPI_BOOLEAN: i32 = 2;
pub(super) const NAPI_NUMBER: i32 = 3;
pub(super) const NAPI_STRING: i32 = 4;
pub(super) const NAPI_SYMBOL: i32 = 5;
pub(super) const NAPI_OBJECT: i32 = 6;
pub(super) const NAPI_FUNCTION: i32 = 7;
pub(super) const NAPI_BIGINT: i32 = 9;

pub(super) const NAPI_WRITABLE: u32 = 1 << 0;
pub(super) const NAPI_ENUMERABLE: u32 = 1 << 1;
pub(super) const NAPI_CONFIGURABLE: u32 = 1 << 2;
pub(super) const NAPI_STATIC: u32 = 1 << 10;

pub(super) const NAPI_AUTO_LENGTH: usize = usize::MAX;

pub(super) const PROP_CONFIGURABLE: c_int = 1;
pub(super) const PROP_WRITABLE: c_int = 2;
pub(super) const PROP_ENUMERABLE: c_int = 4;

pub(super) type NapiCallback =
    Option<unsafe extern "C" fn(*mut NapiEnv, *mut CallbackInfo) -> *mut HandleSlot>;
pub(super) type NapiFinalize = Option<unsafe extern "C" fn(*mut NapiEnv, *mut c_void, *mut c_void)>;
pub(super) type NapiCleanupHook = Option<unsafe extern "C" fn(*mut c_void)>;
pub(super) type NapiAsyncExecute = Option<unsafe extern "C" fn(*mut NapiEnv, *mut c_void)>;
pub(super) type NapiAsyncComplete = Option<unsafe extern "C" fn(*mut NapiEnv, c_int, *mut c_void)>;

pub(crate) struct HandleSlot {
    pub(super) value: qjs::JSValue,
}

pub(crate) struct RefSlot {
    pub(super) value: qjs::JSValue,
    pub(super) refcount: u32,
}

pub(crate) struct Deferred {
    pub(super) resolve: qjs::JSValue,
    pub(super) reject: qjs::JSValue,
}

pub(crate) struct AsyncWork {
    pub(super) execute: NapiAsyncExecute,
    pub(super) complete: NapiAsyncComplete,
    pub(super) data: *mut c_void,
}

pub(super) struct WrapEntry {
    pub(super) native: *mut c_void,
    pub(super) finalize: NapiFinalize,
    pub(super) hint: *mut c_void,
}

pub(crate) struct CallbackInfo {
    pub(super) this_val: qjs::JSValue,
    pub(super) argc: usize,
    pub(super) argv: *mut qjs::JSValue,
    pub(super) data: *mut c_void,
    pub(super) new_target: Option<qjs::JSValue>,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct NapiPropertyDescriptor {
    pub(super) utf8name: *const c_char,
    pub(super) name: *mut HandleSlot,
    pub(super) method: NapiCallback,
    pub(super) getter: NapiCallback,
    pub(super) setter: NapiCallback,
    pub(super) value: *mut HandleSlot,
    pub(super) attributes: u32,
    pub(super) data: *mut c_void,
}

#[derive(Default)]
pub(super) struct EnvState {
    pub(super) handles: Vec<*mut HandleSlot>,
    pub(super) scope_marks: Vec<usize>,
    pub(super) pending_exception: Option<qjs::JSValue>,
    pub(super) wraps: FxHashMap<i32, WrapEntry>,
    pub(super) next_wrap_id: i32,
    pub(super) references: FxHashMap<usize, Box<RefSlot>>,
    pub(super) deferreds: FxHashMap<usize, Box<Deferred>>,
    pub(super) async_works: FxHashMap<usize, Box<AsyncWork>>,
    pub(super) cleanup_hooks: Vec<(NapiCleanupHook, *mut c_void)>,
    pub(super) function_ids: Vec<u32>,
    pub(super) threadsafe_functions: FxHashMap<usize, Box<ThreadsafeFunction>>,
    pub(super) external_buffers: Vec<Weak<RefCell<ExternalBufferState>>>,
}

pub(crate) struct NapiHandleScope {
    env: *mut NapiEnv,
}

pub(crate) struct NapiEnv {
    pub(super) ctx: *mut qjs::JSContext,
    pub(super) state: RefCell<EnvState>,
    wrap_symbol: qjs::JSValue,
    pub(super) wrap_atom: qjs::JSAtom,
}

impl NapiEnv {
    pub(super) fn new(
        ctx: *mut qjs::JSContext,
        wrap_symbol: qjs::JSValue,
        wrap_atom: qjs::JSAtom,
    ) -> Self {
        Self {
            ctx,
            state: RefCell::new(EnvState::default()),
            wrap_symbol,
            wrap_atom,
        }
    }

    pub(super) const fn ptr(&self) -> *mut Self {
        let pointer: *const Self = self;
        pointer.cast_mut()
    }

    pub(super) fn push_scope(&self) {
        let mut state = self.state.borrow_mut();
        let mark = state.handles.len();
        state.scope_marks.push(mark);
    }

    pub(super) fn pop_scope(&self) {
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

    pub(super) fn make_handle(&self, value: qjs::JSValue) -> *mut HandleSlot {
        let handle = Box::into_raw(Box::new(HandleSlot { value }));
        self.state.borrow_mut().handles.push(handle);
        handle
    }

    pub(super) fn make_handle_dup(&self, value: qjs::JSValue) -> *mut HandleSlot {
        let duplicate = unsafe { qjs::JS_DupValue(self.ctx, value) };
        self.make_handle(duplicate)
    }

    pub(super) fn value(handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
        if handle.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        Ok(unsafe { (*handle).value })
    }

    pub(super) fn result_handle(
        &self,
        result: *mut *mut HandleSlot,
        value: qjs::JSValue,
    ) -> Result<(), i32> {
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

    pub(super) fn capture_exception(&self) -> i32 {
        let exception = unsafe { qjs::JS_GetException(self.ctx) };
        self.set_pending_exception(exception);
        NAPI_PENDING_EXCEPTION
    }

    pub(super) fn set_pending_exception(&self, exception: qjs::JSValue) {
        let old = self.state.borrow_mut().pending_exception.replace(exception);
        if let Some(old) = old {
            unsafe {
                qjs::JS_FreeValue(self.ctx, old);
            }
        }
    }

    pub(super) fn take_pending_exception(&self) -> Option<qjs::JSValue> {
        self.state.borrow_mut().pending_exception.take()
    }

    pub(super) fn check_rc(&self, rc: c_int) -> Result<(), i32> {
        if rc < 0 {
            Err(self.capture_exception())
        } else {
            Ok(())
        }
    }

    pub(super) fn check_owned(&self, value: qjs::JSValue) -> Result<qjs::JSValue, i32> {
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
            Err(self.capture_exception())
        } else {
            Ok(value)
        }
    }

    pub(super) fn destroy(&self) {
        let hooks = std::mem::take(&mut self.state.borrow_mut().cleanup_hooks);
        for (hook, arg) in hooks.into_iter().rev() {
            if let Some(hook) = hook {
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
        self.state.borrow_mut().async_works.clear();
        let threadsafe_functions =
            std::mem::take(&mut self.state.borrow_mut().threadsafe_functions);
        for (_, tsfn) in threadsafe_functions {
            tsfn.destroy(self);
        }
        let external_buffers = std::mem::take(&mut self.state.borrow_mut().external_buffers);
        for buffer in external_buffers {
            if let Some(buffer) = buffer.upgrade() {
                buffer.borrow_mut().finalize();
            }
        }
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
            qjs::JS_FreeAtom(self.ctx, self.wrap_atom);
        }
        let function_ids = std::mem::take(&mut self.state.borrow_mut().function_ids);
        release_env_functions(self.ctx, function_ids);
    }
}

/// RAII guard that releases a `QuickJS` atom on drop.
pub(super) struct AtomGuard<'a> {
    ctx: *mut qjs::JSContext,
    atom: qjs::JSAtom,
    _marker: PhantomData<&'a NapiEnv>,
}

impl<'a> AtomGuard<'a> {
    pub(super) fn new(env: &'a NapiEnv, atom: qjs::JSAtom) -> Result<Self, i32> {
        if atom == 0 {
            Err(env.capture_exception())
        } else {
            Ok(Self {
                ctx: env.ctx,
                atom,
                _marker: PhantomData,
            })
        }
    }

    pub(super) fn from_cstr(env: &'a NapiEnv, name: *const c_char) -> Result<Self, i32> {
        if name.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let atom = unsafe { qjs::JS_NewAtom(env.ctx, name) };
        Self::new(env, atom)
    }

    pub(super) fn from_value(env: &'a NapiEnv, value: qjs::JSValue) -> Result<Self, i32> {
        let atom = unsafe { qjs::JS_ValueToAtom(env.ctx, value) };
        Self::new(env, atom)
    }

    pub(super) fn from_u32(env: &'a NapiEnv, index: u32) -> Result<Self, i32> {
        let atom = unsafe { qjs::JS_NewAtomUInt32(env.ctx, index) };
        Self::new(env, atom)
    }

    pub(super) const fn raw(&self) -> qjs::JSAtom {
        self.atom
    }
}

impl Drop for AtomGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            qjs::JS_FreeAtom(self.ctx, self.atom);
        }
    }
}

/// RAII guard that releases an owned `QuickJS` value unless ownership is transferred.
pub(super) struct OwnedValue<'a> {
    ctx: *mut qjs::JSContext,
    value: qjs::JSValue,
    _marker: PhantomData<&'a NapiEnv>,
}

impl<'a> OwnedValue<'a> {
    pub(super) const fn new(env: &'a NapiEnv, value: qjs::JSValue) -> Self {
        Self {
            ctx: env.ctx,
            value,
            _marker: PhantomData,
        }
    }

    pub(super) const fn raw(&self) -> qjs::JSValue {
        self.value
    }

    pub(super) const fn into_raw(self) -> qjs::JSValue {
        let value = self.value;
        std::mem::forget(self);
        value
    }
}

impl Drop for OwnedValue<'_> {
    fn drop(&mut self) {
        unsafe {
            qjs::JS_FreeValue(self.ctx, self.value);
        }
    }
}

pub(super) fn env_from_pointer(env: *mut NapiEnv) -> Option<&'static NapiEnv> {
    if env.is_null() {
        return None;
    }
    Some(unsafe { &*env })
}

pub(super) fn napi_call(env: *mut NapiEnv, body: impl FnOnce(&NapiEnv) -> Result<(), i32>) -> i32 {
    let Some(env) = env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    match body(env) {
        Ok(()) => NAPI_OK,
        Err(status) => status,
    }
}

pub(super) const fn require_out<T>(out: *mut T) -> Result<(), i32> {
    if out.is_null() {
        Err(NAPI_INVALID_ARG)
    } else {
        Ok(())
    }
}

pub(super) fn write_out<T>(out: *mut T, value: T) -> Result<(), i32> {
    require_out(out)?;
    unsafe {
        *out = value;
    }
    Ok(())
}

pub(super) fn qjs_len(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

pub(super) fn usize_len(length: u64) -> usize {
    usize::try_from(length).unwrap_or(usize::MAX)
}

pub(super) const fn c_bytes<'a>(pointer: *const c_char, length: usize) -> Result<&'a [u8], i32> {
    if pointer.is_null() {
        if length == 0 || length == NAPI_AUTO_LENGTH {
            return Ok(&[]);
        }
        return Err(NAPI_INVALID_ARG);
    }
    let length = if length == NAPI_AUTO_LENGTH {
        unsafe { CStr::from_ptr(pointer) }.to_bytes().len()
    } else {
        length
    };
    Ok(unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) })
}

pub(super) fn require_object(handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
    let value = NapiEnv::value(handle)?;
    if unsafe { qjs::JS_VALUE_GET_TAG(value) } != qjs::JS_TAG_OBJECT {
        return Err(NAPI_OBJECT_EXPECTED);
    }
    Ok(value)
}

pub(super) fn require_string(handle: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
    let value = NapiEnv::value(handle)?;
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag != qjs::JS_TAG_STRING && tag != qjs::JS_TAG_STRING_ROPE {
        return Err(NAPI_STRING_EXPECTED);
    }
    Ok(value)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_version(env: *mut NapiEnv, result: *mut u32) -> i32 {
    napi_call(env, |_| write_out(result, 8))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_open_handle_scope(
    env: *mut NapiEnv,
    result: *mut *mut NapiHandleScope,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        env.push_scope();
        let scope = Box::into_raw(Box::new(NapiHandleScope { env: env.ptr() }));
        write_out(result, scope)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_close_handle_scope(
    env: *mut NapiEnv,
    scope: *mut NapiHandleScope,
) -> i32 {
    napi_call(env, |env| {
        if scope.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let scope = unsafe { Box::from_raw(scope) };
        if scope.env != env.ptr() {
            return Err(NAPI_INVALID_ARG);
        }
        env.pop_scope();
        Ok(())
    })
}
