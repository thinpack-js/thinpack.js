//! Direct serde conversion over `rquickjs::Value` without an intermediate [`OpValue`] DOM.

use std::fmt;
use std::marker::PhantomData;
use std::mem::ManuallyDrop;

use ::serde::de::value::{MapAccessDeserializer, SeqDeserializer, StrDeserializer};
use ::serde::de::{self, DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use ::serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant, Serializer,
};
use thinpack_engine::rquickjs::{Ctx, Value, qjs};
use thinpack_engine::{
    JsError, big_int_from_string, exception_details, is_plain_object, value_into_raw,
};

use crate::convert::{
    MAX_SAFE_I64, MAX_SAFE_U64, MIN_SAFE_I64, parse_safe_integer, safe_i64_to_f64,
    safe_i128_to_f64, safe_u64_to_f64, safe_u128_to_f64,
};
use crate::qjs_convert::{
    BigIntValue, JsStrGuard, RawCStr, any_buffer_raw, bigint_as_any, is_nullish,
    new_bigint_i64_raw, new_bigint_u64_raw, number_to_js_raw, qjs_to_string, read_number,
    value_tag,
};

const DEFINE_PROP_FLAGS: qjs::c_int = (qjs::JS_PROP_C_W_E | qjs::JS_PROP_THROW).cast_signed();
const OWN_ENUM_STRING_FLAGS: qjs::c_int =
    (qjs::JS_GPN_STRING_MASK | qjs::JS_GPN_ENUM_ONLY).cast_signed();

/// Deserializes a structured Rust value directly from an `rquickjs::Value`.
///
/// Objects, arrays, byte buffers, and scalars follow serde's data model. Shape and type
/// mismatches map to `TypeError`; custom serde errors map to generic `Error`.
///
/// # Errors
/// Returns a [`JsError`] when `value` cannot be deserialized into `T`.
pub fn from_serde_js<'js, T: DeserializeOwned>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<T, JsError> {
    from_serde_qjs(ctx, value.as_raw())
}

/// Serializes a structured Rust value directly into an `rquickjs::Value`.
///
/// Structs/maps become plain JS objects, sequences/tuples become JS arrays, `None` and
/// unit become `null`, `serialize_bytes` becomes `Uint8Array`, and large integers become
/// `BigInt`. Externally tagged enum variants use `{"Variant": payload}`; unit variants
/// use their name.
///
/// # Errors
/// Returns a [`JsError`] when serialization or JS allocation fails.
pub fn to_serde_js<'js, T: Serialize + ?Sized>(
    ctx: &Ctx<'js>,
    value: &T,
) -> Result<Value<'js>, JsError> {
    let raw = to_serde_qjs(ctx, value)?;
    // SAFETY: `raw` is an owned non-exception JSValue created in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}

#[doc(hidden)]
pub fn from_serde_qjs<T: DeserializeOwned>(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<T, JsError> {
    T::deserialize(JsDeserializer { ctx, raw }).map_err(BridgeError::into_op_error)
}

#[doc(hidden)]
pub fn to_serde_qjs<T: Serialize + ?Sized>(
    ctx: &Ctx<'_>,
    value: &T,
) -> Result<qjs::JSValue, JsError> {
    value
        .serialize(JsSerializer { ctx })
        .map_err(BridgeError::into_op_error)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BridgeError(JsError);

impl BridgeError {
    fn type_error(message: impl Into<String>) -> Self {
        Self(JsError::type_error(message))
    }

    fn generic(message: impl Into<String>) -> Self {
        Self(JsError::generic(message))
    }

    fn take_exception(ctx: &Ctx<'_>) -> Self {
        Self(exception_details(&ctx.catch()))
    }

    fn from_rquickjs(ctx: &Ctx<'_>, error: &thinpack_engine::rquickjs::Error) -> Self {
        if matches!(error, thinpack_engine::rquickjs::Error::Exception) {
            return Self::take_exception(ctx);
        }
        Self::generic(error.to_string())
    }

    fn into_op_error(self) -> JsError {
        self.0
    }
}

impl From<JsError> for BridgeError {
    fn from(error: JsError) -> Self {
        Self(error)
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for BridgeError {}

impl de::Error for BridgeError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::generic(message.to_string())
    }

    fn invalid_type(unexpected: de::Unexpected<'_>, expected: &dyn de::Expected) -> Self {
        Self::type_error(format!("invalid type: {unexpected}, expected {expected}"))
    }

    fn invalid_value(unexpected: de::Unexpected<'_>, expected: &dyn de::Expected) -> Self {
        Self::type_error(format!("invalid value: {unexpected}, expected {expected}"))
    }

    fn invalid_length(len: usize, expected: &dyn de::Expected) -> Self {
        Self::type_error(format!("invalid length {len}, expected {expected}"))
    }

    fn unknown_variant(variant: &str, expected: &'static [&'static str]) -> Self {
        Self::type_error(format!(
            "unknown variant `{variant}`, expected one of {expected:?}"
        ))
    }

    fn unknown_field(field: &str, expected: &'static [&'static str]) -> Self {
        Self::type_error(format!(
            "unknown field `{field}`, expected one of {expected:?}"
        ))
    }

    fn missing_field(field: &'static str) -> Self {
        Self::type_error(format!("missing field `{field}`"))
    }

    fn duplicate_field(field: &'static str) -> Self {
        Self::type_error(format!("duplicate field `{field}`"))
    }
}

impl ser::Error for BridgeError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self::generic(message.to_string())
    }
}

type BridgeResult<T> = Result<T, BridgeError>;

fn describe_raw(raw: qjs::JSValue) -> &'static str {
    match value_tag(raw) {
        qjs::JS_TAG_UNDEFINED | qjs::JS_TAG_UNINITIALIZED => "undefined",
        qjs::JS_TAG_NULL => "null",
        qjs::JS_TAG_BOOL => "boolean",
        qjs::JS_TAG_INT | qjs::JS_TAG_FLOAT64 => "number",
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => "bigint",
        qjs::JS_TAG_STRING | qjs::JS_TAG_STRING_ROPE => "string",
        qjs::JS_TAG_SYMBOL => "symbol",
        qjs::JS_TAG_OBJECT => {
            // SAFETY: tag verified as `JS_TAG_OBJECT`; predicates only inspect class ids.
            if unsafe { qjs::JS_IsArray(raw) } {
                return "array";
            }
            // SAFETY: tag verified as `JS_TAG_OBJECT`; `JS_IsArrayBuffer` only inspects class id.
            if unsafe { qjs::JS_IsArrayBuffer(raw) } {
                return "ArrayBuffer";
            }
            // SAFETY: tag verified as `JS_TAG_OBJECT`; `JS_GetTypedArrayType` only inspects class id.
            if unsafe { qjs::JS_GetTypedArrayType(raw) } >= 0 {
                return "Uint8Array";
            }
            // SAFETY: tag verified as `JS_TAG_OBJECT`; `JS_IsDataView` only inspects class id.
            if unsafe { qjs::JS_IsDataView(raw) } {
                return "DataView";
            }
            "object"
        }
        _ => "unknown",
    }
}

