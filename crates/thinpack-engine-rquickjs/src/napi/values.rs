use std::borrow::Cow;
use std::ffi::{c_char, c_int};
use std::ptr;

use rquickjs::qjs;

use super::env::{
    HandleSlot, NAPI_BIGINT, NAPI_BOOLEAN, NAPI_BOOLEAN_EXPECTED, NAPI_FUNCTION, NAPI_NULL,
    NAPI_NUMBER, NAPI_NUMBER_EXPECTED, NAPI_OBJECT, NAPI_STRING, NAPI_SYMBOL, NAPI_UNDEFINED,
    NapiEnv, c_bytes, napi_call, qjs_len, require_out, require_string, usize_len, write_out,
};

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

fn make_string(env: &NapiEnv, bytes: &[u8]) -> Result<qjs::JSValue, i32> {
    let value = if bytes.is_empty() {
        unsafe { qjs::JS_NewStringLen(env.ctx, c"".as_ptr(), 0) }
    } else {
        unsafe { qjs::JS_NewStringLen(env.ctx, bytes.as_ptr().cast(), qjs_len(bytes.len())) }
    };
    env.check_owned(value)
}

fn get_number_value<T>(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut T,
    convert: impl FnOnce(*mut qjs::JSContext, qjs::JSValue) -> (c_int, T),
) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(value)?;
        require_out(result)?;
        let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) };
        if tag != qjs::JS_TAG_INT && tag != qjs::JS_TAG_FLOAT64 {
            return Err(NAPI_NUMBER_EXPECTED);
        }
        let (rc, output) = convert(env.ctx, raw);
        env.check_rc(rc)?;
        write_out(result, output)
    })
}

