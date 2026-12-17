use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void};
use std::ptr::{self, NonNull};
use std::rc::Rc;

use rquickjs::qjs;

use super::env::{
    HandleSlot, NAPI_AUTO_LENGTH, NAPI_INVALID_ARG, NapiEnv, NapiFinalize, OwnedValue, napi_call,
    qjs_len, require_out, usize_len,
};

// Node-API `napi_typedarray_type` values. QuickJS numbers its typed-array
// classes in a different order and also has Float16, which Node-API lacks.
const NAPI_INT8_ARRAY: c_int = 0;
const NAPI_UINT8_ARRAY: c_int = 1;
const NAPI_UINT8_CLAMPED_ARRAY: c_int = 2;
const NAPI_INT16_ARRAY: c_int = 3;
const NAPI_UINT16_ARRAY: c_int = 4;
const NAPI_INT32_ARRAY: c_int = 5;
const NAPI_UINT32_ARRAY: c_int = 6;
const NAPI_FLOAT32_ARRAY: c_int = 7;
const NAPI_FLOAT64_ARRAY: c_int = 8;
const NAPI_BIGINT64_ARRAY: c_int = 9;
const NAPI_BIGUINT64_ARRAY: c_int = 10;

// `rquickjs-sys` exposes `JSTypedArrayEnum` as `c_uint` on Unix and `c_int` on
// Windows, so spell the pinned QuickJS values in the comparison type.
const QJS_TYPED_ARRAY_UINT8C: c_int = 0;
const QJS_TYPED_ARRAY_INT8: c_int = 1;
const QJS_TYPED_ARRAY_UINT8: c_int = 2;
const QJS_TYPED_ARRAY_INT16: c_int = 3;
const QJS_TYPED_ARRAY_UINT16: c_int = 4;
const QJS_TYPED_ARRAY_INT32: c_int = 5;
const QJS_TYPED_ARRAY_UINT32: c_int = 6;
const QJS_TYPED_ARRAY_BIG_INT64: c_int = 7;
const QJS_TYPED_ARRAY_BIG_UINT64: c_int = 8;
const QJS_TYPED_ARRAY_FLOAT32: c_int = 10;
const QJS_TYPED_ARRAY_FLOAT64: c_int = 11;

const fn napi_typedarray_type(qjs_type: c_int) -> Option<c_int> {
    match qjs_type {
        QJS_TYPED_ARRAY_UINT8C => Some(NAPI_UINT8_CLAMPED_ARRAY),
        QJS_TYPED_ARRAY_INT8 => Some(NAPI_INT8_ARRAY),
        QJS_TYPED_ARRAY_UINT8 => Some(NAPI_UINT8_ARRAY),
        QJS_TYPED_ARRAY_INT16 => Some(NAPI_INT16_ARRAY),
        QJS_TYPED_ARRAY_UINT16 => Some(NAPI_UINT16_ARRAY),
        QJS_TYPED_ARRAY_INT32 => Some(NAPI_INT32_ARRAY),
        QJS_TYPED_ARRAY_UINT32 => Some(NAPI_UINT32_ARRAY),
        QJS_TYPED_ARRAY_BIG_INT64 => Some(NAPI_BIGINT64_ARRAY),
        QJS_TYPED_ARRAY_BIG_UINT64 => Some(NAPI_BIGUINT64_ARRAY),
        QJS_TYPED_ARRAY_FLOAT32 => Some(NAPI_FLOAT32_ARRAY),
        QJS_TYPED_ARRAY_FLOAT64 => Some(NAPI_FLOAT64_ARRAY),
        _ => None,
    }
}

