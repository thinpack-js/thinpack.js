use std::ptr::NonNull;

use rquickjs::object::Property;
use rquickjs::{
    Array, ArrayBuffer, Ctx, Filter, Function, Object, String as JsString, TypedArray, Value, qjs,
};

use super::error::{RQuickJsError, describe_value_type, exception_details, map_engine_error};
use crate::error::JsError;
use crate::value::OpValue;

const MAX_SAFE_F64: f64 = 9_007_199_254_740_991.0;

#[derive(Clone, Copy)]
struct ViewGetterValues {
    byte_length: qjs::JSValue,
    byte_offset: qjs::JSValue,
    buffer: qjs::JSValue,
}

struct ViewGetters {
    rt: *mut qjs::JSRuntime,
    values: ViewGetterValues,
}

// SAFETY: `ViewGetters` carries no borrowed `'js` lifetime; its owned `JSValue`s are freed
// via `JS_FreeValueRT` on drop (removed in `RQuickJsRuntime::drop` before `Runtime`).
unsafe impl rquickjs::JsLifetime<'_> for ViewGetters {
    type Changed<'to> = Self;
}

impl Drop for ViewGetters {
    fn drop(&mut self) {
        // SAFETY: `self.rt` remains live until `ViewGetters` is dropped (either removed in
        // `RQuickJsRuntime::drop` or dropped at the end of a standalone lookup).
        unsafe {
            qjs::JS_FreeValueRT(self.rt, self.values.byte_length);
            qjs::JS_FreeValueRT(self.rt, self.values.byte_offset);
            qjs::JS_FreeValueRT(self.rt, self.values.buffer);
        }
    }
}

