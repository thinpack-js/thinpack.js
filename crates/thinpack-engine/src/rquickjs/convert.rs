use std::cell::RefCell;
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::rc::Rc;

use rquickjs::object::Property;
use rquickjs::{
    Array, ArrayBuffer, Ctx, Exception, Filter, Function, Object, String as JsString, TypedArray,
    Value, qjs,
};
use smallvec::SmallVec;

use super::BridgeHelpers;
use super::error::{RQuickJsError, describe_value_type, map_engine_error};
use super::ops::OpHelpers;
use crate::error::JsError;
use crate::value::OpValue;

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

pub(crate) fn argument_error_to_js(ctx: &Ctx<'_>, error: ConversionError) -> rquickjs::Error {
    match error {
        ConversionError::Unsupported(message) => Exception::throw_type(ctx, &message),
        ConversionError::QuickJs(error) => error,
    }
}

pub(crate) struct MutableView<'js> {
    value: Value<'js>,
    bytes: Rc<RefCell<Vec<u8>>>,
}

fn convert_one_arg<'js>(
    value: Value<'js>,
    is_mutable: bool,
    helpers: &OpHelpers<'js>,
    mutable_views: &mut Vec<MutableView<'js>>,
) -> Result<OpValue, ConversionError> {
    if is_mutable {
        let bytes = mutable_view_bytes(&value, helpers)?;
        let cell = Rc::new(RefCell::new(bytes));
        mutable_views.push(MutableView {
            value,
            bytes: Rc::clone(&cell),
        });
        Ok(OpValue::MutableBytes(cell))
    } else {
        js_value_to_op_value_with(value, Some(helpers))
    }
}

pub(crate) fn convert_args_small<'js>(
    values: Vec<Value<'js>>,
    mutable_buffer_mask: u64,
    helpers: &OpHelpers<'js>,
) -> Result<(SmallVec<[OpValue; 4]>, Vec<MutableView<'js>>), ConversionError> {
    let mut args = SmallVec::with_capacity(values.len());
    let mut mutable_views = Vec::new();
    let mut mask = mutable_buffer_mask;
    for value in values {
        args.push(convert_one_arg(
            value,
            mask & 1 != 0,
            helpers,
            &mut mutable_views,
        )?);
        mask >>= 1;
    }
    Ok((args, mutable_views))
}

pub(crate) fn convert_args_vec<'js>(
    values: Vec<Value<'js>>,
    mutable_buffer_mask: u64,
    helpers: &OpHelpers<'js>,
) -> Result<(Vec<OpValue>, Vec<MutableView<'js>>), ConversionError> {
    let mut args = Vec::with_capacity(values.len());
    let mut mutable_views = Vec::new();
    let mut mask = mutable_buffer_mask;
    for value in values {
        args.push(convert_one_arg(
            value,
            mask & 1 != 0,
            helpers,
            &mut mutable_views,
        )?);
        mask >>= 1;
    }
    Ok((args, mutable_views))
}

