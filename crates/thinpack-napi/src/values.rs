use std::borrow::Cow;
use std::ffi::{c_char, c_int, c_void};
use std::fmt::Write as _;
use std::ptr;

use rquickjs::qjs;

use super::env::{
    HandleSlot, NAPI_BIGINT, NAPI_BIGINT_EXPECTED, NAPI_BOOLEAN, NAPI_BOOLEAN_EXPECTED,
    NAPI_DATE_EXPECTED, NAPI_EXTERNAL, NAPI_FUNCTION, NAPI_GENERIC_FAILURE, NAPI_INVALID_ARG,
    NAPI_NULL, NAPI_NUMBER, NAPI_NUMBER_EXPECTED, NAPI_OBJECT, NAPI_STRING, NAPI_SYMBOL,
    NAPI_UNDEFINED, NapiEnv, NapiFinalize, OwnedValue, c_bytes, napi_call, qjs_len, require_out,
    require_string, usize_len, write_out,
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
            if unsafe { qjs::JS_GetClassID(value) } == env.value_class {
                NAPI_EXTERNAL
            } else if unsafe { qjs::JS_IsFunction(env.ctx, value) } {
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
        let text = std::str::from_utf8(bytes)
            .map_or_else(|_| Cow::Owned(crate::wtf8_to_string(bytes)), Cow::Borrowed);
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

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_symbol(
    env: *mut NapiEnv,
    description: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let value = if description.is_null() {
            unsafe { qjs::JS_NewSymbol(env.ctx, ptr::null(), false) }
        } else {
            let raw = require_string(description)?;
            let mut length = 0_u64;
            let pointer = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut length, raw, false) };
            if pointer.is_null() {
                return Err(env.capture_exception());
            }
            let symbol = unsafe { qjs::JS_NewSymbol(env.ctx, pointer, false) };
            unsafe {
                qjs::JS_FreeCString(env.ctx, pointer);
            }
            symbol
        };
        let value = env.check_owned(value)?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_symbol_for(
    env: *mut NapiEnv,
    description: *const c_char,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let bytes = c_bytes(description, length)?;
        let mut description = bytes.to_vec();
        description.push(0);
        let value = unsafe { qjs::JS_NewSymbol(env.ctx, description.as_ptr().cast(), true) };
        let value = env.check_owned(value)?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_create_property_key_latin1(
    env: *mut NapiEnv,
    string: *const c_char,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_create_string_latin1(env, string, length, result)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_create_property_key_utf8(
    env: *mut NapiEnv,
    string: *const c_char,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_create_string_utf8(env, string, length, result)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_create_property_key_utf16(
    env: *mut NapiEnv,
    string: *const u16,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    super::buffers::napi_create_string_utf16(env, string, length, result)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_create_external_string_latin1(
    env: *mut NapiEnv,
    string: *mut c_char,
    length: usize,
    finalize_callback: NapiFinalize,
    finalize_hint: *mut c_void,
    result: *mut *mut HandleSlot,
    copied: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let bytes = c_bytes(string, length)?;
        let text = bytes
            .iter()
            .map(|&byte| char::from(byte))
            .collect::<String>();
        let value = make_string(env, text.as_bytes())?;
        if !copied.is_null() {
            unsafe {
                *copied = true;
            }
        }
        if let Some(finalize) = finalize_callback {
            unsafe {
                finalize(env.ptr(), string.cast::<c_void>(), finalize_hint);
            }
        }
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn node_api_create_external_string_utf16(
    env: *mut NapiEnv,
    string: *mut u16,
    length: usize,
    finalize_callback: NapiFinalize,
    finalize_hint: *mut c_void,
    result: *mut *mut HandleSlot,
    copied: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let units = super::buffers::utf16_units(string.cast_const(), length)?;
        let value =
            unsafe { qjs::JS_NewStringUTF16(env.ctx, units.as_ptr(), qjs_len(units.len())) };
        let value = env.check_owned(value)?;
        if !copied.is_null() {
            unsafe {
                *copied = true;
            }
        }
        if let Some(finalize) = finalize_callback {
            unsafe {
                finalize(env.ptr(), string.cast::<c_void>(), finalize_hint);
            }
        }
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_string_utf16(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    buffer: *mut u16,
    buffer_size: usize,
    result: *mut usize,
) -> i32 {
    napi_call(env, |env| {
        let raw = require_string(value)?;
        if buffer.is_null() && result.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let mut raw_length = 0_u64;
        let pointer = unsafe { qjs::JS_ToCStringLenUTF16(env.ctx, &raw mut raw_length, raw) };
        if pointer.is_null() {
            return Err(env.capture_exception());
        }
        let length = usize_len(raw_length);
        let units = unsafe { std::slice::from_raw_parts(pointer, length) };
        let written = if buffer.is_null() {
            units.len()
        } else if buffer_size == 0 {
            0
        } else {
            let copied = units.len().min(buffer_size - 1);
            unsafe {
                ptr::copy_nonoverlapping(units.as_ptr(), buffer, copied);
                *buffer.add(copied) = 0;
            }
            copied
        };
        unsafe {
            qjs::JS_FreeCStringUTF16(env.ctx, pointer);
        }
        if !result.is_null() {
            unsafe {
                *result = written;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_date(
    env: *mut NapiEnv,
    time: f64,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let value = env.check_owned(unsafe { qjs::JS_NewDate(env.ctx, time) })?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_is_date(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut bool,
) -> i32 {
    napi_call(env, |_| {
        require_out(result)?;
        let raw = NapiEnv::value(value)?;
        write_out(result, unsafe { qjs::JS_IsDate(raw) })
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_date_value(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut f64,
) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(value)?;
        if !unsafe { qjs::JS_IsDate(raw) } {
            return Err(NAPI_DATE_EXPECTED);
        }
        require_out(result)?;
        let mut output = 0_f64;
        let rc = unsafe { qjs::JS_ToFloat64(env.ctx, &raw mut output, raw) };
        env.check_rc(rc)?;
        write_out(result, output)
    })
}

fn require_bigint(value: *mut HandleSlot) -> Result<qjs::JSValue, i32> {
    let raw = NapiEnv::value(value)?;
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) };
    if tag != qjs::JS_TAG_BIG_INT && tag != qjs::JS_TAG_SHORT_BIG_INT {
        return Err(NAPI_BIGINT_EXPECTED);
    }
    Ok(raw)
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_bigint_int64(
    env: *mut NapiEnv,
    value: i64,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let value = env.check_owned(unsafe { qjs::JS_NewBigInt64(env.ctx, value) })?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_bigint_uint64(
    env: *mut NapiEnv,
    value: u64,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let value = env.check_owned(unsafe { qjs::JS_NewBigUint64(env.ctx, value) })?;
        env.result_handle(result, value)
    })
}

pub(super) fn parse_bigint_words(
    env: &NapiEnv,
    words: &[u64],
    sign_bit: c_int,
) -> Result<qjs::JSValue, i32> {
    let mut end = words.len();
    while end > 0 && words[end - 1] == 0 {
        end -= 1;
    }
    if end == 0 {
        return env.check_owned(unsafe { qjs::JS_NewBigInt64(env.ctx, 0) });
    }
    if end == 1 {
        if sign_bit == 0 {
            return env.check_owned(unsafe { qjs::JS_NewBigUint64(env.ctx, words[0]) });
        }
        if words[0] <= (1_u64 << 63) {
            let signed = 0_i64.wrapping_sub(words[0].cast_signed());
            return env.check_owned(unsafe { qjs::JS_NewBigInt64(env.ctx, signed) });
        }
    }
    let text = if sign_bit == 0 {
        let mut hex = String::with_capacity(2 + end * 16);
        let _ = write!(hex, "0x{:x}", words[end - 1]);
        for word in words[..end - 1].iter().rev() {
            let _ = write!(hex, "{word:016x}");
        }
        hex
    } else {
        const BASE: u128 = 1_000_000_000_000_000_000;
        let mut limbs: smallvec::SmallVec<[u64; 4]> = smallvec::SmallVec::from_slice(&words[..end]);
        let mut chunks: smallvec::SmallVec<[u64; 4]> = smallvec::SmallVec::new();
        while !limbs.is_empty() {
            let mut rem = 0_u128;
            for limb in limbs.iter_mut().rev() {
                let cur = (rem << 64) | u128::from(*limb);
                *limb = u64::try_from(cur / BASE).unwrap_or(0);
                rem = cur % BASE;
            }
            chunks.push(u64::try_from(rem).unwrap_or(0));
            while limbs.last() == Some(&0) {
                limbs.pop();
            }
        }
        let mut dec = String::with_capacity(1 + chunks.len() * 18);
        dec.push('-');
        if let Some(&most_sig) = chunks.last() {
            let _ = write!(dec, "{most_sig}");
            for &chunk in chunks[..chunks.len() - 1].iter().rev() {
                let _ = write!(dec, "{chunk:018}");
            }
        }
        dec
    };
    let global = OwnedValue::new(
        env,
        env.check_owned(unsafe { qjs::JS_GetGlobalObject(env.ctx) })?,
    );
    let bigint_ctor = OwnedValue::new(
        env,
        env.check_owned(unsafe {
            qjs::JS_GetPropertyStr(env.ctx, global.raw(), c"BigInt".as_ptr())
        })?,
    );
    if !unsafe { qjs::JS_IsFunction(env.ctx, bigint_ctor.raw()) } {
        return Err(NAPI_GENERIC_FAILURE);
    }
    let text_val = OwnedValue::new(
        env,
        env.check_owned(unsafe {
            qjs::JS_NewStringLen(env.ctx, text.as_ptr().cast(), qjs_len(text.len()))
        })?,
    );
    let mut arg = text_val.raw();
    let value = unsafe {
        qjs::JS_Call(
            env.ctx,
            bigint_ctor.raw(),
            qjs::JS_UNDEFINED,
            1,
            &raw mut arg,
        )
    };
    env.check_owned(value)
}

fn bigint_hex(env: &NapiEnv, raw: qjs::JSValue) -> Result<String, i32> {
    let method = OwnedValue::new(
        env,
        env.check_owned(unsafe { qjs::JS_GetPropertyStr(env.ctx, raw, c"toString".as_ptr()) })?,
    );
    if !unsafe { qjs::JS_IsFunction(env.ctx, method.raw()) } {
        return Err(NAPI_GENERIC_FAILURE);
    }
    let mut argument = qjs::JS_MKVAL(qjs::JS_TAG_INT, 16);
    let result = unsafe { qjs::JS_Call(env.ctx, method.raw(), raw, 1, &raw mut argument) };
    let result = OwnedValue::new(env, env.check_owned(result)?);
    let mut length = 0_u64;
    let pointer = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut length, result.raw(), false) };
    if pointer.is_null() {
        return Err(env.capture_exception());
    }
    let bytes = unsafe {
        std::slice::from_raw_parts(pointer.cast::<u8>(), usize::try_from(length).unwrap_or(0))
    };
    let text = std::str::from_utf8(bytes).ok().map(ToOwned::to_owned);
    unsafe {
        qjs::JS_FreeCString(env.ctx, pointer);
    }
    text.ok_or(NAPI_GENERIC_FAILURE)
}

fn parse_hex_bigint(text: &str) -> Option<(bool, Vec<u64>)> {
    let (negative, digits) = text
        .strip_prefix('-')
        .map_or((false, text), |digits| (true, digits));
    if digits.is_empty() {
        return None;
    }
    let mut words = Vec::new();
    for (index, &byte) in digits.as_bytes().iter().rev().enumerate() {
        let digit = match byte {
            b'0'..=b'9' => byte - b'0',
            b'a'..=b'f' => byte - b'a' + 10,
            b'A'..=b'F' => byte - b'A' + 10,
            _ => return None,
        };
        let word_index = index / 16;
        if word_index == words.len() {
            words.push(0);
        }
        words[word_index] |= u64::from(digit) << ((index % 16) * 4);
    }
    while words.last() == Some(&0) {
        words.pop();
    }
    Some((negative && !words.is_empty(), words))
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_bigint_words(
    env: *mut NapiEnv,
    sign_bit: c_int,
    word_count: usize,
    words: *const u64,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        if words.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        if word_count > usize::try_from(i32::MAX).unwrap_or(usize::MAX) {
            return Err(NAPI_INVALID_ARG);
        }
        let words = if word_count == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(words, word_count) }
        };
        let value = parse_bigint_words(env, words, sign_bit)?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_bigint_words(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    sign_bit: *mut c_int,
    word_count: *mut usize,
    words: *mut u64,
) -> i32 {
    napi_call(env, |env| {
        let raw = require_bigint(value)?;
        require_out(word_count)?;
        let hex = bigint_hex(env, raw)?;
        let Some((negative, value_words)) = parse_hex_bigint(&hex) else {
            return Err(NAPI_GENERIC_FAILURE);
        };
        if sign_bit.is_null() && words.is_null() {
            write_out(word_count, value_words.len())?;
            return Ok(());
        }
        require_out(sign_bit)?;
        require_out(words)?;
        let capacity = unsafe { *word_count };
        let written = capacity.min(value_words.len());
        if written > 0 {
            unsafe {
                ptr::copy_nonoverlapping(value_words.as_ptr(), words, written);
            }
        }
        unsafe {
            *sign_bit = c_int::from(negative);
            *word_count = written;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_bigint_int64(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut i64,
    lossless: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let raw = require_bigint(value)?;
        require_out(result)?;
        require_out(lossless)?;
        let mut output = 0_i64;
        let rc = unsafe { qjs::JS_ToBigInt64(env.ctx, &raw mut output, raw) };
        env.check_rc(rc)?;
        let roundtrip = OwnedValue::new(
            env,
            env.check_owned(unsafe { qjs::JS_NewBigInt64(env.ctx, output) })?,
        );
        let exact = unsafe { qjs::JS_IsStrictEqual(env.ctx, raw, roundtrip.raw()) };
        unsafe {
            *result = output;
            *lossless = exact;
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_value_bigint_uint64(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    result: *mut u64,
    lossless: *mut bool,
) -> i32 {
    napi_call(env, |env| {
        let raw = require_bigint(value)?;
        require_out(result)?;
        require_out(lossless)?;
        let mut output = 0_u64;
        let rc = unsafe { qjs::JS_ToBigUint64(env.ctx, &raw mut output, raw) };
        env.check_rc(rc)?;
        let roundtrip = OwnedValue::new(
            env,
            env.check_owned(unsafe { qjs::JS_NewBigUint64(env.ctx, output) })?,
        );
        let exact = unsafe { qjs::JS_IsStrictEqual(env.ctx, raw, roundtrip.raw()) };
        unsafe {
            *result = output;
            *lossless = exact;
        }
        Ok(())
    })
}