unsafe fn own_property_getter(
    ctx_ptr: *mut qjs::JSContext,
    proto: qjs::JSValue,
    name: &std::ffi::CStr,
) -> rquickjs::Result<qjs::JSValue> {
    let mut desc = std::mem::MaybeUninit::<qjs::JSPropertyDescriptor>::uninit();
    // SAFETY: `ctx_ptr`, `proto`, and `name` are live.
    let atom = unsafe { qjs::JS_NewAtom(ctx_ptr, name.as_ptr()) };
    if atom == qjs::JS_ATOM_NULL {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `ctx_ptr`, `proto`, and `atom` are live.
    let found = unsafe { qjs::JS_GetOwnProperty(ctx_ptr, desc.as_mut_ptr(), proto, atom) };
    // SAFETY: `atom` is owned here.
    unsafe { qjs::JS_FreeAtom(ctx_ptr, atom) };
    if found <= 0 {
        return Err(if found < 0 {
            rquickjs::Error::Exception
        } else {
            rquickjs::Error::Unknown
        });
    }
    // SAFETY: `JS_GetOwnProperty` initialized `desc` when returning `1`.
    let desc = unsafe { desc.assume_init() };
    // SAFETY: release unused descriptor fields; keep `desc.getter` if it is a function.
    unsafe {
        qjs::JS_FreeValue(ctx_ptr, desc.value);
        qjs::JS_FreeValue(ctx_ptr, desc.setter);
        if !qjs::JS_IsFunction(ctx_ptr, desc.getter) {
            qjs::JS_FreeValue(ctx_ptr, desc.getter);
            return Err(rquickjs::Error::Unknown);
        }
    }
    Ok(desc.getter)
}

fn lookup_view_getters(ctx: &Ctx<'_>) -> rquickjs::Result<ViewGetters> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and belongs to a single `JSRuntime`; read
    // `DataView.prototype` accessor getters directly via C API without `ctx.eval`.
    let (rt, proto) = unsafe {
        let rt = qjs::JS_GetRuntime(ctx_ptr);
        let global = qjs::JS_GetGlobalObject(ctx_ptr);
        let dv_ctor = qjs::JS_GetPropertyStr(ctx_ptr, global, c"DataView".as_ptr());
        qjs::JS_FreeValue(ctx_ptr, global);
        if qjs::JS_IsException(dv_ctor) {
            return Err(rquickjs::Error::Exception);
        }
        let proto = qjs::JS_GetPropertyStr(ctx_ptr, dv_ctor, c"prototype".as_ptr());
        qjs::JS_FreeValue(ctx_ptr, dv_ctor);
        if qjs::JS_IsException(proto) {
            return Err(rquickjs::Error::Exception);
        }
        (rt, proto)
    };
    let result = (|| -> rquickjs::Result<ViewGetters> {
        // SAFETY: `ctx_ptr` and `proto` are live.
        let byte_length = unsafe { own_property_getter(ctx_ptr, proto, c"byteLength") }?;
        // SAFETY: `ctx_ptr` and `proto` are live.
        let byte_offset = match unsafe { own_property_getter(ctx_ptr, proto, c"byteOffset") } {
            Ok(value) => value,
            Err(error) => {
                // SAFETY: `byte_length` is owned here and not yet wrapped in `ViewGetters`.
                unsafe { qjs::JS_FreeValueRT(rt, byte_length) };
                return Err(error);
            }
        };
        // SAFETY: `ctx_ptr` and `proto` are live.
        let buffer = match unsafe { own_property_getter(ctx_ptr, proto, c"buffer") } {
            Ok(value) => value,
            Err(error) => {
                // SAFETY: both fields are owned here and not yet wrapped in `ViewGetters`.
                unsafe {
                    qjs::JS_FreeValueRT(rt, byte_length);
                    qjs::JS_FreeValueRT(rt, byte_offset);
                }
                return Err(error);
            }
        };
        Ok(ViewGetters {
            rt,
            values: ViewGetterValues {
                byte_length,
                byte_offset,
                buffer,
            },
        })
    })();
    // SAFETY: `proto` is uniquely owned here.
    unsafe { qjs::JS_FreeValue(ctx_ptr, proto) };
    result
}

pub(crate) fn install_view_getters(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    let getters = lookup_view_getters(ctx)?;
    let _ = ctx.store_userdata(getters);
    Ok(())
}

pub(crate) fn remove_view_getters(ctx: &Ctx<'_>) {
    let _ = ctx.remove_userdata::<ViewGetters>();
}

fn with_view_getters<R>(ctx: &Ctx<'_>, f: impl FnOnce(ViewGetterValues) -> R) -> Option<R> {
    if let Some(guard) = ctx.userdata::<ViewGetters>() {
        let values = guard.values;
        drop(guard);
        return Some(f(values));
    }
    // Standalone `rquickjs::Context` fallback (e.g. unit tests outside `RuntimeCore`).
    let getters = match lookup_view_getters(ctx) {
        Ok(getters) => getters,
        Err(error) => {
            if matches!(error, rquickjs::Error::Exception) {
                let _ = ctx.catch();
            }
            return None;
        }
    };
    let result = f(getters.values);
    drop(getters);
    Some(result)
}

pub(crate) enum ConversionError {
    Unsupported(String),
    QuickJs(rquickjs::Error),
}

impl From<rquickjs::Error> for ConversionError {
    fn from(error: rquickjs::Error) -> Self {
        Self::QuickJs(error)
    }
}

pub(crate) fn map_conversion_error(ctx: &Ctx<'_>, error: ConversionError) -> RQuickJsError {
    match error {
        ConversionError::Unsupported(message) => RQuickJsError::UnsupportedValue(message),
        ConversionError::QuickJs(error) => map_engine_error(ctx, error),
    }
}

fn value_as_object<'a, 'js>(value: &'a Value<'js>) -> Option<&'a Object<'js>> {
    if !value.is_object() {
        return None;
    }
    // SAFETY: `is_object` verifies the value tag is `JS_TAG_OBJECT`; `ref_object`
    // only reinterprets the same value representation as an `Object`.
    Some(unsafe { value.ref_object() })
}

/// Returns a raw pointer to an `ArrayBuffer`'s bytes without copying.
///
/// Rejects `SharedArrayBuffer` and non-`ArrayBuffer` values, returning `None`
/// without swallowing unrelated pending exceptions. Clears any detached-buffer
/// exception raised by `JS_GetArrayBuffer`.
#[must_use]
pub fn array_buffer_raw(ctx: &Ctx<'_>, value: qjs::JSValue) -> Option<NonNull<[u8]>> {
    // SAFETY: `JS_IsArrayBuffer` only inspects the class id and excludes `SharedArrayBuffer`.
    if !unsafe { qjs::JS_IsArrayBuffer(value) } {
        return None;
    }
    let had_exception = ctx.has_exception();
    let mut len: qjs::size_t = 0;
    // SAFETY: `value` is verified to be an `ArrayBuffer`; `JS_GetArrayBuffer` writes `len`
    // and never runs JavaScript.
    let ptr = unsafe { qjs::JS_GetArrayBuffer(ctx.as_raw().as_ptr(), &raw mut len, value) };
    let len = usize::try_from(len).ok()?;
    if ptr.is_null() {
        if !had_exception && ctx.has_exception() {
            let _ = ctx.catch();
            return None;
        }
        return (len == 0).then(|| NonNull::slice_from_raw_parts(NonNull::dangling(), 0));
    }
    Some(NonNull::slice_from_raw_parts(NonNull::new(ptr)?, len))
}

fn typed_array_enum_i32(value: qjs::JSTypedArrayEnum) -> i32 {
    i32::try_from(i64::from(value)).unwrap_or(-1)
}

fn is_uint8_array_type(array_type: i32) -> bool {
    array_type == typed_array_enum_i32(qjs::JSTypedArrayEnum_JS_TYPED_ARRAY_UINT8)
}

/// Invokes a cached intrinsic getter (`%TypedArray%.prototype.byteLength` or
/// `%DataView%.prototype.{byteLength,byteOffset}`) without touching shadowable properties.
fn call_usize_getter(ctx: &Ctx<'_>, getter: qjs::JSValue, this_val: qjs::JSValue) -> Option<usize> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `getter` is an intrinsic native getter and `this_val` is a live view object.
    let prop = unsafe { qjs::JS_Call(ctx_ptr, getter, this_val, 0, std::ptr::null_mut()) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only inspects the tag of `prop`.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(prop) };
    if tag == qjs::JS_TAG_EXCEPTION {
        let _ = ctx.catch();
        return None;
    }
    let byte_len = if tag == qjs::JS_TAG_INT {
        // SAFETY: `tag == JS_TAG_INT` guarantees `prop` carries an inline i32.
        usize::try_from(unsafe { qjs::JS_VALUE_GET_INT(prop) }).ok()
    } else if tag == qjs::JS_TAG_FLOAT64 {
        // SAFETY: `tag == JS_TAG_FLOAT64` guarantees `prop` carries an f64.
        let float_len = unsafe { qjs::JS_VALUE_GET_FLOAT64(prop) };
        if float_len.is_finite()
            && float_len >= 0.0
            && float_len.fract() == 0.0
            && float_len <= MAX_SAFE_F64
        {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "value is checked to be a finite non-negative integer <= MAX_SAFE_F64"
            )]
            usize::try_from(float_len as u64).ok()
        } else {
            None
        }
    } else {
        None
    };
    // SAFETY: `prop` is an owned JSValue returned by `JS_Call`.
    unsafe { qjs::JS_FreeValue(ctx_ptr, prop) };
    byte_len
}

