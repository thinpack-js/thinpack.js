use std::ffi::{c_int, c_void};
use std::ptr;

use rquickjs::qjs;

use super::env::env_from_pointer;
use super::env::{
    HandleSlot, NAPI_FUNCTION_EXPECTED, NAPI_INVALID_ARG, NAPI_OK, NapiEnv, NapiFinalize,
    napi_call, require_out,
};

pub(crate) type NapiThreadsafeCallJs =
    Option<unsafe extern "C" fn(*mut NapiEnv, *mut HandleSlot, *mut c_void, *mut c_void)>;

pub(super) struct ThreadsafeFunction {
    env: *mut NapiEnv,
    callback: qjs::JSValue,
    has_callback: bool,
    call_js: NapiThreadsafeCallJs,
    context: *mut c_void,
    thread_count: usize,
    finalize: NapiFinalize,
    finalize_data: *mut c_void,
    finalize_hint: *mut c_void,
}

impl ThreadsafeFunction {
    pub(super) fn destroy(self, env: &NapiEnv) {
        if let Some(finalize) = self.finalize {
            unsafe {
                finalize(env.ptr(), self.finalize_data, self.finalize_hint);
            }
        }
        if self.has_callback {
            unsafe {
                qjs::JS_FreeValue(env.ctx, self.callback);
            }
        }
    }
}

