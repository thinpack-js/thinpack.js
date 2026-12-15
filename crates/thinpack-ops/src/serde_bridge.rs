//! Serde conversion between [`OpValue`] and structured Rust values.

use std::fmt;
use std::iter::Peekable;
use std::slice;

use ::serde::de::value::StrDeserializer;
use ::serde::de::{self, DeserializeOwned, Deserializer, MapAccess, SeqAccess, Visitor};
use ::serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant, Serializer,
};
use thinpack_engine::{OpError, OpValue};

const MAX_SAFE_INTEGER: i128 = 9_007_199_254_740_991;
const MIN_SAFE_INTEGER: i128 = -9_007_199_254_740_991;
const MAX_SAFE_F64: f64 = 9_007_199_254_740_991.0;
const MIN_SAFE_F64: f64 = -9_007_199_254_740_991.0;
const MAX_SAFE_U64: u64 = 9_007_199_254_740_991;

/// Deserializes a structured Rust value from an [`OpValue`].
///
/// Accepts objects, arrays, byte buffers and scalar values according to serde's data
/// model. Shape and type mismatches map to `TypeError`; custom serde errors map to the
/// generic `Error` name. References are not supported because `T` is `DeserializeOwned`.
///
/// # Errors
/// Returns an [`OpError`] when `value` cannot be deserialized into `T`.
pub fn from_serde<T: DeserializeOwned>(value: &OpValue) -> Result<T, OpError> {
    T::deserialize(ValueDeserializer { value }).map_err(BridgeError::into_op_error)
}

/// Serializes a structured Rust value into an [`OpValue`].
///
/// Structs and maps become [`OpValue::Object`], sequences and tuples become
/// [`OpValue::Array`], `None` and unit become [`OpValue::Null`], `serialize_bytes`
/// becomes [`OpValue::Bytes`], and large 64/128-bit integers become
/// [`OpValue::BigInt`]. Externally tagged enum variants use `{"Variant": payload}` with
/// unit variants as their variant name.
///
/// # Errors
/// Returns an [`OpError`] when a custom `Serialize` implementation fails.
pub fn to_serde<T: Serialize + ?Sized>(value: &T) -> Result<OpValue, OpError> {
    value
        .serialize(ValueSerializer)
        .map_err(BridgeError::into_op_error)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BridgeError {
    error: OpError,
}

impl BridgeError {
    fn type_error(message: String) -> Self {
        Self {
            error: OpError::named("TypeError", message),
        }
    }

    fn generic(message: impl Into<String>) -> Self {
        Self {
            error: OpError::new(message),
        }
    }

    fn into_op_error(self) -> OpError {
        self.error
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.error, f)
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

const fn describe_value(value: &OpValue) -> &'static str {
    match value {
        OpValue::Void => "undefined",
        OpValue::Null => "null",
        OpValue::Bool(_) => "boolean",
        OpValue::Number(_) => "number",
        OpValue::BigInt(_) => "bigint",
        OpValue::Text(_) => "string",
        OpValue::Bytes(_) => "Uint8Array",
        OpValue::MutableBytes(_) => "mutable Uint8Array",
        OpValue::ArrayBuffer(_) => "ArrayBuffer",
        OpValue::Array(_) => "array",
        OpValue::Object(_) => "object",
        OpValue::Error(_) => "error",
    }
}

fn invalid_type(value: &OpValue, expected: &str) -> BridgeError {
    BridgeError::type_error(format!(
        "invalid type: {}, expected {expected}",
        describe_value(value)
    ))
}

fn integer_as_i128(value: &OpValue) -> Result<i128, BridgeError> {
    match value {
        OpValue::Number(number) => {
            if !number.is_finite()
                || number.fract() != 0.0
                || !(MIN_SAFE_F64..=MAX_SAFE_F64).contains(number)
            {
                return Err(BridgeError::type_error(format!(
                    "expected an integer number, got {number}"
                )));
            }
            #[expect(
                clippy::cast_possible_truncation,
                reason = "number is an integral value within the safe integer range"
            )]
            let integer = *number as i128;
            Ok(integer)
        }
        OpValue::BigInt(text) => text.parse::<i128>().map_err(|_| {
            BridgeError::type_error(format!("bigint `{text}` out of range for serde integer"))
        }),
        other => Err(invalid_type(other, "integer")),
    }
}