fn check_backing_buffer(buffer: qjs::JSValue, require_mutable: bool) -> bool {
    // SAFETY: `buffer` is a live JSValue; `JS_IsArrayBuffer` excludes `SharedArrayBuffer`.
    if !unsafe { qjs::JS_IsArrayBuffer(buffer) } {
        return false;
    }
    if require_mutable {
        // SAFETY: `buffer` is verified to be an `ArrayBuffer`.
        return unsafe { qjs::JS_IsImmutableArrayBuffer(buffer) } == 0;
    }
    true
}

/// Returns a raw pointer to a typed array's live bytes without copying.
///
/// `value` must be a typed array object in `ctx`. Rejects `SharedArrayBuffer`-backed
/// views, detached/out-of-bounds views, and (when `require_mutable` is `true`)
/// immutable `ArrayBuffer`s. Uses `JS_GetTypedArrayBuffer` directly so user properties
/// or prototype patches cannot run JS or spoof bounds.
#[must_use]
pub fn typed_array_raw_inner(
    ctx: &Ctx<'_>,
    value: qjs::JSValue,
    require_mutable: bool,
) -> Option<NonNull<[u8]>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut offset: qjs::size_t = 0;
    let mut live_len: qjs::size_t = 0;
    // SAFETY: `value` is a typed array in `ctx`; `JS_GetTypedArrayBuffer` returns
    // an owned buffer value and the live byte offset/length (including length-tracking
    // RAB/GSAB views), or throws for a detached/out-of-bounds view.
    let buffer = unsafe {
        qjs::JS_GetTypedArrayBuffer(
            ctx_ptr,
            value,
            &raw mut offset,
            &raw mut live_len,
            std::ptr::null_mut(),
        )
    };
    // SAFETY: `JS_IsException` only reads the tag of `buffer`.
    if unsafe { qjs::JS_IsException(buffer) } {
        let _ = ctx.catch();
        return None;
    }
    let result = if check_backing_buffer(buffer, require_mutable) {
        let had_exception = ctx.has_exception();
        let mut buffer_len: qjs::size_t = 0;
        // SAFETY: `buffer` is verified to be an `ArrayBuffer` in `ctx`.
        let data = unsafe { qjs::JS_GetArrayBuffer(ctx_ptr, &raw mut buffer_len, buffer) };
        if data.is_null() {
            if !had_exception && ctx.has_exception() {
                let _ = ctx.catch();
                None
            } else if live_len == 0 && buffer_len == 0 && offset == 0 {
                Some(NonNull::slice_from_raw_parts(NonNull::dangling(), 0))
            } else {
                None
            }
        } else {
            match (
                usize::try_from(offset).ok(),
                usize::try_from(live_len).ok(),
                usize::try_from(buffer_len).ok(),
            ) {
                (Some(offset), Some(live_len), Some(buffer_len))
                    if offset
                        .checked_add(live_len)
                        .is_some_and(|end| end <= buffer_len) =>
                {
                    if live_len == 0 {
                        Some(NonNull::slice_from_raw_parts(NonNull::dangling(), 0))
                    } else {
                        // SAFETY: `data` is non-null and `offset..offset + live_len` lies
                        // within `0..buffer_len` of the live backing store.
                        NonNull::new(unsafe { data.add(offset) })
                            .map(|ptr| NonNull::slice_from_raw_parts(ptr, live_len))
                    }
                }
                _ => None,
            }
        }
    } else {
        None
    };
    // SAFETY: `buffer` is an owned JSValue returned by `JS_GetTypedArrayBuffer`.
    unsafe { qjs::JS_FreeValue(ctx_ptr, buffer) };
    result
}