fn coerce_value(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
    coerce: unsafe extern "C" fn(*mut qjs::JSContext, qjs::JSValue) -> qjs::JSValue,
) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(value)?;
        let converted = env.check_owned(unsafe { coerce(env.ctx, raw) })?;
        env.result_handle(result, converted)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_undefined(
    env: *mut NapiEnv,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        write_out(result, env.make_handle(qjs::JS_UNDEFINED))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_null(env: *mut NapiEnv, result: *mut *mut HandleSlot) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        write_out(result, env.make_handle(qjs::JS_NULL))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_global(env: *mut NapiEnv, result: *mut *mut HandleSlot) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let global = env.check_owned(unsafe { qjs::JS_GetGlobalObject(env.ctx) })?;
        env.result_handle(result, global)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_boolean(
    env: *mut NapiEnv,
    value: bool,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let raw = if value { qjs::JS_TRUE } else { qjs::JS_FALSE };
        write_out(result, env.make_handle(raw))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_int32(
    env: *mut NapiEnv,
    value: i32,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        write_out(
            result,
            env.make_handle(qjs::JS_MKVAL(qjs::JS_TAG_INT, value)),
        )
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_uint32(
    env: *mut NapiEnv,
    value: u32,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let raw = i32::try_from(value).map_or_else(
            |_| qjs::JS_NewFloat64(f64::from(value)),
            |value| qjs::JS_MKVAL(qjs::JS_TAG_INT, value),
        );
        write_out(result, env.make_handle(raw))
    })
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
    napi_call(env, |env| {
        require_out(result)?;
        let raw = i32::try_from(value).map_or_else(
            |_| qjs::JS_NewFloat64(value as f64),
            |value| qjs::JS_MKVAL(qjs::JS_TAG_INT, value),
        );
        write_out(result, env.make_handle(raw))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_double(
    env: *mut NapiEnv,
    value: f64,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        write_out(result, env.make_handle(qjs::JS_NewFloat64(value)))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_string_utf8(
    env: *mut NapiEnv,
    string: *const c_char,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let bytes = c_bytes(string, length)?;
        let value = make_string(env, bytes)?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_string_latin1(
    env: *mut NapiEnv,
    string: *const c_char,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let bytes = c_bytes(string, length)?;
        let text = bytes
            .iter()
            .map(|&byte| char::from(byte))
            .collect::<String>();
        let value = make_string(env, text.as_bytes())?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_typeof(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut i32,
) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(value)?;
        write_out(result, value_type(env, raw))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_strict_equals(
    env: *mut NapiEnv,
    lhs: *mut HandleSlot,
    rhs: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let lhs = NapiEnv::value(lhs)?;
        let rhs = NapiEnv::value(rhs)?;
        write_out(result, unsafe { qjs::JS_IsStrictEqual(env.ctx, lhs, rhs) })
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_bool(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |_| {
        let raw = NapiEnv::value(value)?;
        require_out(result)?;
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } != qjs::JS_TAG_BOOL {
            return Err(NAPI_BOOLEAN_EXPECTED);
        }
        write_out(result, unsafe { qjs::JS_VALUE_GET_BOOL(raw) })
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_int32(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut i32,
) -> i32 {
    get_number_value(env, value, result, |ctx, raw| {
        let mut output = 0_i32;
        let rc = unsafe { qjs::JS_ToInt32(ctx, &raw mut output, raw) };
        (rc, output)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_uint32(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut u32,
) -> i32 {
    get_number_value(env, value, result, |ctx, raw| {
        let mut output = 0_i32;
        let rc = unsafe { qjs::JS_ToInt32(ctx, &raw mut output, raw) };
        (rc, output.cast_unsigned())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_int64(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut i64,
) -> i32 {
    get_number_value(env, value, result, |ctx, raw| {
        let mut output = 0_i64;
        let rc = unsafe { qjs::JS_ToInt64(ctx, &raw mut output, raw) };
        (rc, output)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_double(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut f64,
) -> i32 {
    get_number_value(env, value, result, |ctx, raw| {
        let mut output = 0_f64;
        let rc = unsafe { qjs::JS_ToFloat64(ctx, &raw mut output, raw) };
        (rc, output)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_string_utf8(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    buffer: *mut c_char,
    buffer_size: usize,
    result: *mut usize,
) -> i32 {
    napi_call(env, |env| {
        let raw = require_string(value)?;
        let mut raw_length = 0_u64;
        let pointer = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut raw_length, raw, false) };
        if pointer.is_null() {
            return Err(env.capture_exception());
        }
        let length = usize_len(raw_length);
        let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) };
        let text = std::str::from_utf8(bytes).map_or_else(
            |_| Cow::Owned(crate::convert::wtf8_to_string(bytes)),
            Cow::Borrowed,
        );
        let written = if buffer.is_null() {
            text.len()
        } else if buffer_size == 0 {
            0
        } else {
            let copied = text.floor_char_boundary(buffer_size - 1);
            unsafe {
                ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast::<u8>(), copied);
                *buffer.add(copied) = 0;
            }
            copied
        };
        if !result.is_null() {
            unsafe {
                *result = written;
            }
        }
        unsafe {
            qjs::JS_FreeCString(env.ctx, pointer);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_string_latin1(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    buffer: *mut c_char,
    buffer_size: usize,
    result: *mut usize,
) -> i32 {
    napi_call(env, |env| {
        let raw = require_string(value)?;
        let mut raw_length = 0_u64;
        let pointer = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut raw_length, raw, false) };
        if pointer.is_null() {
            return Err(env.capture_exception());
        }
        let length = usize_len(raw_length);
        let utf8 = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) };
        let text = String::from_utf8_lossy(utf8);
        let written = if buffer.is_null() {
            text.chars().count()
        } else if buffer_size == 0 {
            0
        } else {
            let mut copied = 0_usize;
            for ch in text.chars().take(buffer_size - 1) {
                let byte = u8::try_from(u32::from(ch)).unwrap_or(b'?');
                unsafe {
                    *buffer.cast::<u8>().add(copied) = byte;
                }
                copied += 1;
            }
            unsafe {
                *buffer.add(copied) = 0;
            }
            copied
        };
        if !result.is_null() {
            unsafe {
                *result = written;
            }
        }
        unsafe {
            qjs::JS_FreeCString(env.ctx, pointer);
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_coerce_to_string(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    coerce_value(env, value, result, qjs::JS_ToString)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_coerce_to_number(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    coerce_value(env, value, result, qjs::JS_ToNumber)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_coerce_to_bool(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(value)?;
        require_out(result)?;
        let converted = unsafe { qjs::JS_ToBool(env.ctx, raw) };
        env.check_rc(converted)?;
        let boolean = if converted == 0 {
            qjs::JS_FALSE
        } else {
            qjs::JS_TRUE
        };
        write_out(result, env.make_handle(boolean))
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_coerce_to_object(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    coerce_value(env, value, result, qjs::JS_ToObject)
}
