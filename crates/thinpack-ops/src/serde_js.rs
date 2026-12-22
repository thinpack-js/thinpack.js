//! Direct serde conversion over `rquickjs::Value` without an intermediate [`OpValue`] DOM.

use std::fmt;

use ::serde::de::value::{MapAccessDeserializer, SeqDeserializer, StrDeserializer};
use ::serde::de::{self, DeserializeOwned, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use ::serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant, Serializer,
};
use thinpack_engine::rquickjs::object::{Filter, ObjectIter, Property};
use thinpack_engine::rquickjs::{Array, Ctx, Object, String as JsString, TypedArray, Value, qjs};
use thinpack_engine::{
    JsError, big_int_from_string, exception_details, is_plain_object, value_into_raw,
};

use crate::convert::{parse_safe_integer, safe_i128_to_f64, safe_u128_to_f64};
use crate::qjs_convert::{
    BigIntValue, JsStrGuard, any_buffer_raw, bigint_as_any, is_nullish, number_to_js_raw,
    qjs_to_string, read_number, value_tag,
};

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
    value
        .serialize(JsSerializer { ctx })
        .map_err(BridgeError::into_op_error)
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
    to_serde_js(ctx, value).map(|value| value_into_raw(ctx, value))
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

    fn from_rquickjs(ctx: &Ctx<'_>, error: &thinpack_engine::rquickjs::Error) -> Self {
        if matches!(error, thinpack_engine::rquickjs::Error::Exception) {
            return Self(exception_details(&ctx.catch()));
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

fn raw_to_value<'js>(ctx: &Ctx<'js>, raw: qjs::JSValue) -> Value<'js> {
    // SAFETY: `JS_DupValue` transfers one owned reference to `Value::from_raw`.
    unsafe { Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx.as_raw().as_ptr(), raw)) }
}

fn define_own_prop<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    key: &str,
    value: Value<'js>,
) -> BridgeResult<()> {
    object
        .prop(
            key,
            Property::from(value).writable().enumerable().configurable(),
        )
        .map_err(|error| BridgeError::from_rquickjs(ctx, &error))?;
    Ok(())
}

fn tagged<'js>(ctx: &Ctx<'js>, variant: &str, payload: Value<'js>) -> BridgeResult<Value<'js>> {
    let object =
        Object::new(ctx.clone()).map_err(|error| BridgeError::from_rquickjs(ctx, &error))?;
    define_own_prop(ctx, &object, variant, payload)?;
    Ok(object.into_value())
}

fn new_bigint_i64<'js>(ctx: &Ctx<'js>, value: i64) -> BridgeResult<Value<'js>> {
    // SAFETY: `ctx` is live and `JS_NewBigInt64` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewBigInt64(ctx.as_raw().as_ptr(), value) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(BridgeError::from_rquickjs(
            ctx,
            &thinpack_engine::rquickjs::Error::Exception,
        ));
    }
    // SAFETY: `raw` is an owned non-exception JSValue created in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}

fn new_bigint_u64<'js>(ctx: &Ctx<'js>, value: u64) -> BridgeResult<Value<'js>> {
    // SAFETY: `ctx` is live and `JS_NewBigUint64` returns an owned JSValue or exception.
    let raw = unsafe { qjs::JS_NewBigUint64(ctx.as_raw().as_ptr(), value) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(BridgeError::from_rquickjs(
            ctx,
            &thinpack_engine::rquickjs::Error::Exception,
        ));
    }
    // SAFETY: `raw` is an owned non-exception JSValue created in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), raw) })
}

fn js_number<'js>(ctx: &Ctx<'js>, value: f64) -> Value<'js> {
    // SAFETY: `JS_NewFloat64` produces an inline int or float64 value with no refcount.
    unsafe { Value::from_raw(ctx.clone(), number_to_js_raw(value)) }
}

fn number_from_i128<'js>(ctx: &Ctx<'js>, value: i128) -> BridgeResult<Value<'js>> {
    if let Some(number) = safe_i128_to_f64(value) {
        return Ok(js_number(ctx, number));
    }
    if let Ok(narrow) = i64::try_from(value) {
        return new_bigint_i64(ctx, narrow);
    }
    big_int_from_string(ctx, &value.to_string())
        .map_err(|error| BridgeError::from_rquickjs(ctx, &error))
}