/// Read a typed array's backing buffer and view geometry. The returned value is
/// an owned `QuickJS` `ArrayBuffer` reference that the caller must transfer into
/// a handle or free.
fn typed_array_parts(
    env: &NapiEnv,
    value: qjs::JSValue,
) -> Result<(usize, usize, usize, *mut u8, qjs::JSValue), i32> {
    let mut offset = 0_u64;
    let mut byte_length = 0_u64;
    let mut bytes_per_element = 1_u64;
    let buffer = unsafe {
        qjs::JS_GetTypedArrayBuffer(
            env.ctx,
            value,
            &raw mut offset,
            &raw mut byte_length,
            &raw mut bytes_per_element,
        )
    };
    let buffer = OwnedValue::new(env, env.check_owned(buffer)?);
    let mut buffer_length = 0_u64;
    let base = unsafe { qjs::JS_GetArrayBuffer(env.ctx, &raw mut buffer_length, buffer.raw()) };
    if base.is_null() {
        return Err(env.capture_exception());
    }
    let offset = usize_len(offset);
    let byte_length = usize_len(byte_length);
    if offset.saturating_add(byte_length) > usize_len(buffer_length) {
        return Err(NAPI_INVALID_ARG);
    }
    let bytes_per_element = usize_len(bytes_per_element).max(1);
    let data = unsafe { base.add(offset) };
    Ok((
        offset,
        byte_length,
        bytes_per_element,
        data,
        buffer.into_raw(),
    ))
}

unsafe fn clear_pending_exception(env: &NapiEnv) {
    let exception = unsafe { qjs::JS_GetException(env.ctx) };
    unsafe {
        qjs::JS_FreeValue(env.ctx, exception);
    }
}

/// `napi_create_buffer*` produces a Buffer in Node, which is a `Uint8Array` that
/// inherits from `Buffer.prototype`. `QuickJS` has no separate Buffer class, so
/// give the fresh `Uint8Array` the runtime's `Buffer` prototype when one exists.
fn adopt_buffer_prototype(env: &NapiEnv, value: qjs::JSValue) -> qjs::JSValue {
    unsafe {
        let global = qjs::JS_GetGlobalObject(env.ctx);
        if qjs::JS_VALUE_GET_NORM_TAG(global) == qjs::JS_TAG_EXCEPTION {
            clear_pending_exception(env);
            return value;
        }
        let constructor = qjs::JS_GetPropertyStr(env.ctx, global, c"Buffer".as_ptr());
        qjs::JS_FreeValue(env.ctx, global);
        if qjs::JS_VALUE_GET_NORM_TAG(constructor) == qjs::JS_TAG_EXCEPTION {
            clear_pending_exception(env);
            return value;
        }
        if qjs::JS_VALUE_GET_NORM_TAG(constructor) != qjs::JS_TAG_OBJECT {
            qjs::JS_FreeValue(env.ctx, constructor);
            return value;
        }
        let prototype = qjs::JS_GetPropertyStr(env.ctx, constructor, c"prototype".as_ptr());
        qjs::JS_FreeValue(env.ctx, constructor);
        if qjs::JS_VALUE_GET_NORM_TAG(prototype) == qjs::JS_TAG_EXCEPTION {
            clear_pending_exception(env);
            return value;
        }
        if qjs::JS_VALUE_GET_NORM_TAG(prototype) == qjs::JS_TAG_OBJECT
            && qjs::JS_SetPrototype(env.ctx, value, prototype) < 0
        {
            clear_pending_exception(env);
        }
        qjs::JS_FreeValue(env.ctx, prototype);
    }
    value
}

fn create_buffer_copy(env: &NapiEnv, bytes: &[u8]) -> Result<qjs::JSValue, i32> {
    let raw = unsafe { qjs::JS_NewUint8ArrayCopy(env.ctx, bytes.as_ptr(), qjs_len(bytes.len())) };
    let raw = env.check_owned(raw)?;
    Ok(adopt_buffer_prototype(env, raw))
}

pub(super) struct ExternalBufferState {
    env: *mut NapiEnv,
    data: *mut c_void,
    finalize: NapiFinalize,
    hint: *mut c_void,
    finalized: bool,
}

impl ExternalBufferState {
    pub(super) fn finalize(&mut self) {
        if self.finalized {
            return;
        }
        self.finalized = true;
        if let Some(finalize) = self.finalize {
            unsafe {
                finalize(self.env, self.data, self.hint);
            }
        }
    }
}

