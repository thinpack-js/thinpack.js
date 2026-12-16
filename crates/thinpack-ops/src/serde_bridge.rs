//! Serde conversion between [`OpValue`] and structured Rust values.

use std::fmt;

use ::serde::de::value::{
    MapAccessDeserializer, MapDeserializer, SeqDeserializer, StrDeserializer,
};
use ::serde::de::{self, DeserializeOwned, Visitor};
use ::serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant, Serializer,
};
use rustc_hash::{FxBuildHasher, FxHashMap};
use thinpack_engine::{OpError, OpValue};

use crate::convert::{parse_safe_integer, safe_i128_to_f64, safe_u128_to_f64};

/// Deserializes a structured Rust value from an [`OpValue`].
///
/// Objects, arrays, byte buffers, and scalars follow serde's data model. Shape and type
/// mismatches map to `TypeError`; custom serde errors map to generic `Error`.
///
/// # Errors
/// Returns an [`OpError`] when `value` cannot be deserialized into `T`.
pub fn from_serde<T: DeserializeOwned>(value: &OpValue) -> Result<T, OpError> {
    T::deserialize(ValueDeserializer { value }).map_err(BridgeError::into_op_error)
}

/// Serializes a structured Rust value into an [`OpValue`].
///
/// Structs/maps become [`OpValue::Object`], sequences/tuples become [`OpValue::Array`],
/// `None` and unit become [`OpValue::Null`], `serialize_bytes` becomes [`OpValue::Bytes`],
/// and large integers become [`OpValue::BigInt`]. Externally tagged enum variants use
/// `{"Variant": payload}`; unit variants use their name.
///
/// # Errors
/// Returns an [`OpError`] when a custom `Serialize` implementation fails.
pub fn to_serde<T: Serialize + ?Sized>(value: &T) -> Result<OpValue, OpError> {
    value
        .serialize(ValueSerializer)
        .map_err(BridgeError::into_op_error)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BridgeError(OpError);

impl BridgeError {
    fn type_error(message: impl Into<String>) -> Self {
        Self(OpError::named("TypeError", message))
    }

    fn generic(message: impl Into<String>) -> Self {
        Self(OpError::new(message))
    }

    fn into_op_error(self) -> OpError {
        self.0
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

fn bigint_range_error(text: &str) -> BridgeError {
    BridgeError::type_error(format!("bigint `{text}` out of range for serde integer"))
}

fn integer_as_i128(value: &OpValue) -> BridgeResult<i128> {
    match value {
        OpValue::Number(number) => parse_safe_integer(*number).map(i128::from).ok_or_else(|| {
            BridgeError::type_error(format!("expected an integer number, got {number}"))
        }),
        OpValue::BigInt(text) => text.parse::<i128>().map_err(|_| bigint_range_error(text)),
        other => Err(invalid_type(other, "integer")),
    }
}

fn unsigned_as_u128(value: &OpValue) -> BridgeResult<u128> {
    if let OpValue::BigInt(text) = value {
        return text.parse::<u128>().map_err(|_| bigint_range_error(text));
    }
    let integer = integer_as_i128(value)?;
    u128::try_from(integer)
        .map_err(|_| BridgeError::type_error(format!("integer {integer} out of range for u128")))
}

fn bytes_from_array(items: &[OpValue]) -> BridgeResult<Vec<u8>> {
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

#[derive(Debug, Clone, Copy)]
struct ValueSerializer;

const MAP_INDEX_THRESHOLD: usize = 16;

#[derive(Debug)]
struct SequenceSerializer {
    variant: Option<&'static str>,
    items: Vec<OpValue>,
}

impl SequenceSerializer {
    fn new(variant: Option<&'static str>, len: Option<usize>) -> Self {
        Self {
            variant,
            items: len.map_or_else(Vec::new, Vec::with_capacity),
        }
    }

    fn push<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
        self.items.push(value.serialize(ValueSerializer)?);
        Ok(())
    }

    fn finish(self) -> OpValue {
        let items = OpValue::Array(self.items);
        match self.variant {
            Some(variant) => tagged(variant.to_owned(), items),
            None => items,
        }
    }
}

fn tagged(variant: String, payload: OpValue) -> OpValue {
    OpValue::Object(vec![(variant, payload)])
}

macro_rules! impl_sequence_serializer {
    ($( $trait:ident, $method:ident; )*) => {
        $(
            impl $trait for SequenceSerializer {
                type Ok = OpValue;
                type Error = BridgeError;

                fn $method<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
                    self.push(value)
                }

                fn end(self) -> BridgeResult<OpValue> {
                    Ok(self.finish())
                }
            }
        )*
    };
}

impl_sequence_serializer! {
    SerializeSeq, serialize_element;
    SerializeTuple, serialize_element;
    SerializeTupleStruct, serialize_field;
    SerializeTupleVariant, serialize_field;
}

#[derive(Debug)]
struct StructSerializer {
    entries: Vec<(String, OpValue)>,
    variant: Option<&'static str>,
}

impl StructSerializer {
    fn new(variant: Option<&'static str>, len: usize) -> Self {
        Self {
            entries: Vec::with_capacity(len),
            variant,
        }
    }

    fn push<T: ?Sized + Serialize>(&mut self, key: &'static str, value: &T) -> BridgeResult<()> {
        let value = value.serialize(ValueSerializer)?;
        self.entries.push((key.to_owned(), value));
        Ok(())
    }

    fn finish(self) -> OpValue {
        let object = OpValue::Object(self.entries);
        match self.variant {
            Some(variant) => tagged(variant.to_owned(), object),
            None => object,
        }
    }
}

macro_rules! impl_struct_serializer {
    ($( $trait:ident; )*) => {
        $(
            impl $trait for StructSerializer {
                type Ok = OpValue;
                type Error = BridgeError;

                fn serialize_field<T: ?Sized + Serialize>(
                    &mut self,
                    key: &'static str,
                    value: &T,
                ) -> BridgeResult<()> {
                    self.push(key, value)
                }

                fn end(self) -> BridgeResult<OpValue> {
                    Ok(self.finish())
                }
            }
        )*
    };
}

impl_struct_serializer! {
    SerializeStruct;
    SerializeStructVariant;
}

#[derive(Debug)]
struct MapSerializer {
    entries: Vec<(String, OpValue)>,
    index: Option<FxHashMap<String, usize>>,
    pending_key: Option<String>,
}

impl MapSerializer {
    fn new(len: Option<usize>) -> Self {
        Self {
            entries: len.map_or_else(Vec::new, Vec::with_capacity),
            index: None,
            pending_key: None,
        }
    }

    fn insert(&mut self, key: String, value: OpValue) {
        if let Some(index) = &mut self.index {
            if let Some(&slot) = index.get(&key) {
                self.entries[slot].1 = value;
            } else {
                index.insert(key.clone(), self.entries.len());
                self.entries.push((key, value));
            }
            return;
        }
        if let Some((_, existing)) = self.entries.iter_mut().find(|(k, _)| k == &key) {
            *existing = value;
            return;
        }
        if self.entries.len() == MAP_INDEX_THRESHOLD {
            let mut index =
                FxHashMap::with_capacity_and_hasher(self.entries.len() + 1, FxBuildHasher);
            for (slot, (existing_key, _)) in self.entries.iter().enumerate() {
                index.insert(existing_key.clone(), slot);
            }
            index.insert(key.clone(), self.entries.len());
            self.entries.push((key, value));
            self.index = Some(index);
        } else {
            self.entries.push((key, value));
        }
    }

    fn finish(self) -> BridgeResult<OpValue> {
        if self.pending_key.is_some() {
            return Err(BridgeError::generic("map key serialized without a value"));
        }
        Ok(OpValue::Object(self.entries))
    }
}

impl SerializeMap for MapSerializer {
    type Ok = OpValue;
    type Error = BridgeError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> BridgeResult<()> {
        self.pending_key = Some(map_key_to_string(key)?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> BridgeResult<()> {
        let key = self
            .pending_key
            .take()
            .ok_or_else(|| BridgeError::generic("map value serialized before key"))?;
        let value = value.serialize(ValueSerializer)?;
        self.insert(key, value);
        Ok(())
    }

    fn serialize_entry<K: ?Sized + Serialize, V: ?Sized + Serialize>(
        &mut self,
        key: &K,
        value: &V,
    ) -> BridgeResult<()> {
        if self.pending_key.is_some() {
            return Err(BridgeError::generic("map key serialized without a value"));
        }
        let key = map_key_to_string(key)?;
        let value = value.serialize(ValueSerializer)?;
        self.insert(key, value);
        Ok(())
    }

    fn end(self) -> BridgeResult<OpValue> {
        self.finish()
    }
}

fn map_key_to_string<T: ?Sized + Serialize>(key: &T) -> BridgeResult<String> {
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
    safe_i128_to_f64(value).map_or_else(|| OpValue::BigInt(value.to_string()), OpValue::Number)
}

fn number_from_u128(value: u128) -> OpValue {
    safe_u128_to_f64(value).map_or_else(|| OpValue::BigInt(value.to_string()), OpValue::Number)
}

macro_rules! serialize_value {
    ($( $method:ident($($arg:ident : $ty:ty),*) -> $ret:ty => $out:expr; )*) => {
        $(
            fn $method(self $(, $arg: $ty)*) -> BridgeResult<$ret> {
                Ok($out)
            }
        )*
    };
}

impl Serializer for ValueSerializer {
    type Ok = OpValue;
    type Error = BridgeError;
    type SerializeSeq = SequenceSerializer;
    type SerializeTuple = SequenceSerializer;
    type SerializeTupleStruct = SequenceSerializer;
    type SerializeTupleVariant = SequenceSerializer;
    type SerializeMap = MapSerializer;
    type SerializeStruct = StructSerializer;
    type SerializeStructVariant = StructSerializer;

    serialize_value! {
        serialize_bool(value: bool) -> OpValue => OpValue::Bool(value);
        serialize_i8(value: i8) -> OpValue => OpValue::Number(f64::from(value));
        serialize_i16(value: i16) -> OpValue => OpValue::Number(f64::from(value));
        serialize_i32(value: i32) -> OpValue => OpValue::Number(f64::from(value));
        serialize_i64(value: i64) -> OpValue => number_from_i128(i128::from(value));
        serialize_i128(value: i128) -> OpValue => number_from_i128(value);
        serialize_u8(value: u8) -> OpValue => OpValue::Number(f64::from(value));
        serialize_u16(value: u16) -> OpValue => OpValue::Number(f64::from(value));
        serialize_u32(value: u32) -> OpValue => OpValue::Number(f64::from(value));
        serialize_u64(value: u64) -> OpValue => number_from_u128(u128::from(value));
        serialize_u128(value: u128) -> OpValue => number_from_u128(value);
        serialize_f32(value: f32) -> OpValue => OpValue::Number(f64::from(value));
        serialize_f64(value: f64) -> OpValue => OpValue::Number(value);
        serialize_char(value: char) -> OpValue => OpValue::Text(value.to_string());
        serialize_str(value: &str) -> OpValue => OpValue::Text(value.to_owned());
        serialize_bytes(value: &[u8]) -> OpValue => OpValue::Bytes(value.to_vec());
        serialize_none() -> OpValue => OpValue::Null;
        serialize_unit() -> OpValue => OpValue::Null;
        serialize_unit_struct(_name: &'static str) -> OpValue => OpValue::Null;
        serialize_unit_variant(_name: &'static str, _variant_index: u32, variant: &'static str) -> OpValue => OpValue::Text(variant.to_owned());
        serialize_seq(len: Option<usize>) -> Self::SerializeSeq => SequenceSerializer::new(None, len);
        serialize_map(len: Option<usize>) -> Self::SerializeMap => MapSerializer::new(len);
        serialize_struct(_name: &'static str, len: usize) -> Self::SerializeStruct => StructSerializer::new(None, len);
        serialize_tuple_variant(_name: &'static str, _variant_index: u32, variant: &'static str, len: usize) -> Self::SerializeTupleVariant => SequenceSerializer::new(Some(variant), Some(len));
        serialize_struct_variant(_name: &'static str, _variant_index: u32, variant: &'static str, len: usize) -> Self::SerializeStructVariant => StructSerializer::new(Some(variant), len);
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> BridgeResult<OpValue> {
        value.serialize(self)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        value: &T,
    ) -> BridgeResult<OpValue> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> BridgeResult<OpValue> {
        Ok(tagged(variant.to_owned(), value.serialize(self)?))
    }

    fn serialize_tuple(self, len: usize) -> BridgeResult<Self::SerializeTuple> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> BridgeResult<Self::SerializeTupleStruct> {
        self.serialize_seq(Some(len))
    }
}

#[derive(Debug, Clone, Copy)]
struct ValueDeserializer<'de> {
    value: &'de OpValue,
}

impl<'de> de::IntoDeserializer<'de, BridgeError> for ValueDeserializer<'de> {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self::Deserializer {
        self
    }
}

macro_rules! deserialize_single {
    ($( $method:ident($visitor:ident, $expected:literal, $pattern:pat) => $visit:ident($value:expr); )*) => {
        $(
            fn $method<V: Visitor<'de>>(self, $visitor: V) -> BridgeResult<V::Value> {
                match self.value {
                    $pattern => $visitor.$visit($value),
                    other => Err(invalid_type(other, $expected)),
                }
            }
        )*
    };
}

macro_rules! deserialize_ints {
    ($( $method:ident($convert:ident, $ty:ty) => $visit:ident; )*) => {
        $(
            fn $method<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
                let integer = $convert(self.value)?;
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

macro_rules! object_map {
    ($entries:expr) => {
        MapDeserializer::<_, BridgeError>::new($entries.iter().map(|(key, value)| {
            (
                StrDeserializer::<BridgeError>::new(key.as_str()),
                ValueDeserializer { value },
            )
        }))
    };
}

impl<'de> de::Deserializer<'de> for ValueDeserializer<'de> {
    type Error = BridgeError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        match self.value {
            OpValue::Void | OpValue::Null => visitor.visit_unit(),
            OpValue::Bool(value) => visitor.visit_bool(*value),
            OpValue::Number(number) => match parse_safe_integer(*number) {
                Some(value) if value >= 0 => visitor.visit_u64(value.cast_unsigned()),
                Some(value) => visitor.visit_i64(value),
                None => visitor.visit_f64(*number),
            },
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
                    Err(bigint_range_error(text))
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
            OpValue::Array(items) => visitor.visit_seq(SeqDeserializer::<_, BridgeError>::new(
                items.iter().map(|value| ValueDeserializer { value }),
            )),
            OpValue::Object(entries) => visitor.visit_map(object_map!(entries)),
            OpValue::Error(error) => Err(BridgeError::type_error(format!(
                "cannot deserialize op error `{error}`"
            ))),
        }
    }

    deserialize_single! {
        deserialize_bool(visitor, "boolean", OpValue::Bool(value)) => visit_bool(*value);
        deserialize_f32(visitor, "f32", OpValue::Number(number)) => visit_f32(narrow_f32(*number));
        deserialize_f64(visitor, "f64", OpValue::Number(number)) => visit_f64(*number);
        deserialize_char(visitor, "char", OpValue::Text(text)) => visit_char(single_char(text)?);
        deserialize_str(visitor, "string", OpValue::Text(text)) => visit_borrowed_str(text);
        deserialize_string(visitor, "string", OpValue::Text(text)) => visit_string(text.clone());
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

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        match self.value {
            OpValue::Bytes(bytes) | OpValue::ArrayBuffer(bytes) => {
                visitor.visit_byte_buf(bytes.clone())
            }
            OpValue::MutableBytes(bytes) => visitor.visit_byte_buf(bytes.borrow().clone()),
            OpValue::Array(items) => visitor.visit_byte_buf(bytes_from_array(items)?),
            other => Err(invalid_type(other, "bytes")),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        match self.value {
            OpValue::Void | OpValue::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> BridgeResult<V::Value> {
        match self.value {
            OpValue::Void | OpValue::Null => visitor.visit_unit(),
            other => Err(invalid_type(other, "unit")),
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
        match self.value {
            OpValue::Array(items) => visitor.visit_seq(SeqDeserializer::<_, BridgeError>::new(
                items.iter().map(|value| ValueDeserializer { value }),
            )),
            OpValue::Bytes(bytes) | OpValue::ArrayBuffer(bytes) => visitor.visit_seq(
                SeqDeserializer::<_, BridgeError>::new(bytes.iter().copied()),
            ),
            OpValue::MutableBytes(bytes) => {
                let bytes = bytes.borrow();
                visitor.visit_seq(SeqDeserializer::<_, BridgeError>::new(
                    bytes.iter().copied(),
                ))
            }
            other => Err(invalid_type(other, "sequence")),
        }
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
        match self.value {
            OpValue::Object(entries) => visitor.visit_map(object_map!(entries)),
            other => Err(invalid_type(other, "map")),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> BridgeResult<V::Value> {
        match self.value {
            OpValue::Object(entries) => visitor.visit_map(object_map!(entries)),
            other => Err(BridgeError::type_error(format!(
                "invalid type: {}, expected struct {name}",
                describe_value(other)
            ))),
        }
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> BridgeResult<V::Value> {
        match self.value {
            OpValue::Text(variant) => {
                visitor.visit_enum(StrDeserializer::<BridgeError>::new(variant))
            }
            OpValue::Object(entries) if entries.len() == 1 => {
                visitor.visit_enum(MapAccessDeserializer::new(object_map!(entries)))
            }
            other => Err(BridgeError::type_error(format!(
                "invalid type: {}, expected enum",
                describe_value(other)
            ))),
        }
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
    use std::cell::RefCell;
    use std::rc::Rc;

    use ::serde::Deserialize;
    use ::serde::ser::{Serialize, SerializeMap, Serializer};
    use thinpack_engine::OpValue;

    use crate::{from_serde, to_serde};

    #[test]
    fn map_serializer_handles_threshold_transition_and_overwrites() {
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

        let OpValue::Object(entries) = to_serde(&LargeMap).expect("large map") else {
            panic!("expected object");
        };
        assert_eq!(entries.len(), 24);
        assert_eq!(entries[0], ("k0".to_owned(), OpValue::Number(100.0)));
        assert_eq!(entries[15], ("k15".to_owned(), OpValue::Number(15.0)));
        assert_eq!(entries[16], ("k16".to_owned(), OpValue::Number(16.0)));
        assert_eq!(entries[20], ("k20".to_owned(), OpValue::Number(200.0)));
    }

    #[test]
    fn deserialize_ignored_any_skips_unknown_fields_and_mutable_bytes_seq() {
        #[derive(Debug, Deserialize, PartialEq)]
        #[serde(crate = "::serde")]
        struct Partial {
            keep: u32,
        }

        let input = OpValue::Object(vec![
            ("keep".to_owned(), OpValue::Number(7.0)),
            (
                "ignored".to_owned(),
                OpValue::Array(vec![OpValue::Text("skip".to_owned())]),
            ),
        ]);
        assert_eq!(
            from_serde::<Partial>(&input).expect("partial"),
            Partial { keep: 7 }
        );

        let mutable = OpValue::MutableBytes(Rc::new(RefCell::new(vec![10_u8, 20, 30])));
        assert_eq!(
            from_serde::<Vec<u8>>(&mutable).expect("mutable seq"),
            vec![10, 20, 30]
        );
    }
}