fn unsigned_as_u128(value: &OpValue) -> Result<u128, BridgeError> {
    if let OpValue::BigInt(text) = value {
        return text.parse::<u128>().map_err(|_| {
            BridgeError::type_error(format!("bigint `{text}` out of range for serde integer"))
        });
    }
    let integer = integer_as_i128(value)?;
    u128::try_from(integer)
        .map_err(|_| BridgeError::type_error(format!("integer {integer} out of range for u128")))
}

fn bytes_from_array(items: &[OpValue]) -> Result<Vec<u8>, BridgeError> {
    items
        .iter()
        .map(|item| {
            let integer = integer_as_i128(item)?;
            u8::try_from(integer).map_err(|_| {
                BridgeError::type_error(format!("byte integer {integer} out of range for u8"))
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
struct ValueSerializer;

#[derive(Debug)]
struct SequenceSerializer {
    items: Vec<OpValue>,
}

impl SequenceSerializer {
    fn new(len: Option<usize>) -> Self {
        Self {
            items: len.map_or_else(Vec::new, Vec::with_capacity),
        }
    }

    fn push<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeError> {
        self.items.push(value.serialize(ValueSerializer)?);
        Ok(())
    }
}

impl SerializeSeq for SequenceSerializer {
    type Ok = OpValue;
    type Error = BridgeError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeError> {
        self.push(value)
    }

    fn end(self) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Array(self.items))
    }
}

impl SerializeTuple for SequenceSerializer {
    type Ok = OpValue;
    type Error = BridgeError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeError> {
        self.push(value)
    }

    fn end(self) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Array(self.items))
    }
}

impl SerializeTupleStruct for SequenceSerializer {
    type Ok = OpValue;
    type Error = BridgeError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeError> {
        self.push(value)
    }

    fn end(self) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Array(self.items))
    }
}

#[derive(Debug)]
struct TupleVariantSerializer {
    variant: String,
    items: Vec<OpValue>,
}

impl SerializeTupleVariant for TupleVariantSerializer {
    type Ok = OpValue;
    type Error = BridgeError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeError> {
        self.items.push(value.serialize(ValueSerializer)?);
        Ok(())
    }

    fn end(self) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Object(vec![(
            self.variant,
            OpValue::Array(self.items),
        )]))
    }
}

#[derive(Debug, Default)]
struct MapSerializer {
    entries: Vec<(String, OpValue)>,
    pending_key: Option<String>,
}

impl MapSerializer {
    fn with_capacity(len: Option<usize>) -> Self {
        Self {
            entries: len.map_or_else(Vec::new, Vec::with_capacity),
            pending_key: None,
        }
    }

    fn insert(&mut self, key: String, value: OpValue) {
        if let Some((_, existing)) = self.entries.iter_mut().find(|(entry, _)| *entry == key) {
            *existing = value;
        } else {
            self.entries.push((key, value));
        }
    }

    fn finish(self) -> Result<OpValue, BridgeError> {
        if self.pending_key.is_some() {
            return Err(BridgeError::generic("map key serialized without a value"));
        }
        Ok(OpValue::Object(self.entries))
    }
}

impl SerializeMap for MapSerializer {
    type Ok = OpValue;
    type Error = BridgeError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), BridgeError> {
        self.pending_key = Some(map_key_to_string(key)?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), BridgeError> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| BridgeError::generic("map value serialized before key"))?;
        let value = value.serialize(ValueSerializer)?;
        self.insert(key, value);
        Ok(())
    }

    fn end(self) -> Result<OpValue, BridgeError> {
        self.finish()
    }
}

impl SerializeStruct for MapSerializer {
    type Ok = OpValue;
    type Error = BridgeError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), BridgeError> {
        let value = value.serialize(ValueSerializer)?;
        self.insert(key.to_owned(), value);
        Ok(())
    }

    fn end(self) -> Result<OpValue, BridgeError> {
        self.finish()
    }
}

#[derive(Debug)]
struct StructVariantSerializer {
    variant: String,
    map: MapSerializer,
}