unsafe extern "C" fn finalize_external_buffer(
    _rt: *mut qjs::JSRuntime,
    opaque: *mut c_void,
    pointer: *mut c_void,
    size: u64,
) -> *mut c_void {
    if size == 0 && !opaque.is_null() {
        // SAFETY: `opaque` is the raw pointer produced by `Rc::into_raw` when the
        // external buffer was created; `QuickJS` calls this path exactly once
        // when the ArrayBuffer is detached or finalized.
        let state = unsafe { Rc::from_raw(opaque.cast::<RefCell<ExternalBufferState>>()) };
        state.borrow_mut().finalize();
        return ptr::null_mut();
    }
    // Fixed-size external buffers cannot be resized. Returning the original
    // pointer preserves the backing store if QuickJS queries it.
    pointer
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_external_buffer(
    env: *mut NapiEnv,
    length: usize,
    data: *mut c_void,
    finalize_cb: NapiFinalize,
    finalize_hint: *mut c_void,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        if length > 0 && data.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let state = Rc::new(RefCell::new(ExternalBufferState {
            env: env.ptr(),
            data,
            finalize: finalize_cb,
            hint: finalize_hint,
            finalized: false,
        }));
        let weak = Rc::downgrade(&state);
        let opaque = Rc::into_raw(state).cast_mut().cast::<c_void>();
        // A null data pointer with zero length makes QuickJS substitute its own
        // allocator and drop our realloc hook, so pass a non-null dangling
        // pointer for the empty case; QuickJS never dereferences zero bytes.
        let buffer = if data.is_null() {
            NonNull::<u8>::dangling().as_ptr()
        } else {
            data.cast::<u8>()
        };
        let raw = unsafe {
            qjs::JS_NewUint8Array(
                env.ctx,
                buffer,
                qjs_len(length),
                Some(finalize_external_buffer),
                opaque,
                false,
            )
        };
        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } == qjs::JS_TAG_EXCEPTION {
            // SAFETY: the JS constructor failed before taking ownership of the
            // opaque pointer, so reclaim the sole strong reference.
            unsafe {
                drop(Rc::from_raw(opaque.cast::<RefCell<ExternalBufferState>>()));
            }
            return Err(env.capture_exception());
        }
        env.state.borrow_mut().external_buffers.push(weak);
        let raw = adopt_buffer_prototype(env, raw);
        env.result_handle(result, raw)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_buffer_copy(
    env: *mut NapiEnv,
    length: usize,
    data: *const c_void,
    result_data: *mut *mut c_void,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        if length > 0 && data.is_null() {
            return Err(NAPI_INVALID_ARG);
        }
        let bytes = if length == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length) }
        };
        let raw = create_buffer_copy(env, bytes)?;
        if !result_data.is_null() {
            let mut out_length = 0_u64;
            let pointer = unsafe { qjs::JS_GetUint8Array(env.ctx, &raw mut out_length, raw) };
            if pointer.is_null() {
                let status = env.capture_exception();
                unsafe {
                    qjs::JS_FreeValue(env.ctx, raw);
                }
                return Err(status);
            }
            unsafe {
                *result_data = pointer.cast::<c_void>();
            }
        }
        env.result_handle(result, raw)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_buffer_info(
    env: *mut NapiEnv,
    value: *mut HandleSlot,
    data: *mut *mut c_void,
    length: *mut usize,
) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(value)?;
        let qjs_type = unsafe { qjs::JS_GetTypedArrayType(raw) };
        if napi_typedarray_type(qjs_type) != Some(NAPI_UINT8_ARRAY) {
            return Err(NAPI_INVALID_ARG);
        }
        let (_, byte_length, _, pointer, buffer) = typed_array_parts(env, raw)?;
        drop(OwnedValue::new(env, buffer));
        if !data.is_null() {
            unsafe {
                *data = pointer.cast::<c_void>();
            }
        }
        if !length.is_null() {
            unsafe {
                *length = byte_length;
            }
        }
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_get_typedarray_info(
    env: *mut NapiEnv,
    typedarray: *mut HandleSlot,
    type_out: *mut c_int,
    length_out: *mut usize,
    data_out: *mut *mut c_void,
    arraybuffer_out: *mut *mut HandleSlot,
    byte_offset_out: *mut usize,
) -> i32 {
    napi_call(env, |env| {
        let raw = NapiEnv::value(typedarray)?;
        let qjs_type = unsafe { qjs::JS_GetTypedArrayType(raw) };
        let Some(ty) = napi_typedarray_type(qjs_type) else {
            return Err(NAPI_INVALID_ARG);
        };
        let (byte_offset, byte_length, bytes_per_element, pointer, buffer) =
            typed_array_parts(env, raw)?;
        let length = byte_length / bytes_per_element;
        if arraybuffer_out.is_null() {
            drop(OwnedValue::new(env, buffer));
        } else {
            env.result_handle(arraybuffer_out, buffer)?;
        }
        if !type_out.is_null() {
            unsafe {
                *type_out = ty;
            }
        }
        if !length_out.is_null() {
            unsafe {
                *length_out = length;
            }
        }
        if !data_out.is_null() {
            unsafe {
                *data_out = pointer.cast::<c_void>();
            }
        }
        if !byte_offset_out.is_null() {
            unsafe {
                *byte_offset_out = byte_offset;
            }
        }
        Ok(())
    })
}