pub(crate) fn write_mutable_views<'js>(
    ctx: &Ctx<'js>,
    views: Vec<MutableView<'js>>,
    helpers: &OpHelpers<'js>,
) -> rquickjs::Result<()> {
    for view in views {
        let MutableView { value, bytes } = view;
        let bytes = bytes.borrow();
        if let Some(raw) = uint8_array_raw_mut(&value)
            && raw.len() == bytes.len()
        {
            // SAFETY: `raw` points to the live, mutable Uint8Array backing store
            // in `ctx`, and the copy does not run JavaScript or retain the pointer.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    raw.cast::<u8>().as_ptr(),
                    bytes.len(),
                );
            }
            continue;
        }
        let source = TypedArray::<u8>::new_copy(ctx.clone(), bytes.as_slice())?;
        let error: String = helpers
            .write_array_buffer_view_bytes
            .call((value, source))?;
        if !error.is_empty() {
            let value = make_js_error_with(&helpers.make_error, &JsError::generic(error))?;
            return Err(ctx.throw(value));
        }
    }
    Ok(())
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
/// Returns `None` for detached buffers, clearing any `QuickJS` exception raised
/// while checking the buffer.
#[must_use]
pub fn array_buffer_raw(ctx: &Ctx<'_>, value: qjs::JSValue) -> Option<NonNull<[u8]>> {
    let mut len = MaybeUninit::<qjs::size_t>::uninit();
    // SAFETY: `JS_GetArrayBuffer` returns the backing store pointer and length for
    // an ArrayBuffer value, or throws for a detached buffer; it never runs JavaScript.
    let ptr = unsafe { qjs::JS_GetArrayBuffer(ctx.as_raw().as_ptr(), len.as_mut_ptr(), value) };
    // SAFETY: `JS_GetArrayBuffer` writes `len` on both success and failure.
    let len = usize::try_from(unsafe { len.assume_init() }).ok()?;
    if ptr.is_null() {
        if ctx.has_exception() {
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

/// Reads a typed array's live `byteLength`.
///
/// `QuickJS`'s `JS_GetUint8Array` and `JS_GetTypedArrayBuffer` report the
/// cached `ta->length`, which is stale for length-tracking views over resized
/// `ArrayBuffer`s (or grown `SharedArrayBuffer`s). Reading `byteLength` first
/// returns the live view length before any backing-store pointer is acquired.
fn typed_array_live_byte_length(ctx: &Ctx<'_>, value: qjs::JSValue) -> Option<usize> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `value` is a typed array object in `ctx`; `JS_GetPropertyStr`
    // returns an owned JSValue or `JS_EXCEPTION`.
    let prop = unsafe { qjs::JS_GetPropertyStr(ctx_ptr, value, c"byteLength".as_ptr()) };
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
        let mut float_len = 0.0_f64;
        // SAFETY: `prop` is a live float64 value in `ctx`.
        let rc = unsafe { qjs::JS_ToFloat64(ctx_ptr, &raw mut float_len, prop) };
        if rc < 0 {
            let _ = ctx.catch();
            None
        } else if float_len.is_finite() && float_len >= 0.0 && float_len.fract() == 0.0 {
            let mut int_len = 0_i64;
            // SAFETY: `prop` is a live non-negative integral float64 value in `ctx`.
            let rc = unsafe { qjs::JS_ToInt64(ctx_ptr, &raw mut int_len, prop) };
            if rc < 0 {
                let _ = ctx.catch();
                None
            } else {
                usize::try_from(int_len).ok()
            }
        } else {
            None
        }
    } else {
        None
    };
    // SAFETY: `prop` is an owned JSValue returned by `JS_GetPropertyStr`.
    unsafe { qjs::JS_FreeValue(ctx_ptr, prop) };
    byte_len
}

/// Returns a raw pointer to a typed array's live bytes without copying.
///
/// `value` must be a typed array object in `ctx`. When `require_mutable`
/// is `true`, views backed by an immutable `ArrayBuffer` return `None`. Also
/// returns `None` for detached or out-of-bounds views, clearing any `QuickJS`
/// exception raised while checking the view.
#[must_use]
pub fn typed_array_raw_inner(
    ctx: &Ctx<'_>,
    value: qjs::JSValue,
    require_mutable: bool,
) -> Option<NonNull<[u8]>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // Query the live `byteLength` BEFORE obtaining any raw backing-store
    // pointer so property access cannot invalidate the pointer.
    let live_len = typed_array_live_byte_length(ctx, value)?;

    let mut offset = MaybeUninit::<qjs::size_t>::uninit();
    // SAFETY: `value` is a typed array in `ctx`; `JS_GetTypedArrayBuffer` returns
    // an owned ArrayBuffer value or throws for a detached/out-of-bounds view.
    let buffer = unsafe {
        qjs::JS_GetTypedArrayBuffer(
            ctx_ptr,
            value,
            offset.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `buffer`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(buffer) } == qjs::JS_TAG_EXCEPTION {
        let _ = ctx.catch();
        return None;
    }
    // SAFETY: `buffer` is an owned JSValue returned by `JS_GetTypedArrayBuffer`;
    // `JS_IsImmutableArrayBuffer` returns 1 for immutable ArrayBuffers, 0 for
    // mutable ones, and -1 for SharedArrayBuffer or non-ArrayBuffer values.
    if require_mutable && unsafe { qjs::JS_IsImmutableArrayBuffer(buffer) } > 0 {
        // SAFETY: `buffer` is an owned JSValue returned by `JS_GetTypedArrayBuffer`.
        unsafe { qjs::JS_FreeValue(ctx_ptr, buffer) };
        return None;
    }
    let mut buffer_len = MaybeUninit::<qjs::size_t>::uninit();
    // SAFETY: `buffer` is an owned ArrayBuffer value in `ctx`; fetching its current
    // backing store does not run JavaScript.
    let data = unsafe { qjs::JS_GetArrayBuffer(ctx_ptr, buffer_len.as_mut_ptr(), buffer) };
    // SAFETY: `offset` is initialized by the successful `JS_GetTypedArrayBuffer`
    // call and `buffer_len` is initialized by `JS_GetArrayBuffer`.
    let (offset, buffer_len) = unsafe { (offset.assume_init(), buffer_len.assume_init()) };
    let result = if data.is_null() {
        if ctx.has_exception() {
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
            usize::try_from(buffer_len).ok(),
        ) {
            (Some(offset), Some(buffer_len))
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
    };
    // SAFETY: `buffer` is an owned JSValue returned by `JS_GetTypedArrayBuffer`.
    unsafe { qjs::JS_FreeValue(ctx_ptr, buffer) };
    result
}

/// Returns a raw pointer to a mutable `Uint8Array`'s bytes without copying.
///
/// Returns `None` for other values, immutable backing buffers, and detached or
/// out-of-bounds views, clearing any `QuickJS` exception raised while checking
/// the view.
fn uint8_array_raw_mut(value: &Value<'_>) -> Option<NonNull<[u8]>> {
    if !value.is_object() {
        return None;
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the class of an object value.
    let array_type = unsafe { qjs::JS_GetTypedArrayType(value.as_raw()) };
    if !is_uint8_array_type(array_type) {
        return None;
    }
    typed_array_raw_inner(value.ctx(), value.as_raw(), true)
}

fn mutable_view_bytes<'js>(
    value: &Value<'js>,
    helpers: &OpHelpers<'js>,
) -> Result<Vec<u8>, ConversionError> {
    if value.is_object() {
        // SAFETY: `JS_GetTypedArrayType` only inspects the class of an object value.
        if unsafe { qjs::JS_GetTypedArrayType(value.as_raw()) } >= 0 {
            let raw =
                typed_array_raw_inner(value.ctx(), value.as_raw(), false).ok_or_else(|| {
                    ConversionError::Unsupported("detached ArrayBuffer view".to_owned())
                })?;
            // SAFETY: the backing store remains alive while `value` is borrowed;
            // the bytes are copied into an owned Vec before any JavaScript runs.
            return Ok(unsafe { raw.as_ref() }.to_vec());
        }
    }
    let view: Value<'js> = helpers.array_buffer_view_bytes.call((value,))?;
    if view.is_null() || view.is_undefined() {
        return Err(ConversionError::Unsupported(
            "expected Uint8Array".to_owned(),
        ));
    }
    let typed = TypedArray::<u8>::from_value(view)?;
    // SAFETY: the bytes are copied into an owned Vec before any further JavaScript runs.
    unsafe { typed.as_bytes() }
        .map(<[u8]>::to_vec)
        .ok_or_else(|| ConversionError::Unsupported("detached ArrayBuffer view".to_owned()))
}

pub(crate) fn js_string_to_rust(value: &JsString<'_>) -> rquickjs::Result<String> {
    js_string_into_rust(value.clone())
}

fn js_string_into_rust(value: JsString<'_>) -> rquickjs::Result<String> {
    let cstring = value.to_cstring()?;
    Ok(thinpack_napi::wtf8_to_string(cstring.as_bytes()))
}

pub(crate) fn js_value_to_op_value_raw(value: Value<'_>) -> Result<OpValue, ConversionError> {
    js_value_to_op_value_with(value, None)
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

/// Converts an engine-neutral [`OpValue`] into a `QuickJS` value.
///
/// # Errors
/// Returns an `rquickjs::Error` if JS allocation or conversion fails.
pub fn op_value_to_js<'js>(ctx: &Ctx<'js>, value: OpValue) -> rquickjs::Result<Value<'js>> {
    op_value_to_js_with(ctx, value, ToJsHelpers::None)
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

fn js_value_to_op_value_with<'js>(
    value: Value<'js>,
    helpers: Option<&OpHelpers<'js>>,
) -> Result<OpValue, ConversionError> {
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
        let text = if let Some(helpers) = helpers {
            big_int_to_string_with(value, &helpers.big_int_to_string)?
        } else {
            let ctx = value.ctx().clone();
            let to_string: Function<'js> = engine_helpers(&ctx)?.get("bigIntToString")?;
            big_int_to_string_with(value, &to_string)?
        };
        return Ok(OpValue::BigInt(text));
    }
    if value.is_array() {
        let array = value
            .try_into_array()
            .expect("array value converts to a JS array");
        let mut items = Vec::with_capacity(array.len());
        for item in array.iter::<Value<'_>>() {
            items.push(js_value_to_op_value_with(item?, helpers)?);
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
        if is_plain_object(object) {
            let mut entries = Vec::new();
            for property in object.own_props::<String, Value<'_>>(Filter::default()) {
                let (key, item) = property?;
                entries.push((key, js_value_to_op_value_with(item, helpers)?));
            }
            return Ok(OpValue::Object(entries));
        }
        let view: Value<'js> = if let Some(helpers) = helpers {
            helpers.array_buffer_view_bytes.call((&value,))?
        } else {
            let ctx = value.ctx().clone();
            let to_bytes: Function<'js> = engine_helpers(&ctx)?.get("arrayBufferViewBytes")?;
            to_bytes.call((&value,))?
        };
        if !view.is_null() && !view.is_undefined() {
            let typed = TypedArray::<u8>::from_value(view)?;
            // SAFETY: the bytes are copied before any further JavaScript runs.
            return unsafe { typed.as_bytes() }
                .map(<[u8]>::to_vec)
                .map(OpValue::ArrayBuffer)
                .ok_or_else(|| {
                    ConversionError::Unsupported("detached ArrayBuffer view".to_owned())
                });
        }
    }

    Err(unsupported_value(&value))
}

