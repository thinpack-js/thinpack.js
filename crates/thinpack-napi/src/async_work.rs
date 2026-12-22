use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr;

use rquickjs::qjs;
use rustc_hash::FxHashSet;

use super::env::{
    AsyncContextState, AsyncWork, Deferred, HandleSlot, NAPI_CALLBACK_SCOPE_MISMATCH,
    NAPI_FUNCTION_EXPECTED, NAPI_INVALID_ARG, NAPI_OK, NAPI_PENDING_EXCEPTION, NapiAsyncComplete,
    NapiAsyncExecute, NapiEnv, napi_call, require_object, require_out, require_string, write_out,
};

thread_local! {
    static ASYNC_CLEANUP_HOOKS: RefCell<FxHashSet<usize>> =
        RefCell::new(FxHashSet::default());
}

fn settle_deferred(
    env: &NapiEnv,
    deferred: *mut Deferred,
    value: *mut HandleSlot,
    resolve: bool,
) -> Result<(), i32> {
    if deferred.is_null() {
        return Err(NAPI_INVALID_ARG);
    }
    let raw = NapiEnv::value(value)?;
    let entry = env
        .state
        .borrow_mut()
        .deferreds
        .remove(&(deferred as usize))
        .ok_or(NAPI_INVALID_ARG)?;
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
    let result = env.check_owned(result)?;
    unsafe {
        qjs::JS_FreeValue(env.ctx, result);
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_promise(
    env: *mut NapiEnv,
    deferred_result: *mut *mut Deferred,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(deferred_result)?;
        require_out(result)?;
        let mut resolving = [qjs::JS_UNDEFINED, qjs::JS_UNDEFINED];
        let promise = env.check_owned(unsafe {
            qjs::JS_NewPromiseCapability(env.ctx, resolving.as_mut_ptr())
        })?;
        let mut deferred = Box::new(Deferred {
            resolve: resolving[0],
            reject: resolving[1],
        });
        let pointer = (&raw mut *deferred).cast::<Deferred>();
        env.state
            .borrow_mut()
            .deferreds
            .insert(pointer as usize, deferred);
        unsafe {
            *deferred_result = pointer;
            *result = env.make_handle(promise);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_resolve_deferred(
    env: *mut NapiEnv,
    deferred: *mut Deferred,
    resolution: *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| settle_deferred(env, deferred, resolution, true))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_reject_deferred(
    env: *mut NapiEnv,
    deferred: *mut Deferred,
    rejection: *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| settle_deferred(env, deferred, rejection, false))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_async_work(
    env: *mut NapiEnv,
    resource: *mut HandleSlot,
    name: *mut HandleSlot,
    execute: NapiAsyncExecute,
    complete: NapiAsyncComplete,
    data: *mut c_void,
    result: *mut *mut AsyncWork,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let _ = (resource, name);
        let mut work = Box::new(AsyncWork {
            execute,
            complete,
            data,
        });
        let pointer = (&raw mut *work).cast::<AsyncWork>();
        env.state
            .borrow_mut()
            .async_works
            .insert(pointer as usize, work);
        write_out(result, pointer)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_queue_async_work(env: *mut NapiEnv, work: *mut AsyncWork) -> i32 {
    napi_call(env, |env| {
        if work.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let (execute, complete, data) = env
            .state
            .borrow()
            .async_works
            .get(&(work as usize))
            .map(|work| (work.execute, work.complete, work.data))
            .ok_or(NAPI_INVALID_ARG)?;
        let env_ptr = env.ptr();
        if let Some(execute) = execute {
            unsafe { execute(env_ptr, data) };
        }
        let complete_status = if env.state.borrow().pending_exception.is_some() {
            NAPI_PENDING_EXCEPTION
        } else {
            NAPI_OK
        };
        if let Some(complete) = complete {
            unsafe { complete(env_ptr, complete_status, data) };
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_delete_async_work(env: *mut NapiEnv, work: *mut AsyncWork) -> i32 {
    napi_call(env, |env| {
        if work.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        env.state
            .borrow_mut()
            .async_works
            .remove(&(work as usize))
            .ok_or(NAPI_INVALID_ARG)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_cancel_async_work(env: *mut NapiEnv, work: *mut AsyncWork) -> i32 {
    napi_call(env, |env| {
        if work.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        // Queued work executes before `napi_queue_async_work` returns, so
        // cancellation only needs to validate the live work handle.
        env.state
            .borrow()
            .async_works
            .get(&(work as usize))
            .ok_or(NAPI_INVALID_ARG)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_is_promise(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |_| {
        require_out(result)?;
        let raw = NapiEnv::value(value)?;
        write_out(result, unsafe { qjs::JS_IsPromise(raw) })
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_async_init(
    env: *mut NapiEnv,
    async_resource: *mut HandleSlot,
    async_resource_name: *mut HandleSlot,
    result: *mut *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        if !async_resource.is_null() {
            require_object(async_resource)?;
        }
        require_string(async_resource_name)?;
        let context = Box::new(AsyncContextState { _env: env.ptr() });
        let pointer = ptr::from_ref(Box::as_ref(&context))
            .cast_mut()
            .cast::<c_void>();
        env.state
            .borrow_mut()
            .async_contexts
            .insert(pointer as usize, context);
        write_out(result, pointer)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_async_destroy(env: *mut NapiEnv, async_context: *mut c_void) -> i32 {
    napi_call(env, |env| {
        if async_context.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        env.state
            .borrow_mut()
            .async_contexts
            .remove(&(async_context as usize))
            .ok_or(NAPI_INVALID_ARG)?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_make_callback(
    env: *mut NapiEnv,
    async_context: *mut c_void,
    recv: *mut HandleSlot,
    func: *mut HandleSlot,
    argc: usize,
    argument_values: *const *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        if !async_context.is_null()
            && !env
                .state
                .borrow()
                .async_contexts
                .contains_key(&(async_context as usize))
        {
            return Err(NAPI_INVALID_ARG);
        }
        let recv = require_object(recv)?;
        let func = NapiEnv::value(func)?;
        if !unsafe { qjs::JS_IsFunction(env.ctx, func) } {
            return Err(NAPI_FUNCTION_EXPECTED);
        }
        if argc > 0 && argument_values.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let mut arguments = Vec::with_capacity(argc);
        if argc > 0 {
            for &handle in unsafe { std::slice::from_raw_parts(argument_values, argc) } {
                arguments.push(NapiEnv::value(handle)?);
            }
        }
        let argc = i32::try_from(arguments.len()).map_err(|_| NAPI_INVALID_ARG)?;
        let value = env.check_owned(unsafe {
            qjs::JS_Call(env.ctx, func, recv, argc, arguments.as_mut_ptr())
        })?;
        if result.is_null() {
            unsafe {
                qjs::JS_FreeValue(env.ctx, value);
            }
            Ok(())
        } else {
            env.result_handle(result, value)
        }
    })
}

pub(crate) struct NapiCallbackScope {
    env: *mut NapiEnv,
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_open_callback_scope(
    env: *mut NapiEnv,
    _resource_object: *mut HandleSlot,
    async_context: *mut c_void,
    result: *mut *mut NapiCallbackScope,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        if async_context.is_null()
            || !env
                .state
                .borrow()
                .async_contexts
                .contains_key(&(async_context as usize))
        {
            return Err(NAPI_INVALID_ARG);
        }
        env.state.borrow_mut().callback_scopes += 1;
        let scope = Box::into_raw(Box::new(NapiCallbackScope { env: env.ptr() }));
        write_out(result, scope)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_close_callback_scope(
    env: *mut NapiEnv,
    scope: *mut NapiCallbackScope,
) -> i32 {
    napi_call(env, |env| {
        if scope.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let scope = unsafe { Box::from_raw(scope) };
        if scope.env != env.ptr() {
            return Err(NAPI_INVALID_ARG);
        }
        let mut state = env.state.borrow_mut();
        if state.callback_scopes == 0 {
            return Err(NAPI_CALLBACK_SCOPE_MISMATCH);
        }
        state.callback_scopes -= 1;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_add_async_cleanup_hook(
    env: *mut NapiEnv,
    hook: super::env::NapiAsyncCleanupHook,
    arg: *mut c_void,
    remove_handle: *mut *mut c_void,
) -> i32 {
    napi_call(env, |env| {
        let Some(hook) = hook else {
            return Err(NAPI_INVALID_ARG);
        };
        let entry = Box::new(super::env::AsyncCleanupHookEntry {
            env: env.ptr(),
            hook: Some(hook),
            arg,
        });
        let pointer = ptr::from_ref(Box::as_ref(&entry))
            .cast_mut()
            .cast::<c_void>();
        let key = pointer as usize;
        env.state
            .borrow_mut()
            .async_cleanup_hooks
            .insert(key, entry);
        ASYNC_CLEANUP_HOOKS.with(|hooks| {
            hooks.borrow_mut().insert(key);
        });
        if !remove_handle.is_null() {
            unsafe {
                *remove_handle = pointer;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_remove_async_cleanup_hook(remove_handle: *mut c_void) -> i32 {
    if remove_handle.is_null() {
        return NAPI_INVALID_ARG;
    }
    let key = remove_handle as usize;
    let is_registered = ASYNC_CLEANUP_HOOKS.with(|hooks| hooks.borrow().contains(&key));
    if !is_registered {
        return NAPI_INVALID_ARG;
    }
    // SAFETY: `key` is registered in `ASYNC_CLEANUP_HOOKS`, so `remove_handle`
    // points to a live `AsyncCleanupHookEntry` owned by `async_cleanup_hooks`
    // or detached by environment teardown awaiting removal.
    let handle = remove_handle.cast::<super::env::AsyncCleanupHookEntry>();
    let env_ptr = unsafe { (*handle).env };
    if env_ptr.is_null() {
        // Environment teardown already ran the hook and detached this handle.
        ASYNC_CLEANUP_HOOKS.with(|hooks| {
            hooks.borrow_mut().remove(&key);
        });
        drop(unsafe { Box::from_raw(handle) });
        return NAPI_OK;
    }
    let Some(env) = super::env::env_from_pointer(env_ptr) else {
        return NAPI_INVALID_ARG;
    };
    let removed = env
        .state
        .borrow_mut()
        .async_cleanup_hooks
        .remove(&key)
        .is_some();
    if removed {
        ASYNC_CLEANUP_HOOKS.with(|hooks| {
            hooks.borrow_mut().remove(&key);
        });
        env.record_status(NAPI_OK);
        NAPI_OK
    } else {
        env.record_status(NAPI_INVALID_ARG);
        NAPI_INVALID_ARG
    }
}