/// Returns a raw pointer to a `DataView`'s live bytes without copying.
///
/// Uses cached intrinsic `%DataView%.prototype.{byteLength,byteOffset,buffer}` getters
/// so user properties or prototype patches cannot run JS or spoof bounds. Rejects
/// `SharedArrayBuffer`-backed views, detached/out-of-bounds views, and (when
/// `require_mutable` is `true`) immutable `ArrayBuffer`s.
#[must_use]
pub fn data_view_raw(
    ctx: &Ctx<'_>,
    value: qjs::JSValue,
    require_mutable: bool,
) -> Option<NonNull<[u8]>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let (byte_len, byte_offset, buffer) = with_view_getters(ctx, |getters| {
        let byte_len = call_usize_getter(ctx, getters.byte_length, value)?;
        let byte_offset = call_usize_getter(ctx, getters.byte_offset, value)?;
        // SAFETY: `getters.buffer` is the intrinsic getter and `value` is a DataView.
        let buffer =
            unsafe { qjs::JS_Call(ctx_ptr, getters.buffer, value, 0, std::ptr::null_mut()) };
        // SAFETY: `JS_IsException` only reads the tag of `buffer`.
        if unsafe { qjs::JS_IsException(buffer) } {
            let _ = ctx.catch();
            return None;
        }
        Some((byte_len, byte_offset, buffer))
    })??;
    let result = if check_backing_buffer(buffer, require_mutable) {
        array_buffer_raw(ctx, buffer).and_then(|backing| {
            let end = byte_offset.checked_add(byte_len)?;
            if end > backing.len() {
                return None;
            }
            if byte_len == 0 {
                Some(NonNull::slice_from_raw_parts(NonNull::dangling(), 0))
            } else {
                // SAFETY: `backing` is non-null and `byte_offset..byte_offset + byte_len`
                // lies within `0..backing.len()`.
                let ptr = unsafe { backing.as_ptr().cast::<u8>().add(byte_offset) };
                NonNull::new(ptr).map(|ptr| NonNull::slice_from_raw_parts(ptr, byte_len))
            }
        })
    } else {
        None
    };
    // SAFETY: `buffer` is an owned JSValue returned by `JS_Call`.
    unsafe { qjs::JS_FreeValue(ctx_ptr, buffer) };
    result
}