fn unsupported_value(value: &Value<'_>) -> ConversionError {
    ConversionError::Unsupported(format!(
        "unsupported JavaScript value of type `{}`; expected undefined, null, \
         boolean, number, bigint, string, Uint8Array, ArrayBuffer, ArrayBuffer view, \
         array or plain object",
        describe_value_type(value)
    ))
}

fn is_plain_object(object: &Object<'_>) -> bool {
    object
        .get_prototype()
        .is_none_or(|prototype| prototype.get_prototype().is_none())
}

#[derive(Clone, Copy)]
pub(crate) enum ToJsHelpers<'a, 'js> {
    None,
    Op(&'a OpHelpers<'js>),
    Bridge(&'a RefCell<BridgeHelpers>),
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

pub(crate) fn op_value_to_js_with<'js>(
    ctx: &Ctx<'js>,
    value: OpValue,
    helpers: ToJsHelpers<'_, 'js>,
) -> rquickjs::Result<Value<'js>> {
    match value {
        OpValue::Void => Ok(Value::new_undefined(ctx.clone())),
        OpValue::Null => Ok(Value::new_null(ctx.clone())),
        OpValue::Bool(value) => Ok(Value::new_bool(ctx.clone(), value)),
        OpValue::Number(value) => Ok(number_to_js(ctx, value)),
        OpValue::BigInt(text) => big_int_from_string_with(ctx, &text, helpers),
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
                array.set(index, op_value_to_js_with(ctx, item, helpers)?)?;
            }
            Ok(array.into_value())
        }
        OpValue::Object(entries) => {
            let object = Object::new(ctx.clone())?;
            for (key, item) in entries {
                let item = op_value_to_js_with(ctx, item, helpers)?;
                object.prop(
                    key.as_str(),
                    Property::from(item).writable().enumerable().configurable(),
                )?;
            }
            Ok(object.into_value())
        }
        OpValue::Error(error) => make_js_error_for_helpers(ctx, &error, helpers),
    }
}