fn invalid_type(raw: qjs::JSValue, expected: &str) -> BridgeError {
    BridgeError::type_error(format!(
        "invalid type: {}, expected {expected}",
        describe_raw(raw)
    ))
}

/// Owned raw `QuickJS` value released automatically on drop unless unwrapped via `into_raw`.
struct OwnedValue<'ctx> {
    ctx: *mut qjs::JSContext,
    raw: qjs::JSValue,
    _ctx: PhantomData<&'ctx ()>,
}

impl OwnedValue<'_> {
    const fn new(ctx: *mut qjs::JSContext, raw: qjs::JSValue) -> Self {
        Self {
            ctx,
            raw,
            _ctx: PhantomData,
        }
    }

    fn into_raw(self) -> qjs::JSValue {
        ManuallyDrop::new(self).raw
    }
}

impl Drop for OwnedValue<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is owned by this guard for `self.ctx`.
        unsafe { qjs::JS_FreeValue(self.ctx, self.raw) };
    }
}

/// Owned `QuickJS` enumerable string property table freed via `JS_FreePropertyEnum`.
struct OwnProps<'ctx> {
    ctx: *mut qjs::JSContext,
    tab: *mut qjs::JSPropertyEnum,
    len: u32,
    index: u32,
    _ctx: PhantomData<&'ctx ()>,
}

impl<'ctx> OwnProps<'ctx> {
    fn new(ctx: &'ctx Ctx<'_>, object: qjs::JSValue) -> BridgeResult<Self> {
        let ctx_ptr = ctx.as_raw().as_ptr();
        let mut tab: *mut qjs::JSPropertyEnum = std::ptr::null_mut();
        let mut len: u32 = 0;
        // SAFETY: `ctx_ptr` is live and `object` is a rooted object value in `ctx`.
        if unsafe {
            qjs::JS_GetOwnPropertyNames(
                ctx_ptr,
                &raw mut tab,
                &raw mut len,
                object,
                OWN_ENUM_STRING_FLAGS,
            )
        } < 0
        {
            return Err(BridgeError::take_exception(ctx));
        }
        Ok(Self {
            ctx: ctx_ptr,
            tab,
            len,
            index: 0,
            _ctx: PhantomData,
        })
    }

    const fn len(&self) -> u32 {
        self.len
    }

    fn next_atom(&mut self) -> Option<qjs::JSAtom> {
        if self.index >= self.len {
            return None;
        }
        // SAFETY: `self.index < self.len`, and `self.tab` holds `self.len` initialized entries
        // owned by `self` until `Drop`.
        let atom = unsafe { (*self.tab.add(self.index as usize)).atom };
        self.index += 1;
        Some(atom)
    }
}

impl Drop for OwnProps<'_> {
    fn drop(&mut self) {
        if !self.tab.is_null() {
            // SAFETY: `self.tab` and its `self.len` atoms were returned by `JS_GetOwnPropertyNames`.
            unsafe { qjs::JS_FreePropertyEnum(self.ctx, self.tab, self.len) };
        }
    }
}

fn atom_to_cstr<'ctx>(ctx: &'ctx Ctx<'_>, atom: qjs::JSAtom) -> BridgeResult<RawCStr<'ctx>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut len: qjs::size_t = 0;
    // SAFETY: `ctx_ptr` is live and `atom` is owned by the caller's live `OwnProps`.
    let ptr = unsafe { qjs::JS_AtomToCStringLen(ctx_ptr, &raw mut len, atom) };
    if ptr.is_null() {
        return Err(BridgeError::take_exception(ctx));
    }
    let Ok(len) = usize::try_from(len) else {
        // SAFETY: `ptr` was returned by `JS_AtomToCStringLen` for `ctx_ptr`.
        unsafe { qjs::JS_FreeCString(ctx_ptr, ptr) };
        return Err(BridgeError::generic("property key length exceeds usize"));
    };
    // SAFETY: `ptr` is non-null and returned by `JS_AtomToCStringLen` for `ctx_ptr`.
    Ok(unsafe { RawCStr::from_parts(ctx_ptr, ptr, len) })
}

fn get_property_raw<'ctx>(
    ctx: &'ctx Ctx<'_>,
    object: qjs::JSValue,
    atom: qjs::JSAtom,
) -> BridgeResult<OwnedValue<'ctx>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live, `object` is rooted in `ctx`, and `atom` is live.
    let raw = unsafe { qjs::JS_GetProperty(ctx_ptr, object, atom) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(OwnedValue::new(ctx_ptr, raw))
}

fn get_property_uint32_raw<'ctx>(
    ctx: &'ctx Ctx<'_>,
    array: qjs::JSValue,
    index: u32,
) -> BridgeResult<OwnedValue<'ctx>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `array` is a rooted object value in `ctx`.
    let raw = unsafe { qjs::JS_GetPropertyUint32(ctx_ptr, array, index) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(OwnedValue::new(ctx_ptr, raw))
}

fn array_len(ctx: &Ctx<'_>, array: qjs::JSValue) -> BridgeResult<usize> {
    let mut len: i64 = 0;
    // SAFETY: `ctx` is live and `array` is a rooted object value in `ctx`.
    if unsafe { qjs::JS_GetLength(ctx.as_raw().as_ptr(), array, &raw mut len) } < 0 {
        return Err(BridgeError::take_exception(ctx));
    }
    usize::try_from(len).map_err(|_| BridgeError::generic("array length out of range"))
}

fn new_object_raw<'ctx>(ctx: &'ctx Ctx<'_>) -> BridgeResult<OwnedValue<'ctx>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `JS_NewObject` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewObject(ctx_ptr) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(OwnedValue::new(ctx_ptr, raw))
}

fn new_array_raw<'ctx>(ctx: &'ctx Ctx<'_>) -> BridgeResult<OwnedValue<'ctx>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `JS_NewArray` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewArray(ctx_ptr) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(OwnedValue::new(ctx_ptr, raw))
}