fn number_from_u128<'js>(ctx: &Ctx<'js>, value: u128) -> BridgeResult<Value<'js>> {
    if let Some(number) = safe_u128_to_f64(value) {
        return Ok(js_number(ctx, number));
    }
    if let Ok(narrow) = u64::try_from(value) {
        return new_bigint_u64(ctx, narrow);
    }
    big_int_from_string(ctx, &value.to_string())
        .map_err(|error| BridgeError::from_rquickjs(ctx, &error))
}

#[derive(Clone, Copy)]
struct JsSerializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
}

struct SequenceSerializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
    variant: Option<&'static str>,
    array: Array<'js>,
    index: usize,
}

impl<'a, 'js> SequenceSerializer<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>, variant: Option<&'static str>) -> BridgeResult<Self> {
        Ok(Self {
            ctx,
            variant,
            array: Array::new(ctx.clone())
                .map_err(|error| BridgeError::from_rquickjs(ctx, &error))?,
            index: 0,
        })
    }

    fn push<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
        let item = value.serialize(JsSerializer { ctx: self.ctx })?;
        self.array
            .set(self.index, item)
            .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))?;
        self.index += 1;
        Ok(())
    }

    fn finish(self) -> BridgeResult<Value<'js>> {
        let array = self.array.into_value();
        match self.variant {
            Some(variant) => tagged(self.ctx, variant, array),
            None => Ok(array),
        }
    }
}

macro_rules! impl_sequence_serializer {
    ($( $trait:ident, $method:ident; )*) => {$(
        impl<'js> $trait for SequenceSerializer<'_, 'js> {
            type Ok = Value<'js>;
            type Error = BridgeError;

            fn $method<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
                self.push(value)
            }

            fn end(self) -> BridgeResult<Value<'js>> {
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
    object: Object<'js>,
    variant: Option<&'static str>,
}

impl<'a, 'js> StructSerializer<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>, variant: Option<&'static str>) -> BridgeResult<Self> {
        Ok(Self {
            ctx,
            object: Object::new(ctx.clone())
                .map_err(|error| BridgeError::from_rquickjs(ctx, &error))?,
            variant,
        })
    }

    fn push<T: ?Sized + Serialize>(&self, key: &'static str, value: &T) -> BridgeResult<()> {
        let item = value.serialize(JsSerializer { ctx: self.ctx })?;
        define_own_prop(self.ctx, &self.object, key, item)
    }

    fn finish(self) -> BridgeResult<Value<'js>> {
        let object = self.object.into_value();
        match self.variant {
            Some(variant) => tagged(self.ctx, variant, object),
            None => Ok(object),
        }
    }
}

macro_rules! impl_struct_serializer {
    ($( $trait:ident; )*) => {$(
        impl<'js> $trait for StructSerializer<'_, 'js> {
            type Ok = Value<'js>;
            type Error = BridgeError;

            fn serialize_field<T: ?Sized + Serialize>(
                &mut self,
                key: &'static str,
                value: &T,
            ) -> BridgeResult<()> {
                self.push(key, value)
            }

            fn end(self) -> BridgeResult<Value<'js>> {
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
    object: Object<'js>,
    pending_key: Option<String>,
}

impl<'a, 'js> MapSerializer<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>) -> BridgeResult<Self> {
        Ok(Self {
            ctx,
            object: Object::new(ctx.clone())
                .map_err(|error| BridgeError::from_rquickjs(ctx, &error))?,
            pending_key: None,
        })
    }
}

impl<'js> SerializeMap for MapSerializer<'_, 'js> {
    type Ok = Value<'js>;
    type Error = BridgeError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> BridgeResult<()> {
        self.pending_key = Some(map_key_to_string(self.ctx, key)?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| BridgeError::generic("map value serialized before key"))?;
        let item = value.serialize(JsSerializer { ctx: self.ctx })?;
        define_own_prop(self.ctx, &self.object, &key, item)
    }

    fn serialize_entry<K: ?Sized + Serialize, V: ?Sized + Serialize>(
        &mut self,
        key: &K,
        value: &V,
    ) -> BridgeResult<()> {
        if self.pending_key.is_some() {
            return Err(BridgeError::generic("map key serialized without a value"));
        }
        let key = map_key_to_string(self.ctx, key)?;
        let item = value.serialize(JsSerializer { ctx: self.ctx })?;
        define_own_prop(self.ctx, &self.object, &key, item)
    }

    fn end(self) -> BridgeResult<Value<'js>> {
        if self.pending_key.is_some() {
            return Err(BridgeError::generic("map key serialized without a value"));
        }
        Ok(self.object.into_value())
    }
}

