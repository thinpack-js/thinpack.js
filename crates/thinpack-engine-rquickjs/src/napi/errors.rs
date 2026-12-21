use std::ffi::{CStr, c_char};

use rquickjs::qjs;

use super::env::{
    HandleSlot, NAPI_AUTO_LENGTH, NAPI_INVALID_ARG, NAPI_OK, NAPI_STRING_EXPECTED, NapiEnv,
    NapiExtendedErrorInfo, OwnedValue, c_bytes, napi_call, qjs_len, require_out, require_string,
    write_out,
};

fn error_type_name(kind: &str) -> Option<&'static CStr> {
    match kind {
        "TypeError" => Some(c"TypeError"),
        "RangeError" => Some(c"RangeError"),
        "SyntaxError" => Some(c"SyntaxError"),
        _ => None,
    }
}

fn create_error_value(
    env: &NapiEnv,
    kind: &str,
    code: Option<qjs::JSValue>,
    message: qjs::JSValue,
) -> Result<qjs::JSValue, i32> {
    let error = OwnedValue::new(env, env.check_owned(unsafe { qjs::JS_NewError(env.ctx) })?);
    if let Some(name) = error_type_name(kind)
        && let Some(prototype) = type_prototype(env, name.as_ptr())
    {
        let prototype = OwnedValue::new(env, prototype);
        let rc = unsafe { qjs::JS_SetPrototype(env.ctx, error.raw(), prototype.raw()) };
        env.check_rc(rc)?;
    }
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

fn create_error_from_handles(
    env: *mut NapiEnv,
    kind: &str,
    code: *mut HandleSlot,
    message: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let message = require_string(message)?;
        let code = if code.is_null() {
            None
        } else {
            let value = NapiEnv::value(code)?;
            let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
            if tag == qjs::JS_TAG_UNDEFINED || tag == qjs::JS_TAG_NULL {
                None
            } else if tag == qjs::JS_TAG_STRING || tag == qjs::JS_TAG_STRING_ROPE {
                Some(value)
            } else {
                return Err(NAPI_STRING_EXPECTED);
            }
        };
        let error = create_error_value(env, kind, code, message)?;
        env.result_handle(result, error)
    })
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

pub(super) fn throw_error_internal(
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
    let error = create_error_value(env, kind, code.as_ref().map(OwnedValue::raw), message.raw())?;
    // `create_error_value` duplicates message/code; release the temporary strings.
    drop(code);
    drop(message);
    env.set_pending_exception(error);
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
    create_error_from_handles(env, "Error", code, message, result)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_type_error(
    env: *mut NapiEnv,
    code: *mut HandleSlot,
    message: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    create_error_from_handles(env, "TypeError", code, message, result)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_range_error(
    env: *mut NapiEnv,
    code: *mut HandleSlot,
    message: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    create_error_from_handles(env, "RangeError", code, message, result)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_create_syntax_error(
    env: *mut NapiEnv,
    code: *mut HandleSlot,
    message: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    create_error_from_handles(env, "SyntaxError", code, message, result)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_throw_syntax_error(
    env: *mut NapiEnv,
    code: *const c_char,
    message: *const c_char,
) -> i32 {
    throw_c_error(env, "SyntaxError", code, message)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_last_error_info(
    env: *mut NapiEnv,
    result: *mut *const NapiExtendedErrorInfo,
) -> i32 {
    let Some(env) = super::env::env_from_pointer(env) else {
        return NAPI_INVALID_ARG;
    };
    if result.is_null() {
        env.record_status(NAPI_INVALID_ARG);
        return NAPI_INVALID_ARG;
    }
    let pointer = env.prepare_last_error_info();
    unsafe {
        *result = pointer;
    }
    NAPI_OK
}

const fn fatal_bytes<'a>(pointer: *const c_char, length: usize) -> &'a [u8] {
    if pointer.is_null() {
        return &[];
    }
    let length = if length == NAPI_AUTO_LENGTH {
        unsafe { CStr::from_ptr(pointer) }.to_bytes().len()
    } else {
        length
    };
    unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_fatal_error(
    location: *const c_char,
    location_len: usize,
    message: *const c_char,
    message_len: usize,
) {
    let location = String::from_utf8_lossy(fatal_bytes(location, location_len));
    let message = String::from_utf8_lossy(fatal_bytes(message, message_len));
    eprintln!("Node-API fatal error: {location}: {message}");
    std::process::abort();
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_fatal_exception(env: *mut NapiEnv, error: *mut HandleSlot) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(error)?;
        let duplicate = unsafe { qjs::JS_DupValue(env.ctx, raw) };
        env.set_pending_exception(duplicate);
        Ok(())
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
