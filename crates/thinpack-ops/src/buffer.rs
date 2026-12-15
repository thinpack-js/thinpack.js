//! Portable byte-buffer types for `#[op2]` and serde payloads.

use std::ops::Deref;

use ::serde::de::{self, Visitor};
use ::serde::{Deserialize, Deserializer, Serialize, Serializer};
use thinpack_engine::{OpError, OpValue};

use crate::convert::{FromOpValue, IntoOpValue};

/// Owned byte buffer passed to `#[buffer] JsBuffer` arguments and returned as `Uint8Array`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JsBuffer(Vec<u8>);

impl JsBuffer {
    /// Returns a copy of the buffer contents.
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        self.0.clone()
    }

    /// Consumes the buffer and returns the underlying bytes.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl Deref for JsBuffer {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<[u8]> for JsBuffer {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for JsBuffer {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl From<JsBuffer> for Vec<u8> {
    fn from(buffer: JsBuffer) -> Self {
        buffer.0
    }
}

impl<'a> FromOpValue<'a> for JsBuffer {
    fn from_op_value(value: &'a OpValue) -> Result<Self, OpError> {
        match value {
            OpValue::Bytes(bytes) => Ok(Self(bytes.clone())),
            _ => Err(OpError::named("TypeError", "expected Uint8Array")),
        }
    }
}

impl IntoOpValue for JsBuffer {
    fn into_op_value(self) -> Result<OpValue, OpError> {
        Ok(OpValue::Bytes(self.0))
    }
}

/// Byte buffer wrapper whose serde representation is binary `OpValue::Bytes`.
///
/// Serializing uses `serialize_bytes` (and deserializing accepts byte payloads), so
/// JavaScript observes a `Uint8Array` rather than an array of numbers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ToJsBuffer(Vec<u8>);

impl ToJsBuffer {
    /// Returns a copy of the buffer contents.
    #[must_use]
    pub fn to_vec(&self) -> Vec<u8> {
        self.0.clone()
    }

    /// Consumes the wrapper and returns the underlying bytes.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }
}

impl Deref for ToJsBuffer {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<[u8]> for ToJsBuffer {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for ToJsBuffer {
    fn from(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }
}

impl From<&[u8]> for ToJsBuffer {
    fn from(bytes: &[u8]) -> Self {
        Self(bytes.to_vec())
    }
}

impl From<ToJsBuffer> for Vec<u8> {
    fn from(buffer: ToJsBuffer) -> Self {
        buffer.0
    }
}

impl Serialize for ToJsBuffer {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_bytes(&self.0)
    }
}

impl<'de> Deserialize<'de> for ToJsBuffer {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_byte_buf(ToJsBufferVisitor)
    }
}

struct ToJsBufferVisitor;

impl<'de> Visitor<'de> for ToJsBufferVisitor {
    type Value = ToJsBuffer;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a byte buffer")
    }

    fn visit_bytes<E>(self, value: &[u8]) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(ToJsBuffer(value.to_vec()))
    }

    fn visit_byte_buf<E>(self, value: Vec<u8>) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        Ok(ToJsBuffer(value))
    }

    fn visit_seq<A>(self, mut sequence: A) -> Result<Self::Value, A::Error>
    where
        A: de::SeqAccess<'de>,
    {
        let mut bytes = Vec::new();
        while let Some(byte) = sequence.next_element::<u8>()? {
            bytes.push(byte);
        }
        Ok(ToJsBuffer(bytes))
    }
}