const fn tsfn_env(env: *mut NapiEnv) -> Option<*mut NapiEnv> {
    if env.is_null() {
        return None;
    }
    Some(env)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_threadsafe_function(
    env: *mut NapiEnv,
    func: *mut HandleSlot,
    async_resource: *mut HandleSlot,
    async_resource_name: *mut HandleSlot,
    max_queue_size: usize,
    initial_thread_count: usize,
    thread_finalize_data: *mut c_void,
    finalize_cb: NapiFinalize,
    context: *mut c_void,
    call_js_cb: NapiThreadsafeCallJs,
    result: *mut *mut c_void,
) -> i32 {
    let _ = (async_resource, async_resource_name, max_queue_size);
    napi_call(env, |env| {
        require_out(result)?;
        if initial_thread_count == 0 {
            return Err(NAPI_INVALID_ARG);
        }
        let (callback, has_callback) = if func.is_null() {
            (qjs::JS_UNDEFINED, false)
        } else {
            let raw = NapiEnv::value(func)?;
            if !unsafe { qjs::JS_IsFunction(env.ctx, raw) } {
                return Err(NAPI_FUNCTION_EXPECTED);
            }
            (raw, true)
        };
        if call_js_cb.is_none() && !has_callback {
            return Err(NAPI_INVALID_ARG);
        }
        let callback = if has_callback {
            unsafe { qjs::JS_DupValue(env.ctx, callback) }
        } else {
            qjs::JS_UNDEFINED
        };
        let mut tsfn = Box::new(ThreadsafeFunction {
            env: env.ptr(),
            callback,
            has_callback,
            call_js: call_js_cb,
            context,
            thread_count: initial_thread_count,
            finalize: finalize_cb,
            finalize_data: thread_finalize_data,
            finalize_hint: ptr::null_mut(),
        });
        let pointer = (&raw mut *tsfn)
            .cast::<ThreadsafeFunction>()
            .cast::<c_void>();
        env.state
            .borrow_mut()
            .threadsafe_functions
            .insert(pointer as usize, tsfn);
        unsafe {
            *result = pointer;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_call_threadsafe_function(
    func: *mut c_void,
    data: *mut c_void,
    mode: c_int,
) -> i32 {
    let _ = mode;
    if func.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: the addon must keep a live threadsafe-function pointer until it
    // releases it; the field read below does not touch JS state.
    let env_ptr = unsafe { (*func.cast::<ThreadsafeFunction>()).env };
    let Some(env_ptr) = tsfn_env(env_ptr) else {
        return NAPI_INVALID_ARG;
    };
    let Some(env) = env_from_pointer(env_ptr) else {
        return NAPI_INVALID_ARG;
    };
    let (call_js, context, has_callback, callback) = {
        let state = env.state.borrow();
        let Some(tsfn) = state.threadsafe_functions.get(&(func as usize)) else {
            env.record_status(NAPI_INVALID_ARG);
            return NAPI_INVALID_ARG;
        };
        (tsfn.call_js, tsfn.context, tsfn.has_callback, tsfn.callback)
    };
    env.push_scope();
    if let Some(call_js) = call_js {
        let handle = if has_callback {
            env.make_handle_dup(callback)
        } else {
            ptr::null_mut()
        };
        unsafe {
            call_js(env_ptr, handle, context, data);
        }
    } else if has_callback {
        let result =
            unsafe { qjs::JS_Call(env.ctx, callback, qjs::JS_UNDEFINED, 0, ptr::null_mut()) };
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result) } == qjs::JS_TAG_EXCEPTION {
            let exception = unsafe { qjs::JS_GetException(env.ctx) };
            env.set_pending_exception(exception);
        } else {
            unsafe {
                qjs::JS_FreeValue(env.ctx, result);
            }
        }
    }
    env.pop_scope();
    env.record_status(NAPI_OK);
    NAPI_OK
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_unref_threadsafe_function(
    env: *mut NapiEnv,
    func: *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        if func.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        if env
            .state
            .borrow()
            .threadsafe_functions
            .contains_key(&(func as usize))
        {
            Ok(())
        } else {
            Err(NAPI_INVALID_ARG)
        }
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_release_threadsafe_function(func: *mut c_void, mode: c_int) -> i32 {
    if func.is_null() {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: the addon must pass a live threadsafe-function pointer here.
    let env_ptr = unsafe { (*func.cast::<ThreadsafeFunction>()).env };
    let Some(env_ptr) = tsfn_env(env_ptr) else {
        return NAPI_INVALID_ARG;
    };
    let Some(env) = env_from_pointer(env_ptr) else {
        return NAPI_INVALID_ARG;
    };
    let key = func as usize;
    let removed = {
        let mut state = env.state.borrow_mut();
        let Some(tsfn) = state.threadsafe_functions.get_mut(&key) else {
            return NAPI_INVALID_ARG;
        };
        // `napi_tsfn_release` is 0 and `napi_tsfn_abort` is 1.
        if mode == 0 {
            tsfn.thread_count = tsfn.thread_count.saturating_sub(1);
        }
        if mode != 0 || tsfn.thread_count == 0 {
            state.threadsafe_functions.remove(&key)
        } else {
            None
        }
    };
    if let Some(tsfn) = removed {
        tsfn.destroy(env);
    }
    NAPI_OK
}

fn tsfn_env_and_state(func: *mut c_void) -> Option<(&'static NapiEnv, *mut NapiEnv)> {
    if func.is_null() {
        return None;
    }
    // SAFETY: the addon must keep a live threadsafe-function pointer until it
    // releases it; this reads only the immutable env back-pointer.
    let env_ptr = unsafe { (*func.cast::<ThreadsafeFunction>()).env };
    let env_ptr = tsfn_env(env_ptr)?;
    let env = env_from_pointer(env_ptr)?;
    Some((env, env_ptr))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_threadsafe_function_context(
    func: *mut c_void,
    result: *mut *mut c_void,
) -> i32 {
    let Some((env, _)) = tsfn_env_and_state(func) else {
        return NAPI_INVALID_ARG;
    };
    let status = (|| {
        if result.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let state = env.state.borrow();
        let Some(tsfn) = state.threadsafe_functions.get(&(func as usize)) else {
            return Err(NAPI_INVALID_ARG);
        };
        unsafe {
            *result = tsfn.context;
        }
        Ok(())
    })();
    match status {
        Ok(()) => {
            env.record_status(NAPI_OK);
            NAPI_OK
        }
        Err(code) => {
            env.record_status(code);
            code
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_acquire_threadsafe_function(func: *mut c_void) -> i32 {
    let Some((env, _)) = tsfn_env_and_state(func) else {
        return NAPI_INVALID_ARG;
    };
    let status = {
        let mut state = env.state.borrow_mut();
        if let Some(tsfn) = state.threadsafe_functions.get_mut(&(func as usize)) {
            tsfn.thread_count = tsfn.thread_count.saturating_add(1);
            Ok(())
        } else {
            Err(NAPI_INVALID_ARG)
        }
    };
    match status {
        Ok(()) => {
            env.record_status(NAPI_OK);
            NAPI_OK
        }
        Err(code) => {
            env.record_status(code);
            code
        }
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_ref_threadsafe_function(
    env_ptr: *mut NapiEnv,
    func: *mut c_void,
) -> i32 {
    napi_call(env_ptr, |env| {
        if func.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        if env
            .state
            .borrow()
            .threadsafe_functions
            .contains_key(&(func as usize))
        {
            Ok(())
        } else {
            Err(NAPI_INVALID_ARG)
        }
    })
}