fn map_key_to_string<T: ?Sized + Serialize>(ctx: &Ctx<'_>, key: &T) -> BridgeResult<String> {
    let value = key.serialize(JsSerializer { ctx })?;
    let raw = value.as_raw();
    match value_tag(raw) {
        qjs::JS_TAG_STRING | qjs::JS_TAG_STRING_ROPE => Ok(qjs_to_string(ctx, raw)?),
        qjs::JS_TAG_INT | qjs::JS_TAG_FLOAT64 => Ok(read_number(raw, "number")?.to_string()),
        // SAFETY: tag verified as `JS_TAG_BOOL`.
        qjs::JS_TAG_BOOL => Ok(unsafe { qjs::JS_VALUE_GET_BOOL(raw) }.to_string()),
        _ => Err(BridgeError::type_error(format!(
            "map keys must be strings, got {}",
            describe_raw(raw)
        ))),
    }
}

impl<'a, 'js> Serializer for JsSerializer<'a, 'js> {
    type Ok = Value<'js>;
    type Error = BridgeError;
    type SerializeSeq = SequenceSerializer<'a, 'js>;
    type SerializeTuple = SequenceSerializer<'a, 'js>;
    type SerializeTupleStruct = SequenceSerializer<'a, 'js>;
    type SerializeTupleVariant = SequenceSerializer<'a, 'js>;
    type SerializeMap = MapSerializer<'a, 'js>;
    type SerializeStruct = StructSerializer<'a, 'js>;
    type SerializeStructVariant = StructSerializer<'a, 'js>;