// Keep the C declaration's `char16_t` units explicit without depending on the
// unstable `c_char16_t` primitive.
#[allow(non_camel_case_types)]
type char16_t = u16;

const fn utf16_units<'a>(string: *const char16_t, length: usize) -> Result<&'a [u16], i32> {
    if string.is_null() {
        return if length == 0 || length == NAPI_AUTO_LENGTH {
            Ok(&[])
        } else {
            Err(NAPI_INVALID_ARG)
        };
    }
    let length = if length == NAPI_AUTO_LENGTH {
        let mut units = 0_usize;
        while unsafe { *string.add(units) } != 0 {
            units += 1;
        }
        units
    } else {
        length
    };
    Ok(unsafe { std::slice::from_raw_parts(string, length) })
}

fn wtf8_from_utf16(units: &[u16]) -> Vec<u8> {
    let mut output = Vec::with_capacity(units.len());
    let mut index = 0;
    while index < units.len() {
        let unit = units[index];
        let code_point = if (0xD800..=0xDBFF).contains(&unit)
            && index + 1 < units.len()
            && (0xDC00..=0xDFFF).contains(&units[index + 1])
        {
            let low = units[index + 1];
            index += 2;
            0x1_0000 + ((u32::from(unit) - 0xD800) << 10) + (u32::from(low) - 0xDC00)
        } else {
            index += 1;
            u32::from(unit)
        };
        let mut buffer = [0_u8; 4];
        let encoded: &[u8] = if let Some(character) = char::from_u32(code_point) {
            character.encode_utf8(&mut buffer).as_bytes()
        } else {
            // Lone surrogates use QuickJS's WTF-8 representation.
            buffer[0] = 0xE0 | u8::try_from(code_point >> 12).unwrap_or(0);
            buffer[1] = 0x80 | u8::try_from((code_point >> 6) & 0x3F).unwrap_or(0);
            buffer[2] = 0x80 | u8::try_from(code_point & 0x3F).unwrap_or(0);
            &buffer[..3]
        };
        output.extend_from_slice(encoded);
    }
    output
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_create_string_utf16(
    env: *mut NapiEnv,
    string: *const char16_t,
    length: usize,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let units = utf16_units(string, length)?;
        let bytes = wtf8_from_utf16(units);
        let value = unsafe {
            qjs::JS_NewStringLen(
                env.ctx,
                bytes.as_ptr().cast::<c_char>(),
                qjs_len(bytes.len()),
            )
        };
        let value = env.check_owned(value)?;
        env.result_handle(result, value)
    })
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn napi_run_script(
    env: *mut NapiEnv,
    script: *mut HandleSlot,
    result: *mut *mut HandleSlot,
) -> i32 {
    napi_call(env, |env| {
        require_out(result)?;
        let script = super::env::require_string(script)?;
        let mut length = 0_u64;
        let source = unsafe { qjs::JS_ToCStringLen2(env.ctx, &raw mut length, script, false) };
        if source.is_null() {
            return Err(env.capture_exception());
        }
        let value = unsafe {
            qjs::JS_Eval(
                env.ctx,
                source,
                length,
                c"<napi_run_script>".as_ptr(),
                c_int::try_from(qjs::JS_EVAL_TYPE_GLOBAL).unwrap_or(0),
            )
        };
        unsafe {
            qjs::JS_FreeCString(env.ctx, source);
        }
        let value = env.check_owned(value)?;
        env.result_handle(result, value)
    })
}