impl SerializeStructVariant for StructVariantSerializer {
    type Ok = OpValue;
    type Error = BridgeError;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), BridgeError> {
        SerializeStruct::serialize_field(&mut self.map, key, value)
    }

    fn end(self) -> Result<OpValue, BridgeError> {
        let value = SerializeStruct::end(self.map)?;
        let OpValue::Object(entries) = value else {
            return Err(BridgeError::generic(
                "struct variant must serialize to an object",
            ));
        };
        Ok(OpValue::Object(vec![(
            self.variant,
            OpValue::Object(entries),
        )]))
    }
}

fn map_key_to_string<T: ?Sized + Serialize>(key: &T) -> Result<String, BridgeError> {
    match key.serialize(ValueSerializer)? {
        OpValue::Text(text) => Ok(text),
        OpValue::Number(number) => Ok(number.to_string()),
        OpValue::Bool(flag) => Ok(flag.to_string()),
        other => Err(BridgeError::type_error(format!(
            "map keys must be strings, got {}",
            describe_value(&other)
        ))),
    }
}

fn number_from_i128(value: i128) -> OpValue {
    if (MIN_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&value) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "value is within the exact JavaScript safe integer range"
        )]
        OpValue::Number(value as f64)
    } else {
        OpValue::BigInt(value.to_string())
    }
}

fn number_from_u128(value: u128) -> OpValue {
    if value <= u128::from(MAX_SAFE_U64) {
        #[expect(
            clippy::cast_precision_loss,
            reason = "value is within the exact JavaScript safe integer range"
        )]
        OpValue::Number(value as f64)
    } else {
        OpValue::BigInt(value.to_string())
    }
}

impl Serializer for ValueSerializer {
    type Ok = OpValue;
    type Error = BridgeError;
    type SerializeSeq = SequenceSerializer;
    type SerializeTuple = SequenceSerializer;
    type SerializeTupleStruct = SequenceSerializer;
    type SerializeTupleVariant = TupleVariantSerializer;
    type SerializeMap = MapSerializer;
    type SerializeStruct = MapSerializer;
    type SerializeStructVariant = StructVariantSerializer;