pub(crate) fn js_string_to_rust(value: &JsString<'_>) -> rquickjs::Result<String> {
    js_string_into_rust(value.clone())
}

fn js_string_into_rust(value: JsString<'_>) -> rquickjs::Result<String> {
    let cstring = value.to_cstring()?;
    Ok(crate::wtf8_to_string(cstring.as_bytes()))
}

pub(crate) fn js_value_to_op_value_raw(value: Value<'_>) -> Result<OpValue, ConversionError> {
    if value.is_undefined() {
        return Ok(OpValue::Void);
    }
    if value.is_null() {
        return Ok(OpValue::Null);
    }
    if let Some(value) = value.as_bool() {
        return Ok(OpValue::Bool(value));
    }
    if let Some(value) = value.as_number() {
        return Ok(OpValue::Number(value));
    }
    if value.is_string() {
        let string = value
            .try_into_string()
            .expect("string value converts to a JS string");
        return Ok(OpValue::Text(js_string_into_rust(string)?));
    }
    if value.is_big_int() {
        let ctx = value.ctx().clone();
        let text = big_int_to_string(&ctx, value)?;
        return Ok(OpValue::BigInt(text));
    }
    if value.is_array() {
        let array = value
            .try_into_array()
            .expect("array value converts to a JS array");
        let mut items = Vec::with_capacity(array.len());
        for item in array.iter::<Value<'_>>() {
            items.push(js_value_to_op_value_raw(item?)?);
        }
        return Ok(OpValue::Array(items));
    }
    if let Some(object) = value_as_object(&value) {
        // SAFETY: `JS_IsArrayBuffer` only inspects the value's class without
        // throwing for non-ArrayBuffer objects.
        if unsafe { qjs::JS_IsArrayBuffer(value.as_raw()) } {
            let raw = array_buffer_raw(value.ctx(), value.as_raw())
                .ok_or_else(|| ConversionError::Unsupported("detached ArrayBuffer".to_owned()))?;
            // SAFETY: the bytes are copied before any further JavaScript runs.
            let bytes = unsafe { raw.as_ref() }.to_vec();
            return Ok(OpValue::ArrayBuffer(bytes));
        }
        // SAFETY: `JS_GetTypedArrayType` only inspects the class of `value`.
        let array_type = unsafe { qjs::JS_GetTypedArrayType(value.as_raw()) };
        if array_type >= 0 {
            let is_u8 = is_uint8_array_type(array_type);
            let raw =
                typed_array_raw_inner(value.ctx(), value.as_raw(), false).ok_or_else(|| {
                    ConversionError::Unsupported(if is_u8 {
                        "detached Uint8Array".to_owned()
                    } else {
                        "detached ArrayBuffer view".to_owned()
                    })
                })?;
            // SAFETY: the bytes are copied before any further JavaScript runs.
            let bytes = unsafe { raw.as_ref() }.to_vec();
            return Ok(if is_u8 {
                OpValue::Bytes(bytes)
            } else {
                OpValue::ArrayBuffer(bytes)
            });
        }
        // SAFETY: `JS_IsDataView` only inspects the class of `value`.
        if unsafe { qjs::JS_IsDataView(value.as_raw()) } {
            let raw = data_view_raw(value.ctx(), value.as_raw(), false).ok_or_else(|| {
                ConversionError::Unsupported("detached or shared ArrayBuffer view".to_owned())
            })?;
            // SAFETY: the bytes are copied before any further JavaScript runs.
            let bytes = unsafe { raw.as_ref() }.to_vec();
            return Ok(OpValue::ArrayBuffer(bytes));
        }
        if is_plain_object(value.ctx(), value.as_raw())
            .map_err(|error| ConversionError::QuickJs(throw_js_error(value.ctx(), &error)))?
        {
            let mut entries = Vec::new();
            for property in object.own_props::<String, Value<'_>>(Filter::default()) {
                let (key, item) = property?;
                entries.push((key, js_value_to_op_value_raw(item)?));
            }
            return Ok(OpValue::Object(entries));
        }
    }

    Err(unsupported_value(&value))
}