pub(crate) fn op_value_ref_to_js<'js>(
    ctx: &Ctx<'js>,
    value: &OpValue,
) -> rquickjs::Result<Value<'js>> {
    op_value_ref_to_js_with(ctx, value, ToJsHelpers::None)
}

fn op_value_ref_to_js_with<'js>(
    ctx: &Ctx<'js>,
    value: &OpValue,
    helpers: ToJsHelpers<'_, 'js>,
) -> rquickjs::Result<Value<'js>> {
    match value {
        OpValue::Void => Ok(Value::new_undefined(ctx.clone())),
        OpValue::Null => Ok(Value::new_null(ctx.clone())),
        OpValue::Bool(value) => Ok(Value::new_bool(ctx.clone(), *value)),
        OpValue::Number(value) => Ok(number_to_js(ctx, *value)),
        OpValue::BigInt(text) => big_int_from_string_with(ctx, text, helpers),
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
                array.set(index, op_value_ref_to_js_with(ctx, item, helpers)?)?;
            }
            Ok(array.into_value())
        }
        OpValue::Object(entries) => {
            let object = Object::new(ctx.clone())?;
            for (key, item) in entries {
                let item = op_value_ref_to_js_with(ctx, item, helpers)?;
                object.prop(
                    key.as_str(),
                    Property::from(item).writable().enumerable().configurable(),
                )?;
            }
            Ok(object.into_value())
        }
        OpValue::Error(error) => make_js_error_for_helpers(ctx, error, helpers),
    }
}