fn new_string_raw(ctx: &Ctx<'_>, text: &str) -> BridgeResult<qjs::JSValue> {
    let len = qjs::size_t::try_from(text.len())
        .map_err(|_| BridgeError::generic("string length exceeds platform size_t"))?;
    // SAFETY: `ctx` is live and `text` points to `len` valid UTF-8 bytes.
    let raw = unsafe { qjs::JS_NewStringLen(ctx.as_raw().as_ptr(), text.as_ptr().cast(), len) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(raw)
}

fn new_uint8_array_copy_raw(ctx: &Ctx<'_>, value: &[u8]) -> BridgeResult<qjs::JSValue> {
    let len = qjs::size_t::try_from(value.len())
        .map_err(|_| BridgeError::generic("byte buffer length exceeds platform size_t"))?;
    let ptr = if len == 0 {
        std::ptr::null()
    } else {
        value.as_ptr()
    };
    // SAFETY: `ctx` is live, and `ptr` is null for `len == 0` or points to `len` initialized bytes.
    let raw = unsafe { qjs::JS_NewUint8ArrayCopy(ctx.as_raw().as_ptr(), ptr, len) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(raw)
}

/// Owned raw `QuickJS` atom released automatically on drop.
struct OwnedAtom<'ctx> {
    ctx: *mut qjs::JSContext,
    atom: qjs::JSAtom,
    _ctx: PhantomData<&'ctx ()>,
}

impl Drop for OwnedAtom<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.atom` is owned by this guard for `self.ctx`.
        unsafe { qjs::JS_FreeAtom(self.ctx, self.atom) };
    }
}

fn atom_from_str<'ctx>(ctx: &'ctx Ctx<'_>, key: &str) -> BridgeResult<OwnedAtom<'ctx>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let len = qjs::size_t::try_from(key.len())
        .map_err(|_| BridgeError::generic("property name length exceeds platform size_t"))?;
    // SAFETY: `ctx_ptr` is live and `key` points to `len` UTF-8 bytes.
    let atom = unsafe { qjs::JS_NewAtomLen(ctx_ptr, key.as_ptr().cast(), len) };
    if atom == qjs::JS_ATOM_NULL {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(OwnedAtom {
        ctx: ctx_ptr,
        atom,
        _ctx: PhantomData,
    })
}

fn atom_from_u32<'ctx>(ctx: &'ctx Ctx<'_>, value: u32) -> BridgeResult<OwnedAtom<'ctx>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live; `JS_NewAtomUInt32` returns an owned atom or `JS_ATOM_NULL`.
    let atom = unsafe { qjs::JS_NewAtomUInt32(ctx_ptr, value) };
    if atom == qjs::JS_ATOM_NULL {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(OwnedAtom {
        ctx: ctx_ptr,
        atom,
        _ctx: PhantomData,
    })
}

fn atom_from_u64<'ctx>(ctx: &'ctx Ctx<'_>, mut value: u64) -> BridgeResult<OwnedAtom<'ctx>> {
    if let Ok(small) = u32::try_from(value) {
        return atom_from_u32(ctx, small);
    }
    let mut buf = [0_u8; 20];
    let mut idx = buf.len();
    while value > 0 {
        idx -= 1;
        buf[idx] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    // SAFETY: `buf[idx..]` contains only ASCII digits.
    let text = unsafe { std::str::from_utf8_unchecked(&buf[idx..]) };
    atom_from_str(ctx, text)
}

fn atom_from_i64<'ctx>(ctx: &'ctx Ctx<'_>, value: i64) -> BridgeResult<OwnedAtom<'ctx>> {
    if let Ok(unsigned) = u64::try_from(value) {
        return atom_from_u64(ctx, unsigned);
    }
    let mut buf = [0_u8; 21];
    let mut idx = buf.len();
    let mut mag = value.unsigned_abs();
    while mag > 0 {
        idx -= 1;
        buf[idx] = b'0' + (mag % 10) as u8;
        mag /= 10;
    }
    idx -= 1;
    buf[idx] = b'-';
    // SAFETY: `buf[idx..]` contains only `'-'` and ASCII digits.
    let text = unsafe { std::str::from_utf8_unchecked(&buf[idx..]) };
    atom_from_str(ctx, text)
}

fn define_own_prop_atom(
    ctx: &Ctx<'_>,
    object: qjs::JSValue,
    atom: &OwnedAtom<'_>,
    value: qjs::JSValue,
) -> BridgeResult<()> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live, `object` is a rooted object in `ctx`, `atom.atom` is live,
    // and `JS_DefinePropertyValue` unconditionally consumes `value` even on failure.
    let result = unsafe {
        qjs::JS_DefinePropertyValue(ctx_ptr, object, atom.atom, value, DEFINE_PROP_FLAGS)
    };
    if result < 0 {
        return Err(BridgeError::take_exception(ctx));
    }
    Ok(())
}

fn define_own_prop(
    ctx: &Ctx<'_>,
    object: qjs::JSValue,
    key: &str,
    value: qjs::JSValue,
) -> BridgeResult<()> {
    let atom = match atom_from_str(ctx, key) {
        Ok(atom) => atom,
        Err(error) => {
            // SAFETY: `value` is owned by this function and has not been consumed.
            unsafe { qjs::JS_FreeValue(ctx.as_raw().as_ptr(), value) };
            return Err(error);
        }
    };
    define_own_prop_atom(ctx, object, &atom, value)
}

fn tagged(ctx: &Ctx<'_>, variant: &str, payload: qjs::JSValue) -> BridgeResult<qjs::JSValue> {
    let object = match new_object_raw(ctx) {
        Ok(object) => object,
        Err(error) => {
            // SAFETY: `payload` is owned by this function and was not consumed.
            unsafe { qjs::JS_FreeValue(ctx.as_raw().as_ptr(), payload) };
            return Err(error);
        }
    };
    define_own_prop(ctx, object.raw, variant, payload)?;
    Ok(object.into_raw())
}

fn number_from_i64(ctx: &Ctx<'_>, value: i64) -> BridgeResult<qjs::JSValue> {
    if let Ok(int) = i32::try_from(value) {
        return Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, int));
    }
    if let Some(number) = safe_i64_to_f64(value) {
        return Ok(number_to_js_raw(number));
    }
    new_bigint_i64_raw(ctx, value).ok_or_else(|| BridgeError::take_exception(ctx))
}

fn number_from_u64(ctx: &Ctx<'_>, value: u64) -> BridgeResult<qjs::JSValue> {
    if let Ok(int) = i32::try_from(value) {
        return Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, int));
    }
    if let Some(number) = safe_u64_to_f64(value) {
        return Ok(number_to_js_raw(number));
    }
    new_bigint_u64_raw(ctx, value).ok_or_else(|| BridgeError::take_exception(ctx))
}

fn number_from_i128(ctx: &Ctx<'_>, value: i128) -> BridgeResult<qjs::JSValue> {
    if let Some(number) = safe_i128_to_f64(value) {
        return Ok(number_to_js_raw(number));
    }
    if let Ok(narrow) = i64::try_from(value) {
        return new_bigint_i64_raw(ctx, narrow).ok_or_else(|| BridgeError::take_exception(ctx));
    }
    big_int_from_string(ctx, &value.to_string())
        .map(|val| value_into_raw(ctx, val))
        .map_err(|error| BridgeError::from_rquickjs(ctx, &error))
}

fn number_from_u128(ctx: &Ctx<'_>, value: u128) -> BridgeResult<qjs::JSValue> {
    if let Some(number) = safe_u128_to_f64(value) {
        return Ok(number_to_js_raw(number));
    }
    if let Ok(narrow) = u64::try_from(value) {
        return new_bigint_u64_raw(ctx, narrow).ok_or_else(|| BridgeError::take_exception(ctx));
    }
    big_int_from_string(ctx, &value.to_string())
        .map(|val| value_into_raw(ctx, val))
        .map_err(|error| BridgeError::from_rquickjs(ctx, &error))
}

#[derive(Clone, Copy)]
struct JsSerializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
}

struct SequenceSerializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
    variant: Option<&'static str>,
    array: OwnedValue<'a>,
    index: usize,
}

impl<'a, 'js> SequenceSerializer<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>, variant: Option<&'static str>) -> BridgeResult<Self> {
        Ok(Self {
            ctx,
            variant,
            array: new_array_raw(ctx)?,
            index: 0,
        })
    }

    fn push<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
        let item = value.serialize(JsSerializer { ctx: self.ctx })?;
        let ctx_ptr = self.ctx.as_raw().as_ptr();
        let Ok(index) = u32::try_from(self.index) else {
            // SAFETY: `item` is owned by this function and has not been consumed.
            unsafe { qjs::JS_FreeValue(ctx_ptr, item) };
            return Err(BridgeError::generic("array length exceeds u32::MAX"));
        };
        // SAFETY: `ctx_ptr` is live, `self.array.raw` is a live array in `ctx`, and
        // `JS_SetPropertyUint32` unconditionally consumes `item` even on failure.
        if unsafe { qjs::JS_SetPropertyUint32(ctx_ptr, self.array.raw, index, item) } < 0 {
            return Err(BridgeError::take_exception(self.ctx));
        }
        self.index += 1;
        Ok(())
    }

    fn finish(self) -> BridgeResult<qjs::JSValue> {
        let array = self.array.into_raw();
        match self.variant {
            Some(variant) => tagged(self.ctx, variant, array),
            None => Ok(array),
        }
    }
}

macro_rules! impl_sequence_serializer {
    ($( $trait:ident, $method:ident; )*) => {$(
        impl $trait for SequenceSerializer<'_, '_> {
            type Ok = qjs::JSValue;
            type Error = BridgeError;

            fn $method<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
                self.push(value)
            }

            fn end(self) -> BridgeResult<qjs::JSValue> {
                self.finish()
            }
        }
    )*};
}

impl_sequence_serializer! {
    SerializeSeq, serialize_element;
    SerializeTuple, serialize_element;
    SerializeTupleStruct, serialize_field;
    SerializeTupleVariant, serialize_field;
}

struct StructSerializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
    object: OwnedValue<'a>,
    variant: Option<&'static str>,
}

impl<'a, 'js> StructSerializer<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>, variant: Option<&'static str>) -> BridgeResult<Self> {
        Ok(Self {
            ctx,
            object: new_object_raw(ctx)?,
            variant,
        })
    }

    fn push<T: ?Sized + Serialize>(&self, key: &'static str, value: &T) -> BridgeResult<()> {
        let item = value.serialize(JsSerializer { ctx: self.ctx })?;
        define_own_prop(self.ctx, self.object.raw, key, item)
    }

    fn finish(self) -> BridgeResult<qjs::JSValue> {
        let object = self.object.into_raw();
        match self.variant {
            Some(variant) => tagged(self.ctx, variant, object),
            None => Ok(object),
        }
    }
}

macro_rules! impl_struct_serializer {
    ($( $trait:ident; )*) => {$(
        impl $trait for StructSerializer<'_, '_> {
            type Ok = qjs::JSValue;
            type Error = BridgeError;

            fn serialize_field<T: ?Sized + Serialize>(
                &mut self,
                key: &'static str,
                value: &T,
            ) -> BridgeResult<()> {
                self.push(key, value)
            }

            fn end(self) -> BridgeResult<qjs::JSValue> {
                self.finish()
            }
        }
    )*};
}

impl_struct_serializer! {
    SerializeStruct;
    SerializeStructVariant;
}

struct MapSerializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
    object: OwnedValue<'a>,
    pending_key: Option<OwnedAtom<'a>>,
}

impl<'a, 'js> MapSerializer<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>) -> BridgeResult<Self> {
        Ok(Self {
            ctx,
            object: new_object_raw(ctx)?,
            pending_key: None,
        })
    }
}

impl SerializeMap for MapSerializer<'_, '_> {
    type Ok = qjs::JSValue;
    type Error = BridgeError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> BridgeResult<()> {
        self.pending_key = Some(key.serialize(MapKeySerializer { ctx: self.ctx })?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| BridgeError::generic("map value serialized before key"))?;
        let item = value.serialize(JsSerializer { ctx: self.ctx })?;
        define_own_prop_atom(self.ctx, self.object.raw, &key, item)
    }

    fn serialize_entry<K: ?Sized + Serialize, V: ?Sized + Serialize>(
        &mut self,
        key: &K,
        value: &V,
    ) -> BridgeResult<()> {
        if self.pending_key.is_some() {
            return Err(BridgeError::generic("map key serialized without a value"));
        }
        let key = key.serialize(MapKeySerializer { ctx: self.ctx })?;
        let item = value.serialize(JsSerializer { ctx: self.ctx })?;
        define_own_prop_atom(self.ctx, self.object.raw, &key, item)
    }

    fn end(self) -> BridgeResult<qjs::JSValue> {
        if self.pending_key.is_some() {
            return Err(BridgeError::generic("map key serialized without a value"));
        }
        Ok(self.object.into_raw())
    }
}

fn non_string_key(got: &str) -> BridgeError {
    BridgeError::type_error(format!("map keys must be strings, got {got}"))
}

#[derive(Clone, Copy)]
struct MapKeySerializer<'ctx, 'js> {
    ctx: &'ctx Ctx<'js>,
}

impl<'ctx> Serializer for MapKeySerializer<'ctx, '_> {
    type Ok = OwnedAtom<'ctx>;
    type Error = BridgeError;
    type SerializeSeq = ser::Impossible<OwnedAtom<'ctx>, BridgeError>;
    type SerializeTuple = ser::Impossible<OwnedAtom<'ctx>, BridgeError>;
    type SerializeTupleStruct = ser::Impossible<OwnedAtom<'ctx>, BridgeError>;
    type SerializeTupleVariant = ser::Impossible<OwnedAtom<'ctx>, BridgeError>;
    type SerializeMap = ser::Impossible<OwnedAtom<'ctx>, BridgeError>;
    type SerializeStruct = ser::Impossible<OwnedAtom<'ctx>, BridgeError>;
    type SerializeStructVariant = ser::Impossible<OwnedAtom<'ctx>, BridgeError>;

    fn serialize_bool(self, value: bool) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_str(self.ctx, if value { "true" } else { "false" })
    }

    fn serialize_i8(self, value: i8) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_i64(self.ctx, i64::from(value))
    }

    fn serialize_i16(self, value: i16) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_i64(self.ctx, i64::from(value))
    }

    fn serialize_i32(self, value: i32) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_i64(self.ctx, i64::from(value))
    }

    fn serialize_i64(self, value: i64) -> BridgeResult<OwnedAtom<'ctx>> {
        if (MIN_SAFE_I64..=MAX_SAFE_I64).contains(&value) {
            atom_from_i64(self.ctx, value)
        } else {
            Err(non_string_key("bigint"))
        }
    }

    fn serialize_i128(self, value: i128) -> BridgeResult<OwnedAtom<'ctx>> {
        let Ok(narrow) = i64::try_from(value) else {
            return Err(non_string_key("bigint"));
        };
        self.serialize_i64(narrow)
    }

    fn serialize_u8(self, value: u8) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_u32(self.ctx, u32::from(value))
    }

    fn serialize_u16(self, value: u16) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_u32(self.ctx, u32::from(value))
    }

    fn serialize_u32(self, value: u32) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_u32(self.ctx, value)
    }

    fn serialize_u64(self, value: u64) -> BridgeResult<OwnedAtom<'ctx>> {
        if value <= MAX_SAFE_U64 {
            atom_from_u64(self.ctx, value)
        } else {
            Err(non_string_key("bigint"))
        }
    }

    fn serialize_u128(self, value: u128) -> BridgeResult<OwnedAtom<'ctx>> {
        let Ok(narrow) = u64::try_from(value) else {
            return Err(non_string_key("bigint"));
        };
        self.serialize_u64(narrow)
    }

    fn serialize_f32(self, value: f32) -> BridgeResult<OwnedAtom<'ctx>> {
        self.serialize_f64(f64::from(value))
    }

    fn serialize_f64(self, value: f64) -> BridgeResult<OwnedAtom<'ctx>> {
        if let Some(integer) = parse_safe_integer(value) {
            return atom_from_i64(self.ctx, integer);
        }
        // Use QuickJS for NaN/Infinity/scientific notation so map keys match JS `String(n)`.
        let ctx_ptr = self.ctx.as_raw().as_ptr();
        let raw = number_to_js_raw(value);
        // SAFETY: `ctx_ptr` is live and `raw` is an unboxed primitive float/int JSValue.
        let atom = unsafe { qjs::JS_ValueToAtom(ctx_ptr, raw) };
        if atom == qjs::JS_ATOM_NULL {
            return Err(BridgeError::take_exception(self.ctx));
        }
        Ok(OwnedAtom {
            ctx: ctx_ptr,
            atom,
            _ctx: PhantomData,
        })
    }

    fn serialize_char(self, value: char) -> BridgeResult<OwnedAtom<'ctx>> {
        let mut buf = [0_u8; 4];
        atom_from_str(self.ctx, value.encode_utf8(&mut buf))
    }

    fn serialize_str(self, value: &str) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_str(self.ctx, value)
    }

    fn serialize_bytes(self, _value: &[u8]) -> BridgeResult<OwnedAtom<'ctx>> {
        Err(non_string_key("Uint8Array"))
    }

    fn serialize_none(self) -> BridgeResult<OwnedAtom<'ctx>> {
        Err(non_string_key("null"))
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> BridgeResult<OwnedAtom<'ctx>> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> BridgeResult<OwnedAtom<'ctx>> {
        Err(non_string_key("null"))
    }

    fn serialize_unit_struct(self, _name: &'static str) -> BridgeResult<OwnedAtom<'ctx>> {
        Err(non_string_key("null"))
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> BridgeResult<OwnedAtom<'ctx>> {
        atom_from_str(self.ctx, variant)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> BridgeResult<OwnedAtom<'ctx>> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _value: &T,
    ) -> BridgeResult<OwnedAtom<'ctx>> {
        Err(non_string_key("object"))
    }

    fn serialize_seq(self, _len: Option<usize>) -> BridgeResult<Self::SerializeSeq> {
        Err(non_string_key("array"))
    }

    fn serialize_tuple(self, _len: usize) -> BridgeResult<Self::SerializeTuple> {
        Err(non_string_key("array"))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> BridgeResult<Self::SerializeTupleStruct> {
        Err(non_string_key("array"))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> BridgeResult<Self::SerializeTupleVariant> {
        Err(non_string_key("object"))
    }

    fn serialize_map(self, _len: Option<usize>) -> BridgeResult<Self::SerializeMap> {
        Err(non_string_key("object"))
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> BridgeResult<Self::SerializeStruct> {
        Err(non_string_key("object"))
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> BridgeResult<Self::SerializeStructVariant> {
        Err(non_string_key("object"))
    }
}

impl<'a, 'js> Serializer for JsSerializer<'a, 'js> {
    type Ok = qjs::JSValue;
    type Error = BridgeError;
    type SerializeSeq = SequenceSerializer<'a, 'js>;
    type SerializeTuple = SequenceSerializer<'a, 'js>;
    type SerializeTupleStruct = SequenceSerializer<'a, 'js>;
    type SerializeTupleVariant = SequenceSerializer<'a, 'js>;
    type SerializeMap = MapSerializer<'a, 'js>;
    type SerializeStruct = StructSerializer<'a, 'js>;
    type SerializeStructVariant = StructSerializer<'a, 'js>;

    fn serialize_bool(self, value: bool) -> BridgeResult<qjs::JSValue> {
        Ok(if value { qjs::JS_TRUE } else { qjs::JS_FALSE })
    }

    fn serialize_i8(self, value: i8) -> BridgeResult<qjs::JSValue> {
        Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(value)))
    }

    fn serialize_i16(self, value: i16) -> BridgeResult<qjs::JSValue> {
        Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(value)))
    }

    fn serialize_i32(self, value: i32) -> BridgeResult<qjs::JSValue> {
        Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, value))
    }

    fn serialize_i64(self, value: i64) -> BridgeResult<qjs::JSValue> {
        number_from_i64(self.ctx, value)
    }

    fn serialize_i128(self, value: i128) -> BridgeResult<qjs::JSValue> {
        number_from_i128(self.ctx, value)
    }

    fn serialize_u8(self, value: u8) -> BridgeResult<qjs::JSValue> {
        Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(value)))
    }

    fn serialize_u16(self, value: u16) -> BridgeResult<qjs::JSValue> {
        Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, i32::from(value)))
    }

    fn serialize_u32(self, value: u32) -> BridgeResult<qjs::JSValue> {
        Ok(i32::try_from(value).map_or_else(
            |_| number_to_js_raw(f64::from(value)),
            |int| qjs::JS_MKVAL(qjs::JS_TAG_INT, int),
        ))
    }

    fn serialize_u64(self, value: u64) -> BridgeResult<qjs::JSValue> {
        number_from_u64(self.ctx, value)
    }

    fn serialize_u128(self, value: u128) -> BridgeResult<qjs::JSValue> {
        number_from_u128(self.ctx, value)
    }

    fn serialize_f32(self, value: f32) -> BridgeResult<qjs::JSValue> {
        Ok(number_to_js_raw(f64::from(value)))
    }

    fn serialize_f64(self, value: f64) -> BridgeResult<qjs::JSValue> {
        Ok(number_to_js_raw(value))
    }

    fn serialize_char(self, value: char) -> BridgeResult<qjs::JSValue> {
        let mut buf = [0_u8; 4];
        new_string_raw(self.ctx, value.encode_utf8(&mut buf))
    }

    fn serialize_str(self, value: &str) -> BridgeResult<qjs::JSValue> {
        new_string_raw(self.ctx, value)
    }

    fn serialize_bytes(self, value: &[u8]) -> BridgeResult<qjs::JSValue> {
        new_uint8_array_copy_raw(self.ctx, value)
    }

    fn serialize_none(self) -> BridgeResult<qjs::JSValue> {
        Ok(qjs::JS_NULL)
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> BridgeResult<qjs::JSValue> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> BridgeResult<qjs::JSValue> {
        Ok(qjs::JS_NULL)
    }

    fn serialize_unit_struct(self, _name: &'static str) -> BridgeResult<qjs::JSValue> {
        Ok(qjs::JS_NULL)
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> BridgeResult<qjs::JSValue> {
        new_string_raw(self.ctx, variant)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> BridgeResult<qjs::JSValue> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> BridgeResult<qjs::JSValue> {
        tagged(self.ctx, variant, value.serialize(self)?)
    }

    fn serialize_seq(self, _len: Option<usize>) -> BridgeResult<Self::SerializeSeq> {
        SequenceSerializer::new(self.ctx, None)
    }

    fn serialize_tuple(self, _len: usize) -> BridgeResult<Self::SerializeTuple> {
        SequenceSerializer::new(self.ctx, None)
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> BridgeResult<Self::SerializeTupleStruct> {
        SequenceSerializer::new(self.ctx, None)
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> BridgeResult<Self::SerializeTupleVariant> {
        SequenceSerializer::new(self.ctx, Some(variant))
    }

    fn serialize_map(self, _len: Option<usize>) -> BridgeResult<Self::SerializeMap> {
        MapSerializer::new(self.ctx)
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> BridgeResult<Self::SerializeStruct> {
        StructSerializer::new(self.ctx, None)
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> BridgeResult<Self::SerializeStructVariant> {
        StructSerializer::new(self.ctx, Some(variant))
    }
}

fn integer_as_i64(ctx: &Ctx<'_>, raw: qjs::JSValue) -> BridgeResult<i64> {
    match value_tag(raw) {
        // SAFETY: tag verified as `JS_TAG_INT`.
        qjs::JS_TAG_INT => Ok(i64::from(unsafe { qjs::JS_VALUE_GET_INT(raw) })),
        qjs::JS_TAG_FLOAT64 => {
            // SAFETY: tag verified as `JS_TAG_FLOAT64`.
            let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) };
            parse_safe_integer(number).ok_or_else(|| {
                BridgeError::type_error(format!("expected an integer number, got {number}"))
            })
        }
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => match bigint_as_any(ctx, raw)? {
            BigIntValue::I64(value) => Ok(value),
            BigIntValue::U64(value) => i64::try_from(value)
                .map_err(|_| BridgeError::type_error(format!("bigint `{value}` out of range"))),
            BigIntValue::I128(value) => Err(BridgeError::type_error(format!(
                "bigint `{value}` out of range"
            ))),
            BigIntValue::U128(value) => Err(BridgeError::type_error(format!(
                "bigint `{value}` out of range"
            ))),
        },
        _ => Err(invalid_type(raw, "integer")),
    }
}

fn unsigned_as_u64(ctx: &Ctx<'_>, raw: qjs::JSValue, ty: &str) -> BridgeResult<u64> {
    match value_tag(raw) {
        qjs::JS_TAG_INT => {
            // SAFETY: tag verified as `JS_TAG_INT`.
            let value = unsafe { qjs::JS_VALUE_GET_INT(raw) };
            u64::try_from(value).map_err(|_| {
                BridgeError::type_error(format!("integer {value} out of range for {ty}"))
            })
        }
        qjs::JS_TAG_FLOAT64 => {
            // SAFETY: tag verified as `JS_TAG_FLOAT64`.
            let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) };
            let integer = parse_safe_integer(number).ok_or_else(|| {
                BridgeError::type_error(format!("expected an integer number, got {number}"))
            })?;
            u64::try_from(integer).map_err(|_| {
                BridgeError::type_error(format!("integer {integer} out of range for {ty}"))
            })
        }
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => match bigint_as_any(ctx, raw)? {
            BigIntValue::U64(value) => Ok(value),
            BigIntValue::I64(value) => u64::try_from(value)
                .map_err(|_| BridgeError::type_error(format!("bigint `{value}` out of range"))),
            BigIntValue::I128(value) => Err(BridgeError::type_error(format!(
                "bigint `{value}` out of range"
            ))),
            BigIntValue::U128(value) => Err(BridgeError::type_error(format!(
                "bigint `{value}` out of range"
            ))),
        },
        _ => Err(invalid_type(raw, "integer")),
    }
}

fn integer_as_i128(ctx: &Ctx<'_>, raw: qjs::JSValue) -> BridgeResult<i128> {
    match value_tag(raw) {
        // SAFETY: tag verified as `JS_TAG_INT`.
        qjs::JS_TAG_INT => Ok(i128::from(unsafe { qjs::JS_VALUE_GET_INT(raw) })),
        qjs::JS_TAG_FLOAT64 => {
            // SAFETY: tag verified as `JS_TAG_FLOAT64`.
            let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) };
            parse_safe_integer(number).map(i128::from).ok_or_else(|| {
                BridgeError::type_error(format!("expected an integer number, got {number}"))
            })
        }
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => match bigint_as_any(ctx, raw)? {
            BigIntValue::I64(value) => Ok(i128::from(value)),
            BigIntValue::U64(value) => Ok(i128::from(value)),
            BigIntValue::I128(value) => Ok(value),
            BigIntValue::U128(value) => i128::try_from(value)
                .map_err(|_| BridgeError::type_error(format!("bigint `{value}` out of range"))),
        },
        _ => Err(invalid_type(raw, "integer")),
    }
}

fn unsigned_as_u128(ctx: &Ctx<'_>, raw: qjs::JSValue) -> BridgeResult<u128> {
    if matches!(
        value_tag(raw),
        qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT
    ) {
        return match bigint_as_any(ctx, raw)? {
            BigIntValue::I64(value) => u128::try_from(value)
                .map_err(|_| BridgeError::type_error(format!("bigint `{value}` out of range"))),
            BigIntValue::U64(value) => Ok(u128::from(value)),
            BigIntValue::I128(value) => u128::try_from(value)
                .map_err(|_| BridgeError::type_error(format!("bigint `{value}` out of range"))),
            BigIntValue::U128(value) => Ok(value),
        };
    }
    let integer = integer_as_i128(ctx, raw)?;
    u128::try_from(integer)
        .map_err(|_| BridgeError::type_error(format!("integer {integer} out of range for u128")))
}

fn bytes_from_array(ctx: &Ctx<'_>, array: qjs::JSValue) -> BridgeResult<Vec<u8>> {
    let len = array_len(ctx, array)?;
    let mut bytes = Vec::with_capacity(len);
    for index in 0..len {
        let idx = u32::try_from(index)
            .map_err(|_| BridgeError::generic("array index exceeds u32::MAX"))?;
        let item = get_property_uint32_raw(ctx, array, idx)?;
        let integer = integer_as_i64(ctx, item.raw)?;
        let byte = u8::try_from(integer).map_err(|_| {
            BridgeError::type_error(format!("byte integer {integer} out of range for u8"))
        })?;
        bytes.push(byte);
    }
    Ok(bytes)
}

const fn narrow_f32(number: f64) -> f32 {
    #[expect(clippy::cast_possible_truncation, reason = "JS numbers narrow to f32")]
    let value = number as f32;
    value
}

fn single_char(text: &str) -> BridgeResult<char> {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) => Ok(ch),
        _ => Err(BridgeError::type_error(format!(
            "expected a single character, got string `{text}`"
        ))),
    }
}

fn is_array(raw: qjs::JSValue) -> bool {
    // SAFETY: `JS_IsArray` only inspects the value tag and class.
    value_tag(raw) == qjs::JS_TAG_OBJECT && unsafe { qjs::JS_IsArray(raw) }
}

struct JsSeqAccess<'a, 'js> {
    ctx: &'a Ctx<'js>,
    array: qjs::JSValue,
    index: usize,
    len: usize,
}

impl<'a, 'js> JsSeqAccess<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>, array: qjs::JSValue) -> BridgeResult<Self> {
        let len = array_len(ctx, array)?;
        Ok(Self {
            ctx,
            array,
            index: 0,
            len,
        })
    }
}

impl<'de> SeqAccess<'de> for JsSeqAccess<'_, '_> {
    type Error = BridgeError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> BridgeResult<Option<T::Value>> {
        if self.index >= self.len {
            return Ok(None);
        }
        let idx = u32::try_from(self.index)
            .map_err(|_| BridgeError::generic("array index exceeds u32::MAX"))?;
        let item = get_property_uint32_raw(self.ctx, self.array, idx)?;
        self.index += 1;
        seed.deserialize(JsDeserializer {
            ctx: self.ctx,
            raw: item.raw,
        })
        .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.len.saturating_sub(self.index))
    }
}

struct JsMapAccess<'a, 'js> {
    ctx: &'a Ctx<'js>,
    object: qjs::JSValue,
    props: OwnProps<'a>,
    pending_atom: Option<qjs::JSAtom>,
}

impl<'a, 'js> JsMapAccess<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>, object: qjs::JSValue) -> BridgeResult<Self> {
        Ok(Self {
            ctx,
            object,
            props: OwnProps::new(ctx, object)?,
            pending_atom: None,
        })
    }
}

impl<'de> MapAccess<'de> for JsMapAccess<'_, '_> {
    type Error = BridgeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> BridgeResult<Option<K::Value>> {
        let Some(atom) = self.props.next_atom() else {
            return Ok(None);
        };
        let key = JsStrGuard::from_cstr(atom_to_cstr(self.ctx, atom)?);
        self.pending_atom = Some(atom);
        seed.deserialize(StrDeserializer::<BridgeError>::new(key.as_str()))
            .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> BridgeResult<V::Value> {
        let atom = self
            .pending_atom
            .take()
            .ok_or_else(|| BridgeError::generic("map value requested before key"))?;
        let value = get_property_raw(self.ctx, self.object, atom)?;
        seed.deserialize(JsDeserializer {
            ctx: self.ctx,
            raw: value.raw,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.props.len.saturating_sub(self.props.index) as usize)
    }
}

#[derive(Clone, Copy)]
struct JsDeserializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
    raw: qjs::JSValue,
}

macro_rules! deserialize_i64_ints {
    ($( $method:ident($ty:ty) => $visit:ident; )*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
            let integer = integer_as_i64(self.ctx, self.raw)?;
            let value = <$ty>::try_from(integer).map_err(|_| {
                BridgeError::type_error(format!(
                    "integer {integer} out of range for {}",
                    stringify!($ty)
                ))
            })?;
            visitor.$visit(value)
        }
    )*};
}

macro_rules! deserialize_u64_ints {
    ($( $method:ident($ty:ty) => $visit:ident; )*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
            let integer = unsigned_as_u64(self.ctx, self.raw, stringify!($ty))?;
            let value = <$ty>::try_from(integer).map_err(|_| {
                BridgeError::type_error(format!(
                    "integer {integer} out of range for {}",
                    stringify!($ty)
                ))
            })?;
            visitor.$visit(value)
        }
    )*};
}

impl<'de> de::Deserializer<'de> for JsDeserializer<'_, '_> {
    type Error = BridgeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        match value_tag(self.raw) {
            qjs::JS_TAG_UNDEFINED | qjs::JS_TAG_NULL | qjs::JS_TAG_UNINITIALIZED => {
                visitor.visit_unit()
            }
            // SAFETY: tag verified as `JS_TAG_BOOL`.
            qjs::JS_TAG_BOOL => visitor.visit_bool(unsafe { qjs::JS_VALUE_GET_BOOL(self.raw) }),
            // SAFETY: tag verified as `JS_TAG_INT`.
            qjs::JS_TAG_INT => match unsafe { qjs::JS_VALUE_GET_INT(self.raw) } {
                value if value >= 0 => visitor.visit_u64(u64::from(value.cast_unsigned())),
                value => visitor.visit_i64(i64::from(value)),
            },
            qjs::JS_TAG_FLOAT64 => {
                // SAFETY: tag verified as `JS_TAG_FLOAT64`.
                let number = unsafe { qjs::JS_VALUE_GET_FLOAT64(self.raw) };
                match parse_safe_integer(number) {
                    Some(value) if value >= 0 => visitor.visit_u64(value.cast_unsigned()),
                    Some(value) => visitor.visit_i64(value),
                    None => visitor.visit_f64(number),
                }
            }
            qjs::JS_TAG_BIG_INT | qjs::JS_TAG_SHORT_BIG_INT => {
                match bigint_as_any(self.ctx, self.raw)? {
                    BigIntValue::I64(value) => visitor.visit_i64(value),
                    BigIntValue::U64(value) => visitor.visit_u64(value),
                    BigIntValue::I128(value) => visitor.visit_i128(value),
                    BigIntValue::U128(value) => visitor.visit_u128(value),
                }
            }
            qjs::JS_TAG_STRING | qjs::JS_TAG_STRING_ROPE => {
                let guard = JsStrGuard::from_qjs(self.ctx, self.raw)?;
                visitor.visit_str(guard.as_str())
            }
            qjs::JS_TAG_OBJECT => {
                if is_array(self.raw) {
                    return visitor.visit_seq(JsSeqAccess::new(self.ctx, self.raw)?);
                }
                if let Some(buffer) = any_buffer_raw(self.ctx, self.raw) {
                    let raw = buffer?;
                    // SAFETY: `raw` points to a live buffer/view while `self.raw` is rooted.
                    return visitor.visit_bytes(unsafe { raw.as_ref() });
                }
                if is_plain_object(self.ctx, self.raw)? {
                    return visitor.visit_map(JsMapAccess::new(self.ctx, self.raw)?);
                }
                Err(invalid_type(self.raw, "supported value"))
            }
            _ => Err(invalid_type(self.raw, "supported value")),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if value_tag(self.raw) != qjs::JS_TAG_BOOL {
            return Err(invalid_type(self.raw, "boolean"));
        }
        // SAFETY: tag verified as `JS_TAG_BOOL`.
        visitor.visit_bool(unsafe { qjs::JS_VALUE_GET_BOOL(self.raw) })
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        let number = read_number(self.raw, "f32").map_err(|_| invalid_type(self.raw, "f32"))?;
        visitor.visit_f32(narrow_f32(number))
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        let number = read_number(self.raw, "f64").map_err(|_| invalid_type(self.raw, "f64"))?;
        visitor.visit_f64(number)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        let guard =
            JsStrGuard::from_qjs(self.ctx, self.raw).map_err(|_| invalid_type(self.raw, "char"))?;
        visitor.visit_char(single_char(guard.as_str())?)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        let guard = JsStrGuard::from_qjs(self.ctx, self.raw)
            .map_err(|_| invalid_type(self.raw, "string"))?;
        visitor.visit_str(guard.as_str())
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        let text =
            qjs_to_string(self.ctx, self.raw).map_err(|_| invalid_type(self.raw, "string"))?;
        visitor.visit_string(text)
    }

    deserialize_i64_ints! {
        deserialize_i8(i8) => visit_i8;
        deserialize_i16(i16) => visit_i16;
        deserialize_i32(i32) => visit_i32;
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        visitor.visit_i64(integer_as_i64(self.ctx, self.raw)?)
    }

    fn deserialize_i128<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        visitor.visit_i128(integer_as_i128(self.ctx, self.raw)?)
    }

    deserialize_u64_ints! {
        deserialize_u8(u8) => visit_u8;
        deserialize_u16(u16) => visit_u16;
        deserialize_u32(u32) => visit_u32;
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        visitor.visit_u64(unsigned_as_u64(self.ctx, self.raw, "u64")?)
    }

    fn deserialize_u128<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        visitor.visit_u128(unsigned_as_u128(self.ctx, self.raw)?)
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if let Some(buffer) = any_buffer_raw(self.ctx, self.raw) {
            let raw = buffer?;
            // SAFETY: `raw` points to a live buffer/view while `self.raw` is rooted.
            return visitor.visit_bytes(unsafe { raw.as_ref() });
        }
        if is_array(self.raw) {
            return visitor.visit_byte_buf(bytes_from_array(self.ctx, self.raw)?);
        }
        Err(invalid_type(self.raw, "bytes"))
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if let Some(buffer) = any_buffer_raw(self.ctx, self.raw) {
            let raw = buffer?;
            // SAFETY: `raw` is copied into an owned Vec immediately.
            return visitor.visit_byte_buf(unsafe { raw.as_ref() }.to_vec());
        }
        if is_array(self.raw) {
            return visitor.visit_byte_buf(bytes_from_array(self.ctx, self.raw)?);
        }
        Err(invalid_type(self.raw, "bytes"))
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if is_nullish(self.raw) {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if is_nullish(self.raw) {
            visitor.visit_unit()
        } else {
            Err(invalid_type(self.raw, "unit"))
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> BridgeResult<V::Value> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> BridgeResult<V::Value> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if is_array(self.raw) {
            return visitor.visit_seq(JsSeqAccess::new(self.ctx, self.raw)?);
        }
        if let Some(buffer) = any_buffer_raw(self.ctx, self.raw) {
            let raw = buffer?;
            // SAFETY: bytes are passed to `SeqDeserializer` without invoking JS.
            return visitor.visit_seq(SeqDeserializer::<_, BridgeError>::new(
                unsafe { raw.as_ref() }.iter().copied(),
            ));
        }
        Err(invalid_type(self.raw, "sequence"))
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _len: usize, visitor: V) -> BridgeResult<V::Value> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> BridgeResult<V::Value> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if value_tag(self.raw) != qjs::JS_TAG_OBJECT {
            return Err(invalid_type(self.raw, "map"));
        }
        visitor.visit_map(JsMapAccess::new(self.ctx, self.raw)?)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> BridgeResult<V::Value> {
        if value_tag(self.raw) != qjs::JS_TAG_OBJECT {
            return Err(BridgeError::type_error(format!(
                "invalid type: {}, expected struct {name}",
                describe_raw(self.raw)
            )));
        }
        visitor.visit_map(JsMapAccess::new(self.ctx, self.raw)?)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> BridgeResult<V::Value> {
        if matches!(
            value_tag(self.raw),
            qjs::JS_TAG_STRING | qjs::JS_TAG_STRING_ROPE
        ) {
            let guard = JsStrGuard::from_qjs(self.ctx, self.raw)?;
            return visitor.visit_enum(StrDeserializer::<BridgeError>::new(guard.as_str()));
        }
        if value_tag(self.raw) == qjs::JS_TAG_OBJECT {
            let props = OwnProps::new(self.ctx, self.raw)?;
            if props.len() == 1 {
                return visitor.visit_enum(MapAccessDeserializer::new(JsMapAccess {
                    ctx: self.ctx,
                    object: self.raw,
                    props,
                    pending_atom: None,
                }));
            }
        }
        Err(BridgeError::type_error(format!(
            "invalid type: {}, expected enum",
            describe_raw(self.raw)
        )))
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        visitor.visit_unit()
    }
}

#[cfg(test)]
mod tests {
    use ::serde::Deserialize;
    use ::serde::ser::{Serialize, SerializeMap, Serializer};
    use thinpack_engine::rquickjs::{Context, Object, Runtime};

    use crate::{from_serde_js, to_serde_js};

    #[test]
    fn map_serializer_keeps_order_and_overwrites_keys() {
        struct LargeMap;

        impl Serialize for LargeMap {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let mut map = serializer.serialize_map(Some(24))?;
                for index in 0_u32..24 {
                    map.serialize_entry(&format!("k{index}"), &index)?;
                }
                map.serialize_entry("k0", &100_u32)?;
                map.serialize_entry("k20", &200_u32)?;
                map.end()
            }
        }

        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let value = to_serde_js(&ctx, &LargeMap).expect("large map");
            let object = Object::from_value(value).expect("object");
            let keys: Vec<String> = object
                .keys::<String>()
                .collect::<Result<_, _>>()
                .expect("keys");
            assert_eq!(keys.len(), 24);
            assert_eq!(keys[0], "k0");
            assert_eq!(keys[15], "k15");
            assert_eq!(keys[16], "k16");
            assert_eq!(keys[20], "k20");
            assert_eq!(object.get::<_, u32>("k0").expect("k0"), 100);
            assert_eq!(object.get::<_, u32>("k15").expect("k15"), 15);
            assert_eq!(object.get::<_, u32>("k16").expect("k16"), 16);
            assert_eq!(object.get::<_, u32>("k20").expect("k20"), 200);
        });
    }

    #[test]
    fn deserialize_ignored_any_skips_unknown_fields_and_bytes_seq() {
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(crate = "::serde")]
        struct Partial {
            keep: u32,
        }

        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let input = ctx
                .eval::<thinpack_engine::rquickjs::Value<'_>, _>("({ keep: 7, ignored: ['skip'] })")
                .expect("input");
            assert_eq!(
                from_serde_js::<Partial>(&ctx, &input).expect("partial"),
                Partial { keep: 7 }
            );

            let view = ctx
                .eval::<thinpack_engine::rquickjs::Value<'_>, _>("new Uint8Array([10, 20, 30])")
                .expect("view");
            assert_eq!(
                from_serde_js::<Vec<u8>>(&ctx, &view).expect("byte seq"),
                vec![10, 20, 30]
            );
        });
    }
}