    fn serialize_bool(self, value: bool) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Bool(value))
    }

    fn serialize_i8(self, value: i8) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Number(f64::from(value)))
    }

    fn serialize_i16(self, value: i16) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Number(f64::from(value)))
    }

    fn serialize_i32(self, value: i32) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Number(f64::from(value)))
    }

    fn serialize_i64(self, value: i64) -> Result<OpValue, BridgeError> {
        Ok(number_from_i128(i128::from(value)))
    }

    fn serialize_i128(self, value: i128) -> Result<OpValue, BridgeError> {
        Ok(number_from_i128(value))
    }

    fn serialize_u8(self, value: u8) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Number(f64::from(value)))
    }

    fn serialize_u16(self, value: u16) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Number(f64::from(value)))
    }

    fn serialize_u32(self, value: u32) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Number(f64::from(value)))
    }

    fn serialize_u64(self, value: u64) -> Result<OpValue, BridgeError> {
        Ok(number_from_u128(u128::from(value)))
    }

    fn serialize_u128(self, value: u128) -> Result<OpValue, BridgeError> {
        Ok(number_from_u128(value))
    }

    fn serialize_f32(self, value: f32) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Number(f64::from(value)))
    }

    fn serialize_f64(self, value: f64) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Number(value))
    }

    fn serialize_char(self, value: char) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Text(value.to_string()))
    }

    fn serialize_str(self, value: &str) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Text(value.to_owned()))
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Bytes(value.to_vec()))
    }

    fn serialize_none(self) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Null)
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<OpValue, BridgeError> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Null)
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Null)
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Text(variant.to_owned()))
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<OpValue, BridgeError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<OpValue, BridgeError> {
        Ok(OpValue::Object(vec![(
            variant.to_owned(),
            value.serialize(self)?,
        )]))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, BridgeError> {
        Ok(SequenceSerializer::new(len))
    }

    fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, BridgeError> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleStruct, BridgeError> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeTupleVariant, BridgeError> {
        Ok(TupleVariantSerializer {
            variant: variant.to_owned(),
            items: Vec::with_capacity(len),
        })
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, BridgeError> {
        Ok(MapSerializer::with_capacity(len))
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStruct, BridgeError> {
        Ok(MapSerializer::with_capacity(Some(len)))
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<Self::SerializeStructVariant, BridgeError> {
        Ok(StructVariantSerializer {
            variant: variant.to_owned(),
            map: MapSerializer::with_capacity(Some(len)),
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct ValueDeserializer<'de> {
    value: &'de OpValue,
}

macro_rules! deserialize_signed_ints {
    ($($method:ident => $visit:ident, $ty:ty;)*) => {
        $(
            fn $method<V>(self, visitor: V) -> Result<V::Value, BridgeError>
            where
                V: Visitor<'de>,
            {
                let integer = integer_as_i128(self.value)?;
                let value = <$ty>::try_from(integer).map_err(|_| {
                    BridgeError::type_error(format!(
                        "integer {integer} out of range for {}",
                        stringify!($ty)
                    ))
                })?;
                visitor.$visit(value)
            }
        )*
    };
}

macro_rules! deserialize_unsigned_ints {
    ($($method:ident => $visit:ident, $ty:ty;)*) => {
        $(
            fn $method<V>(self, visitor: V) -> Result<V::Value, BridgeError>
            where
                V: Visitor<'de>,
            {
                let integer = unsigned_as_u128(self.value)?;
                let value = <$ty>::try_from(integer).map_err(|_| {
                    BridgeError::type_error(format!(
                        "integer {integer} out of range for {}",
                        stringify!($ty)
                    ))
                })?;
                visitor.$visit(value)
            }
        )*
    };
}

impl<'de> de::Deserializer<'de> for ValueDeserializer<'de> {
    type Error = BridgeError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Void | OpValue::Null => visitor.visit_unit(),
            OpValue::Bool(value) => visitor.visit_bool(*value),
            OpValue::Number(number) => {
                if number.is_finite() && number.fract() == 0.0 && *number >= 0.0 {
                    if *number <= MAX_SAFE_F64 {
                        #[expect(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            reason = "number is an integral value within the non-negative safe integer range"
                        )]
                        let value = *number as u64;
                        visitor.visit_u64(value)
                    } else {
                        visitor.visit_f64(*number)
                    }
                } else if number.is_finite() && number.fract() == 0.0 && *number >= MIN_SAFE_F64 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        reason = "number is an integral value within the safe integer range"
                    )]
                    let value = *number as i64;
                    visitor.visit_i64(value)
                } else {
                    visitor.visit_f64(*number)
                }
            }
            OpValue::BigInt(text) => {
                if let Ok(value) = text.parse::<i64>() {
                    visitor.visit_i64(value)
                } else if let Ok(value) = text.parse::<u64>() {
                    visitor.visit_u64(value)
                } else if let Ok(value) = text.parse::<i128>() {
                    visitor.visit_i128(value)
                } else if let Ok(value) = text.parse::<u128>() {
                    visitor.visit_u128(value)
                } else {
                    Err(BridgeError::type_error(format!(
                        "bigint `{text}` out of range for serde integer"
                    )))
                }
            }
            OpValue::Text(text) => visitor.visit_borrowed_str(text),
            OpValue::Bytes(bytes) | OpValue::ArrayBuffer(bytes) => {
                visitor.visit_borrowed_bytes(bytes)
            }
            OpValue::MutableBytes(bytes) => {
                let bytes = bytes.borrow();
                visitor.visit_bytes(&bytes)
            }
            OpValue::Array(items) => visitor.visit_seq(ArraySeqAccess { iter: items.iter() }),
            OpValue::Object(entries) => visitor.visit_map(ObjectMapAccess::new(entries)),
            OpValue::Error(error) => Err(BridgeError::type_error(format!(
                "cannot deserialize op error `{error}`"
            ))),
        }
    }

    fn deserialize_bool<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Bool(value) => visitor.visit_bool(*value),
            other => Err(invalid_type(other, "boolean")),
        }
    }

    deserialize_signed_ints! {
        deserialize_i8 => visit_i8, i8;
        deserialize_i16 => visit_i16, i16;
        deserialize_i32 => visit_i32, i32;
        deserialize_i64 => visit_i64, i64;
        deserialize_i128 => visit_i128, i128;
    }

    deserialize_unsigned_ints! {
        deserialize_u8 => visit_u8, u8;
        deserialize_u16 => visit_u16, u16;
        deserialize_u32 => visit_u32, u32;
        deserialize_u64 => visit_u64, u64;
        deserialize_u128 => visit_u128, u128;
    }

    fn deserialize_f32<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Number(number) => {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "JavaScript numbers narrow to f32"
                )]
                let value = *number as f32;
                visitor.visit_f32(value)
            }
            other => Err(invalid_type(other, "f32")),
        }
    }

    fn deserialize_f64<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Number(number) => visitor.visit_f64(*number),
            other => Err(invalid_type(other, "f64")),
        }
    }

    fn deserialize_char<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Text(text) => {
                let mut chars = text.chars();
                match (chars.next(), chars.next()) {
                    (Some(ch), None) => visitor.visit_char(ch),
                    _ => Err(BridgeError::type_error(format!(
                        "expected a single character, got string `{text}`"
                    ))),
                }
            }
            other => Err(invalid_type(other, "char")),
        }
    }

    fn deserialize_str<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Text(text) => visitor.visit_borrowed_str(text),
            other => Err(invalid_type(other, "string")),
        }
    }

    fn deserialize_string<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Text(text) => visitor.visit_string(text.clone()),
            other => Err(invalid_type(other, "string")),
        }
    }

    fn deserialize_bytes<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Bytes(bytes) | OpValue::ArrayBuffer(bytes) => {
                visitor.visit_borrowed_bytes(bytes)
            }
            OpValue::MutableBytes(bytes) => {
                let bytes = bytes.borrow();
                visitor.visit_bytes(&bytes)
            }
            OpValue::Array(items) => visitor.visit_byte_buf(bytes_from_array(items)?),
            other => Err(invalid_type(other, "bytes")),
        }
    }

    fn deserialize_byte_buf<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Bytes(bytes) | OpValue::ArrayBuffer(bytes) => {
                visitor.visit_byte_buf(bytes.clone())
            }
            OpValue::MutableBytes(bytes) => visitor.visit_byte_buf(bytes.borrow().clone()),
            OpValue::Array(items) => visitor.visit_byte_buf(bytes_from_array(items)?),
            other => Err(invalid_type(other, "bytes")),
        }
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Void | OpValue::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Void | OpValue::Null => visitor.visit_unit(),
            other => Err(invalid_type(other, "unit")),
        }
    }

    fn deserialize_unit_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Array(items) => visitor.visit_seq(ArraySeqAccess { iter: items.iter() }),
            OpValue::Bytes(bytes) | OpValue::ArrayBuffer(bytes) => {
                visitor.visit_seq(ByteSeqAccess { iter: bytes.iter() })
            }
            OpValue::MutableBytes(bytes) => {
                let bytes = bytes.borrow().clone();
                visitor.visit_seq(OwnedByteSeqAccess {
                    iter: bytes.into_iter(),
                })
            }
            other => Err(invalid_type(other, "sequence")),
        }
    }

    fn deserialize_tuple<V>(self, _len: usize, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Object(entries) => visitor.visit_map(ObjectMapAccess::new(entries)),
            other => Err(invalid_type(other, "map")),
        }
    }

    fn deserialize_struct<V>(
        self,
        name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Object(entries) => visitor.visit_map(ObjectMapAccess::new(entries)),
            other => Err(BridgeError::type_error(format!(
                "invalid type: {}, expected struct {name}",
                describe_value(other)
            ))),
        }
    }

    fn deserialize_enum<V>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        match self.value {
            OpValue::Text(variant) => visitor.visit_enum(EnumDeserializer {
                variant,
                content: None,
            }),
            OpValue::Object(entries) if entries.len() == 1 => {
                let (variant, content) = &entries[0];
                visitor.visit_enum(EnumDeserializer {
                    variant,
                    content: Some(content),
                })
            }
            other => Err(BridgeError::type_error(format!(
                "invalid type: {}, expected enum",
                describe_value(other)
            ))),
        }
    }

    fn deserialize_identifier<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        self.deserialize_str(visitor)
    }

    fn deserialize_ignored_any<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        self.deserialize_any(visitor)
    }
}