/// Converts a `QuickJS` value into an engine-neutral [`OpValue`].
///
/// # Errors
/// Returns a [`JsError`] if the value is unsupported or conversion raises a JS exception.
pub fn js_value_to_op_value(value: Value<'_>) -> Result<OpValue, JsError> {
    let ctx = value.ctx().clone();
    js_value_to_op_value_raw(value).map_err(|error| match error {
        ConversionError::Unsupported(message) => JsError::type_error(message),
        ConversionError::QuickJs(rquickjs::Error::Exception) => {
            super::error::exception_details(&ctx.catch())
        }
        ConversionError::QuickJs(error) => JsError::generic(error.to_string()),
    })
}

/// Transfers ownership of a [`Value`] into a raw owned [`qjs::JSValue`].
#[must_use]
pub fn value_into_raw(ctx: &Ctx<'_>, value: Value<'_>) -> qjs::JSValue {
    // SAFETY: `JS_DupValue` increments the refcount before `value` drops its reference,
    // leaving the caller with exactly one owned reference.
    let raw = unsafe { qjs::JS_DupValue(ctx.as_raw().as_ptr(), value.as_raw()) };
    drop(value);
    raw
}

fn unsupported_value(value: &Value<'_>) -> ConversionError {
    ConversionError::Unsupported(format!(
        "unsupported JavaScript value of type `{}`; expected undefined, null, \
         boolean, number, bigint, string, Uint8Array, ArrayBuffer, ArrayBuffer view, \
         array or plain object",
        describe_value_type(value)
    ))
}

/// Checks whether `raw` is a plain object (prototype is `null` or `Object.prototype`).
///
/// Uses `JS_GetPrototype` directly and propagates any exception thrown by a `Proxy`
/// `getPrototypeOf` trap instead of silently treating the value as plain.
///
/// # Errors
/// Returns a [`JsError`] if querying the prototype throws a JavaScript exception.
pub fn is_plain_object(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<bool, JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `raw` is a live object value in `ctx`.
    let proto = unsafe { qjs::JS_GetPrototype(ctx_ptr, raw) };
    // SAFETY: `JS_IsException` only inspects the tag of `proto`.
    if unsafe { qjs::JS_IsException(proto) } {
        return Err(exception_details(&ctx.catch()));
    }
    // SAFETY: `JS_IsNull` only inspects the tag of `proto`.
    if unsafe { qjs::JS_IsNull(proto) } {
        return Ok(true);
    }
    // SAFETY: `proto` is an owned non-null object value in `ctx`.
    let grand_proto = unsafe { qjs::JS_GetPrototype(ctx_ptr, proto) };
    // SAFETY: `proto` is owned by this function.
    unsafe { qjs::JS_FreeValue(ctx_ptr, proto) };
    // SAFETY: `JS_IsException` only inspects the tag of `grand_proto`.
    if unsafe { qjs::JS_IsException(grand_proto) } {
        return Err(exception_details(&ctx.catch()));
    }
    // SAFETY: `JS_IsNull` only inspects the tag of `grand_proto`.
    let is_null = unsafe { qjs::JS_IsNull(grand_proto) };
    // SAFETY: `grand_proto` is owned by this function.
    unsafe { qjs::JS_FreeValue(ctx_ptr, grand_proto) };
    Ok(is_null)
}

fn number_to_js<'js>(ctx: &Ctx<'js>, value: f64) -> Value<'js> {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the value is checked to be an exact i32 before the cast"
    )]
    if value.fract() == 0.0
        && value >= f64::from(i32::MIN)
        && value <= f64::from(i32::MAX)
        && !(value == 0.0 && value.is_sign_negative())
    {
        Value::new_int(ctx.clone(), value as i32)
    } else {
        Value::new_number(ctx.clone(), value)
    }
}

