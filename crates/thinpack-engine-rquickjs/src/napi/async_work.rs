use std::ffi::c_void;

use rquickjs::qjs;

use super::env::{
    AsyncWork, Deferred, HandleSlot, NAPI_INVALID_ARG, NAPI_OK, NAPI_PENDING_EXCEPTION,
    NapiAsyncComplete, NapiAsyncExecute, NapiEnv, napi_call, require_out, write_out,
};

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