#[derive(Debug)]
struct ArraySeqAccess<'de> {
    iter: slice::Iter<'de, OpValue>,
}

impl<'de> SeqAccess<'de> for ArraySeqAccess<'de> {
    type Error = BridgeError;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, BridgeError> {
        self.iter
            .next()
            .map(|value| seed.deserialize(ValueDeserializer { value }))
            .transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

#[derive(Debug)]
struct ByteSeqAccess<'de> {
    iter: slice::Iter<'de, u8>,
}

impl<'de> SeqAccess<'de> for ByteSeqAccess<'de> {
    type Error = BridgeError;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, BridgeError> {
        self.iter
            .next()
            .map(|byte| seed.deserialize(ByteDeserializer(*byte)))
            .transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

#[derive(Debug)]
struct OwnedByteSeqAccess {
    iter: std::vec::IntoIter<u8>,
}

impl<'de> SeqAccess<'de> for OwnedByteSeqAccess {
    type Error = BridgeError;

    fn next_element_seed<T: de::DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, BridgeError> {
        self.iter
            .next()
            .map(|byte| seed.deserialize(ByteDeserializer(byte)))
            .transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

#[derive(Debug)]
struct ByteDeserializer(u8);

impl<'de> de::Deserializer<'de> for ByteDeserializer {
    type Error = BridgeError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        visitor.visit_u8(self.0)
    }

    ::serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

#[derive(Debug)]
struct ObjectMapAccess<'de> {
    iter: Peekable<slice::Iter<'de, (String, OpValue)>>,
}

impl<'de> ObjectMapAccess<'de> {
    fn new(entries: &'de [(String, OpValue)]) -> Self {
        Self {
            iter: entries.iter().peekable(),
        }
    }
}

impl<'de> MapAccess<'de> for ObjectMapAccess<'de> {
    type Error = BridgeError;

    fn next_key_seed<K: de::DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, BridgeError> {
        let Some(entry) = self.iter.peek().copied() else {
            return Ok(None);
        };
        seed.deserialize(StrDeserializer::<BridgeError>::new(entry.0.as_str()))
            .map(Some)
    }

    fn next_value_seed<V: de::DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, BridgeError> {
        let Some((_, value)) = self.iter.next() else {
            return Err(BridgeError::generic("map value requested without a key"));
        };
        seed.deserialize(ValueDeserializer { value })
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.iter.len())
    }
}