/// Converts an engine-neutral [`OpValue`] into a `QuickJS` value.
///
/// # Errors
/// Returns an `rquickjs::Error` if JS allocation or conversion fails.
pub fn op_value_to_js<'js>(ctx: &Ctx<'js>, value: OpValue) -> rquickjs::Result<Value<'js>> {
    match value {
        OpValue::Void => Ok(Value::new_undefined(ctx.clone())),
        OpValue::Null => Ok(Value::new_null(ctx.clone())),
        OpValue::Bool(value) => Ok(Value::new_bool(ctx.clone(), value)),
        OpValue::Number(value) => Ok(number_to_js(ctx, value)),
        OpValue::BigInt(text) => big_int_from_string(ctx, &text),
        OpValue::Text(text) => Ok(JsString::from_str(ctx.clone(), &text)?.into_value()),
        OpValue::Bytes(bytes) => Ok(TypedArray::<u8>::new(ctx.clone(), bytes)?.into_value()),
        OpValue::MutableBytes(bytes) => {
            let bytes = bytes.borrow();
            Ok(TypedArray::<u8>::new_copy(ctx.clone(), bytes.as_slice())?.into_value())
        }
        OpValue::ArrayBuffer(bytes) => Ok(ArrayBuffer::new(ctx.clone(), bytes)?.into_value()),
        OpValue::Array(items) => {
            let array = Array::new(ctx.clone())?;
            for (index, item) in items.into_iter().enumerate() {
                array.set(index, op_value_to_js(ctx, item)?)?;
            }
            Ok(array.into_value())
        }
        OpValue::Object(entries) => {
            let object = Object::new(ctx.clone())?;
            for (key, item) in entries {
                let item = op_value_to_js(ctx, item)?;
                object.prop(
                    key.as_str(),
                    Property::from(item).writable().enumerable().configurable(),
                )?;
            }
            Ok(object.into_value())
        }
        OpValue::Error(error) => make_js_error(ctx, &error),
    }
}

pub(crate) fn op_value_ref_to_js<'js>(
    ctx: &Ctx<'js>,
    value: &OpValue,
) -> rquickjs::Result<Value<'js>> {
    match value {
        OpValue::Void => Ok(Value::new_undefined(ctx.clone())),
        OpValue::Null => Ok(Value::new_null(ctx.clone())),
        OpValue::Bool(value) => Ok(Value::new_bool(ctx.clone(), *value)),
        OpValue::Number(value) => Ok(number_to_js(ctx, *value)),
        OpValue::BigInt(text) => big_int_from_string(ctx, text),
        OpValue::Text(text) => Ok(JsString::from_str(ctx.clone(), text)?.into_value()),
        OpValue::Bytes(bytes) => {
            Ok(TypedArray::<u8>::new_copy(ctx.clone(), bytes.as_slice())?.into_value())
        }
        OpValue::MutableBytes(bytes) => {
            let bytes = bytes.borrow();
            Ok(TypedArray::<u8>::new_copy(ctx.clone(), bytes.as_slice())?.into_value())
        }
        OpValue::ArrayBuffer(bytes) => {
            Ok(ArrayBuffer::new_copy(ctx.clone(), bytes.as_slice())?.into_value())
        }
        OpValue::Array(items) => {
            let array = Array::new(ctx.clone())?;
            for (index, item) in items.iter().enumerate() {
                array.set(index, op_value_ref_to_js(ctx, item)?)?;
            }
            Ok(array.into_value())
        }
        OpValue::Object(entries) => {
            let object = Object::new(ctx.clone())?;
            for (key, item) in entries {
                let item = op_value_ref_to_js(ctx, item)?;
                object.prop(
                    key.as_str(),
                    Property::from(item).writable().enumerable().configurable(),
                )?;
            }
            Ok(object.into_value())
        }
        OpValue::Error(error) => make_js_error(ctx, error),
    }
}

pub(crate) fn engine_helpers<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    ctx.globals().get("__engineCore")
}

/// Formats a `QuickJS` `BigInt` value as a base-10 string via the engine helper.
///
/// Intended as the fallback path for values outside 64-bit integer range.
///
/// # Errors
/// Returns an `rquickjs::Error` if helper lookup or formatting fails.
pub fn big_int_to_string<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> rquickjs::Result<String> {
    let to_string: Function<'js> = engine_helpers(ctx)?.get("bigIntToString")?;
    let text: JsString<'js> = to_string.call((value,))?;
    text.to_string()
}

