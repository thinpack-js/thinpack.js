use std::ffi::c_char;

use rquickjs::qjs;

use super::env::{
    HandleSlot, NAPI_AUTO_LENGTH, NapiEnv, OwnedValue, c_bytes, napi_call, qjs_len, require_out,
    write_out,
};

fn create_error_with_message(
    env: &NapiEnv,
    code: Option<qjs::JSValue>,
    message: qjs::JSValue,
) -> Result<qjs::JSValue, i32> {
    let error = OwnedValue::new(env, env.check_owned(unsafe { qjs::JS_NewError(env.ctx) })?);
    let message = unsafe { qjs::JS_DupValue(env.ctx, message) };
    let rc = unsafe { qjs::JS_SetPropertyStr(env.ctx, error.raw(), c"message".as_ptr(), message) };
    env.check_rc(rc)?;
    if let Some(code) = code {
        let duplicate = unsafe { qjs::JS_DupValue(env.ctx, code) };
        let rc =
            unsafe { qjs::JS_SetPropertyStr(env.ctx, error.raw(), c"code".as_ptr(), duplicate) };
        env.check_rc(rc)?;
    }
    Ok(error.into_raw())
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
    let global = OwnedValue::new(env, global);
    let constructor = unsafe { qjs::JS_GetPropertyStr(env.ctx, global.raw(), name) };
    drop(global);
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(constructor) } == qjs::JS_TAG_EXCEPTION {
        let exception = unsafe { qjs::JS_GetException(env.ctx) };
        unsafe {
            qjs::JS_FreeValue(env.ctx, exception);
        }
        return None;
    }
    let constructor = OwnedValue::new(env, constructor);
    let prototype =
        unsafe { qjs::JS_GetPropertyStr(env.ctx, constructor.raw(), c"prototype".as_ptr()) };
    drop(constructor);
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(prototype) } == qjs::JS_TAG_EXCEPTION {
        let exception = unsafe { qjs::JS_GetException(env.ctx) };
        unsafe {
            qjs::JS_FreeValue(env.ctx, exception);
        }
        return None;
    }
    Some(prototype)
}

fn throw_error_internal(
    env: &NapiEnv,
    kind: &str,
    code: Option<&[u8]>,
    message: &[u8],
) -> Result<(), i32> {
    let code = match code {
        Some(bytes) => Some(OwnedValue::new(
            env,
            env.check_owned(unsafe {
                qjs::JS_NewStringLen(env.ctx, bytes.as_ptr().cast(), qjs_len(bytes.len()))
            })?,
        )),
        None => None,
    };
    let message = OwnedValue::new(
        env,
        env.check_owned(unsafe {
            qjs::JS_NewStringLen(env.ctx, message.as_ptr().cast(), qjs_len(message.len()))
        })?,
    );
    let error = OwnedValue::new(env, env.check_owned(unsafe { qjs::JS_NewError(env.ctx) })?);
    if kind != "Error" {
        let name = if kind == "TypeError" {
            c"TypeError".as_ptr()
        } else {
            c"RangeError".as_ptr()
        };
        if let Some(prototype) = type_prototype(env, name) {
            let prototype = OwnedValue::new(env, prototype);
            let rc = unsafe { qjs::JS_SetPrototype(env.ctx, error.raw(), prototype.raw()) };
            env.check_rc(rc)?;
        }
    }
    let rc = unsafe {
        qjs::JS_SetPropertyStr(
            env.ctx,
            error.raw(),
            c"message".as_ptr(),
            message.into_raw(),
        )
    };
    env.check_rc(rc)?;
    if let Some(code) = code {
        let rc = unsafe {
            qjs::JS_SetPropertyStr(env.ctx, error.raw(), c"code".as_ptr(), code.into_raw())
        };
        env.check_rc(rc)?;
    }
    env.set_pending_exception(error.into_raw());
    Ok(())
}

fn throw_c_error(
    env: *mut NapiEnv,
    kind: &str,
    code: *const c_char,
    message: *const c_char,
) -> i32 {
    napi_call(env, |env| {
        let code = if code.is_null() {
            None
        } else {
            Some(c_bytes(code, NAPI_AUTO_LENGTH)?)
        };
        let message = c_bytes(message, NAPI_AUTO_LENGTH).unwrap_or(b"");
        throw_error_internal(env, kind, code, message)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_throw(env: *mut NapiEnv, error: *mut HandleSlot) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(error)?;
        let duplicate = unsafe { qjs::JS_DupValue(env.ctx, raw) };
        env.set_pending_exception(duplicate);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_throw_error(
    env: *mut NapiEnv,
    code: *const c_char,
    message: *const c_char,
) -> i32 {
    throw_c_error(env, "Error", code, message)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_throw_type_error(
    env: *mut NapiEnv,
    code: *const c_char,
    message: *const c_char,
) -> i32 {
    throw_c_error(env, "TypeError", code, message)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_throw_range_error(
    env: *mut NapiEnv,
    code: *const c_char,
    message: *const c_char,
) -> i32 {
    throw_c_error(env, "RangeError", code, message)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_error(
    env: *mut NapiEnv,
    code: *mut HandleSlot,
    message: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let message_raw = NapiEnv::value(message)?;
        let code_raw = if code.is_null() {
            None
        } else {
            let value = NapiEnv::value(code)?;
            let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
            (tag != qjs::JS_TAG_UNDEFINED && tag != qjs::JS_TAG_NULL).then_some(value)
        };
        let error = create_error_with_message(env, code_raw, message_raw)?;
        env.result_handle(result, error)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_is_error(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |_| {
        let raw = NapiEnv::value(value)?;
        write_out(result, unsafe { qjs::JS_IsError(raw) })
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_is_exception_pending(env: *mut NapiEnv, result: *mut bool) -> i32 {
    napi_call(env, |env| {
        write_out(result, env.state.borrow().pending_exception.is_some())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_and_clear_last_exception(
    env: *mut NapiEnv,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        if let Some(exception) = env.take_pending_exception() {
            return env.result_handle(result, exception);
        }
        write_out(result, env.make_handle(qjs::JS_UNDEFINED))
    })
}