#[derive(Debug)]
struct EnumDeserializer<'de> {
    variant: &'de str,
    content: Option<&'de OpValue>,
}

impl<'de> de::EnumAccess<'de> for EnumDeserializer<'de> {
    type Error = BridgeError;
    type Variant = VariantDeserializer<'de>;

    fn variant_seed<V: de::DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant), BridgeError> {
        let value = seed.deserialize(StrDeserializer::<BridgeError>::new(self.variant))?;
        Ok((
            value,
            VariantDeserializer {
                content: self.content,
            },
        ))
    }
}

#[derive(Debug)]
struct VariantDeserializer<'de> {
    content: Option<&'de OpValue>,
}

impl<'de> de::VariantAccess<'de> for VariantDeserializer<'de> {
    type Error = BridgeError;

    fn unit_variant(self) -> Result<(), BridgeError> {
        match self.content {
            None | Some(OpValue::Void | OpValue::Null) => Ok(()),
            Some(other) => Err(invalid_type(other, "unit variant")),
        }
    }

    fn newtype_variant_seed<T: de::DeserializeSeed<'de>>(
        self,
        seed: T,
    ) -> Result<T::Value, BridgeError> {
        let value = self.content.ok_or_else(|| {
            BridgeError::type_error("expected newtype variant payload".to_owned())
        })?;
        seed.deserialize(ValueDeserializer { value })
    }

    fn tuple_variant<V>(self, len: usize, visitor: V) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        let value = self
            .content
            .ok_or_else(|| BridgeError::type_error("expected tuple variant payload".to_owned()))?;
        ValueDeserializer { value }.deserialize_tuple(len, visitor)
    }

    fn struct_variant<V>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, BridgeError>
    where
        V: Visitor<'de>,
    {
        let value = self
            .content
            .ok_or_else(|| BridgeError::type_error("expected struct variant payload".to_owned()))?;
        ValueDeserializer { value }.deserialize_struct("variant", fields, visitor)
    }
}