pub(crate) fn engine_helpers<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    ctx.globals().get("__engineCore")
}

fn big_int_to_string_with<'js>(
    value: Value<'js>,
    to_string: &Function<'js>,
) -> Result<String, ConversionError> {
    let text: JsString<'_> = to_string.call((value,))?;
    Ok(text.to_string()?)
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
    big_int_from_string_with(ctx, text, ToJsHelpers::None)
}

fn big_int_from_string_with<'js>(
    ctx: &Ctx<'js>,
    text: &str,
    helpers: ToJsHelpers<'_, 'js>,
) -> rquickjs::Result<Value<'js>> {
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
    match helpers {
        ToJsHelpers::Op(helpers) => helpers.big_int_from_string.call((text,)),
        ToJsHelpers::Bridge(bridge) => {
            let from_string = bridge.borrow().big_int_from_string(ctx)?;
            from_string.call((text,))
        }
        ToJsHelpers::None => {
            let from_string: Function<'js> = engine_helpers(ctx)?.get("bigIntFromString")?;
            from_string.call((text,))
        }
    }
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
    make_error.call((
        error.name.as_str(),
        error.message.as_str(),
        error_property_arguments(error),
    ))
}

fn make_js_error_for_helpers<'js>(
    ctx: &Ctx<'js>,
    error: &JsError,
    helpers: ToJsHelpers<'_, 'js>,
) -> rquickjs::Result<Value<'js>> {
    match helpers {
        ToJsHelpers::Op(helpers) => make_js_error_with(&helpers.make_error, error),
        ToJsHelpers::Bridge(bridge) => {
            let make_error = bridge.borrow().make_error(ctx)?;
            make_js_error_with(&make_error, error)
        }
        ToJsHelpers::None => {
            let make_error: Function<'js> = engine_helpers(ctx)?.get("makeError")?;
            make_js_error_with(&make_error, error)
        }
    }
}

/// Constructs a JavaScript error object preserving [`JsError`] class, message, and properties.
///
/// # Errors
/// Returns an `rquickjs::Error` if the error factory fails.
pub fn make_js_error<'js>(ctx: &Ctx<'js>, error: &JsError) -> rquickjs::Result<Value<'js>> {
    make_js_error_for_helpers(ctx, error, ToJsHelpers::None)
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
    let mut err_raw = err.as_raw();
    let mut resolving = [qjs::JS_UNDEFINED, qjs::JS_UNDEFINED];
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `resolving` has space for two owned JSValues.
    let promise = unsafe { qjs::JS_NewPromiseCapability(ctx_ptr, resolving.as_mut_ptr()) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(promise) } {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `resolving[1]` is the reject function; `err` keeps `err_raw` alive across the call.
    let res = unsafe {
        qjs::JS_Call(
            ctx_ptr,
            resolving[1],
            qjs::JS_UNDEFINED,
            1,
            &raw mut err_raw,
        )
    };
    // SAFETY: `resolving` entries are owned JSValues returned by `JS_NewPromiseCapability`.
    unsafe {
        qjs::JS_FreeValue(ctx_ptr, resolving[0]);
        qjs::JS_FreeValue(ctx_ptr, resolving[1]);
    }
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(res) } {
        // SAFETY: `promise` is owned by this function.
        unsafe { qjs::JS_FreeValue(ctx_ptr, promise) };
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `res` is owned and discarded; `promise` transfers ownership to `Value`.
    unsafe {
        qjs::JS_FreeValue(ctx_ptr, res);
        Ok(Value::from_raw(ctx.clone(), promise))
    }
}

pub(crate) fn throw_op_error<'js>(
    ctx: &Ctx<'js>,
    error: &JsError,
    make_error: &Function<'js>,
) -> rquickjs::Result<Value<'js>> {
    let value = make_js_error_with(make_error, error)?;
    Err(ctx.throw(value))
}