/// Parses a base-10 integer string into a `QuickJS` `BigInt`.
///
/// Uses native `JS_NewBigInt64`/`JS_NewBigUint64` for 64-bit values and falls back
/// to the engine `BigInt` constructor for wider integers.
///
/// # Errors
/// Returns an `rquickjs::Error` if conversion or helper lookup fails.
pub fn big_int_from_string<'js>(ctx: &Ctx<'js>, text: &str) -> rquickjs::Result<Value<'js>> {
    if let Ok(number) = text.parse::<i64>() {
        return Value::new_big_int(ctx.clone(), number);
    }
    if let Ok(number) = text.parse::<u64>() {
        // SAFETY: `ctx` is live and `JS_NewBigUint64` returns an owned JSValue or exception.
        let raw = unsafe { qjs::JS_NewBigUint64(ctx.as_raw().as_ptr(), number) };
        // SAFETY: `JS_IsException` only inspects the value tag.
        if unsafe { qjs::JS_IsException(raw) } {
            return Err(rquickjs::Error::Exception);
        }
        // SAFETY: `raw` is an owned non-exception JSValue created in `ctx`.
        return Ok(unsafe { Value::from_raw(ctx.clone(), raw) });
    }
    let from_string: Function<'js> = engine_helpers(ctx)?.get("bigIntFromString")?;
    from_string.call((text,))
}

pub(crate) fn error_property_arguments(error: &JsError) -> Vec<String> {
    let mut arguments = Vec::new();
    let has_code = error.properties.iter().any(|(key, _)| key == "code");
    let has_stack = error.properties.iter().any(|(key, _)| key == "stack");
    if !has_code && let Some(code) = &error.code {
        arguments.push("code".to_owned());
        arguments.push(code.clone());
    }
    if !has_stack && let Some(stack) = &error.stack {
        arguments.push("stack".to_owned());
        arguments.push(stack.clone());
    }
    for (key, value) in &error.properties {
        arguments.push(key.clone());
        arguments.push(value.clone());
    }
    arguments
}

pub(crate) fn make_js_error_with<'js>(
    make_error: &Function<'js>,
    error: &JsError,
) -> rquickjs::Result<Value<'js>> {
    if error.code.is_none() && error.stack.is_none() && error.properties.is_empty() {
        return make_error.call((error.name.as_str(), error.message.as_str()));
    }
    make_error.call((
        error.name.as_str(),
        error.message.as_str(),
        error_property_arguments(error),
    ))
}

/// Constructs a JavaScript error object preserving [`JsError`] class, message, and properties.
///
/// # Errors
/// Returns an `rquickjs::Error` if the error factory fails.
pub fn make_js_error<'js>(ctx: &Ctx<'js>, error: &JsError) -> rquickjs::Result<Value<'js>> {
    let make_error: Function<'js> = engine_helpers(ctx)?.get("makeError")?;
    make_js_error_with(&make_error, error)
}

/// Throws `error` as a JavaScript exception in `ctx` and returns the resulting `rquickjs::Error`.
#[must_use]
pub fn throw_js_error(ctx: &Ctx<'_>, error: &JsError) -> rquickjs::Error {
    match make_js_error(ctx, error) {
        Ok(value) => ctx.throw(value),
        Err(engine_error) => engine_error,
    }
}

/// Creates an immediately rejected JavaScript `Promise` carrying `error`.
///
/// # Errors
/// Returns an `rquickjs::Error` if error or promise construction fails.
pub fn make_rejected_promise<'js>(ctx: &Ctx<'js>, error: &JsError) -> rquickjs::Result<Value<'js>> {
    let err = make_js_error(ctx, error)?;
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `err` stays rooted across `JS_NewSettledPromise`,
    // which borrows `err.as_raw()` and returns a new owned rejected Promise or `JS_EXCEPTION`.
    let promise = unsafe { qjs::JS_NewSettledPromise(ctx_ptr, true, err.as_raw()) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(promise) } {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `promise` is a freshly created owned JSValue belonging to `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), promise) })
}