    fn serialize_bool(self, value: bool) -> BridgeResult<Value<'js>> {
        Ok(Value::new_bool(self.ctx.clone(), value))
    }

    fn serialize_i8(self, value: i8) -> BridgeResult<Value<'js>> {
        Ok(Value::new_int(self.ctx.clone(), i32::from(value)))
    }

    fn serialize_i16(self, value: i16) -> BridgeResult<Value<'js>> {
        Ok(Value::new_int(self.ctx.clone(), i32::from(value)))
    }

    fn serialize_i32(self, value: i32) -> BridgeResult<Value<'js>> {
        Ok(Value::new_int(self.ctx.clone(), value))
    }

    fn serialize_i64(self, value: i64) -> BridgeResult<Value<'js>> {
        number_from_i128(self.ctx, i128::from(value))
    }

    fn serialize_i128(self, value: i128) -> BridgeResult<Value<'js>> {
        number_from_i128(self.ctx, value)
    }

    fn serialize_u8(self, value: u8) -> BridgeResult<Value<'js>> {
        Ok(Value::new_int(self.ctx.clone(), i32::from(value)))
    }

    fn serialize_u16(self, value: u16) -> BridgeResult<Value<'js>> {
        Ok(Value::new_int(self.ctx.clone(), i32::from(value)))
    }

    fn serialize_u32(self, value: u32) -> BridgeResult<Value<'js>> {
        Ok(js_number(self.ctx, f64::from(value)))
    }

    fn serialize_u64(self, value: u64) -> BridgeResult<Value<'js>> {
        number_from_u128(self.ctx, u128::from(value))
    }

    fn serialize_u128(self, value: u128) -> BridgeResult<Value<'js>> {
        number_from_u128(self.ctx, value)
    }

    fn serialize_f32(self, value: f32) -> BridgeResult<Value<'js>> {
        Ok(js_number(self.ctx, f64::from(value)))
    }

    fn serialize_f64(self, value: f64) -> BridgeResult<Value<'js>> {
        Ok(js_number(self.ctx, value))
    }

    fn serialize_char(self, value: char) -> BridgeResult<Value<'js>> {
        let mut buf = [0_u8; 4];
        let text = value.encode_utf8(&mut buf);
        JsString::from_str(self.ctx.clone(), text)
            .map(JsString::into_value)
            .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))
    }

    fn serialize_str(self, value: &str) -> BridgeResult<Value<'js>> {
        JsString::from_str(self.ctx.clone(), value)
            .map(JsString::into_value)
            .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))
    }

    fn serialize_bytes(self, value: &[u8]) -> BridgeResult<Value<'js>> {
        TypedArray::<u8>::new_copy(self.ctx.clone(), value)
            .map(TypedArray::into_value)
            .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))
    }

    fn serialize_none(self) -> BridgeResult<Value<'js>> {
        Ok(Value::new_null(self.ctx.clone()))
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> BridgeResult<Value<'js>> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> BridgeResult<Value<'js>> {
        Ok(Value::new_null(self.ctx.clone()))
    }

    fn serialize_unit_struct(self, _name: &'static str) -> BridgeResult<Value<'js>> {
        Ok(Value::new_null(self.ctx.clone()))
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> BridgeResult<Value<'js>> {
        JsString::from_str(self.ctx.clone(), variant)
            .map(JsString::into_value)
            .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> BridgeResult<Value<'js>> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> BridgeResult<Value<'js>> {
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

fn bytes_from_array(ctx: &Ctx<'_>, array: &Array<'_>) -> BridgeResult<Vec<u8>> {
    let len = array.len();
    let mut bytes = Vec::with_capacity(len);
    for index in 0..len {
        let item: Value<'_> = array
            .get(index)
            .map_err(|error| BridgeError::from_rquickjs(ctx, &error))?;
        let integer = integer_as_i128(ctx, item.as_raw())?;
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

fn as_array<'js>(ctx: &Ctx<'js>, raw: qjs::JSValue) -> Option<Array<'js>> {
    // SAFETY: `JS_IsArray` only inspects the value tag and class.
    if value_tag(raw) != qjs::JS_TAG_OBJECT || !unsafe { qjs::JS_IsArray(raw) } {
        return None;
    }
    raw_to_value(ctx, raw).into_array()
}

fn as_object<'js>(ctx: &Ctx<'js>, raw: qjs::JSValue) -> Option<Object<'js>> {
    if value_tag(raw) != qjs::JS_TAG_OBJECT {
        return None;
    }
    raw_to_value(ctx, raw).into_object()
}

struct JsSeqAccess<'a, 'js> {
    ctx: &'a Ctx<'js>,
    array: Array<'js>,
    index: usize,
    len: usize,
}

impl<'a, 'js> JsSeqAccess<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>, array: Array<'js>) -> Self {
        let len = array.len();
        Self {
            ctx,
            array,
            index: 0,
            len,
        }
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
        let item: Value<'_> = self
            .array
            .get(self.index)
            .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))?;
        self.index += 1;
        seed.deserialize(JsDeserializer {
            ctx: self.ctx,
            raw: item.as_raw(),
        })
        .map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.len.saturating_sub(self.index))
    }
}

struct JsMapAccess<'a, 'js> {
    ctx: &'a Ctx<'js>,
    iter: ObjectIter<'js, String, Value<'js>>,
    first: Option<(String, Value<'js>)>,
    pending_value: Option<Value<'js>>,
}

impl<'a, 'js> JsMapAccess<'a, 'js> {
    fn new(ctx: &'a Ctx<'js>, object: &Object<'js>) -> Self {
        Self {
            ctx,
            iter: object.own_props::<String, Value<'js>>(Filter::default()),
            first: None,
            pending_value: None,
        }
    }
}

impl<'de> MapAccess<'de> for JsMapAccess<'_, '_> {
    type Error = BridgeError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> BridgeResult<Option<K::Value>> {
        let next = match self.first.take() {
            Some(entry) => Some(entry),
            None => self
                .iter
                .next()
                .transpose()
                .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))?,
        };
        let Some((key, value)) = next else {
            return Ok(None);
        };
        self.pending_value = Some(value);
        seed.deserialize(StrDeserializer::<BridgeError>::new(&key))
            .map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> BridgeResult<V::Value> {
        let value = self
            .pending_value
            .take()
            .ok_or_else(|| BridgeError::generic("map value requested before key"))?;
        seed.deserialize(JsDeserializer {
            ctx: self.ctx,
            raw: value.as_raw(),
        })
    }
}

#[derive(Clone, Copy)]
struct JsDeserializer<'a, 'js> {
    ctx: &'a Ctx<'js>,
    raw: qjs::JSValue,
}

macro_rules! deserialize_ints {
    ($( $method:ident($convert:ident, $ty:ty) => $visit:ident; )*) => {$(
        fn $method<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
            let integer = $convert(self.ctx, self.raw)?;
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
                if let Some(array) = as_array(self.ctx, self.raw) {
                    return visitor.visit_seq(JsSeqAccess::new(self.ctx, array));
                }
                if let Some(buffer) = any_buffer_raw(self.ctx, self.raw) {
                    let raw = buffer?;
                    // SAFETY: `raw` points to a live buffer/view while `self.raw` is rooted.
                    return visitor.visit_bytes(unsafe { raw.as_ref() });
                }
                if let Some(object) = as_object(self.ctx, self.raw)
                    && is_plain_object(self.ctx, self.raw)?
                {
                    return visitor.visit_map(JsMapAccess::new(self.ctx, &object));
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

    deserialize_ints! {
        deserialize_i8(integer_as_i128, i8) => visit_i8;
        deserialize_i16(integer_as_i128, i16) => visit_i16;
        deserialize_i32(integer_as_i128, i32) => visit_i32;
        deserialize_i64(integer_as_i128, i64) => visit_i64;
        deserialize_i128(integer_as_i128, i128) => visit_i128;
        deserialize_u8(unsigned_as_u128, u8) => visit_u8;
        deserialize_u16(unsigned_as_u128, u16) => visit_u16;
        deserialize_u32(unsigned_as_u128, u32) => visit_u32;
        deserialize_u64(unsigned_as_u128, u64) => visit_u64;
        deserialize_u128(unsigned_as_u128, u128) => visit_u128;
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if let Some(buffer) = any_buffer_raw(self.ctx, self.raw) {
            let raw = buffer?;
            // SAFETY: `raw` points to a live buffer/view while `self.raw` is rooted.
            return visitor.visit_bytes(unsafe { raw.as_ref() });
        }
        if let Some(array) = as_array(self.ctx, self.raw) {
            return visitor.visit_byte_buf(bytes_from_array(self.ctx, &array)?);
        }
        Err(invalid_type(self.raw, "bytes"))
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        if let Some(buffer) = any_buffer_raw(self.ctx, self.raw) {
            let raw = buffer?;
            // SAFETY: `raw` is copied into an owned Vec immediately.
            return visitor.visit_byte_buf(unsafe { raw.as_ref() }.to_vec());
        }
        if let Some(array) = as_array(self.ctx, self.raw) {
            return visitor.visit_byte_buf(bytes_from_array(self.ctx, &array)?);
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
        if let Some(array) = as_array(self.ctx, self.raw) {
            return visitor.visit_seq(JsSeqAccess::new(self.ctx, array));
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
        let Some(object) = as_object(self.ctx, self.raw) else {
            return Err(invalid_type(self.raw, "map"));
        };
        visitor.visit_map(JsMapAccess::new(self.ctx, &object))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> BridgeResult<V::Value> {
        let Some(object) = as_object(self.ctx, self.raw) else {
            return Err(BridgeError::type_error(format!(
                "invalid type: {}, expected struct {name}",
                describe_raw(self.raw)
            )));
        };
        visitor.visit_map(JsMapAccess::new(self.ctx, &object))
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
        if let Some(object) = as_object(self.ctx, self.raw) {
            let mut iter = object.own_props::<String, Value<'_>>(Filter::default());
            if let Some(first) = iter
                .next()
                .transpose()
                .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))?
                && iter
                    .next()
                    .transpose()
                    .map_err(|error| BridgeError::from_rquickjs(self.ctx, &error))?
                    .is_none()
            {
                return visitor.visit_enum(MapAccessDeserializer::new(JsMapAccess {
                    ctx: self.ctx,
                    iter,
                    first: Some(first),
                    pending_value: None,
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
