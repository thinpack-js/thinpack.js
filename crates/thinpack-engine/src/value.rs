use std::cell::RefCell;
use std::rc::Rc;

use crate::error::JsError;

/// Engine-neutral identifier assigned to a registered op.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpId(pub u32);

/// Identifier for a pending async op promise, matching the JS promise stub's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PromiseId(pub u32);

/// Engine-neutral structured op value crossing the host/JavaScript boundary.
///
/// Objects preserve property insertion order as `(name, value)` pairs; arrays preserve
/// element order. Values are copied across the boundary, and unsupported JavaScript
/// values are rejected rather than coerced.
#[derive(Debug, Clone, PartialEq)]
pub enum OpValue {
    /// JavaScript `undefined`.
    Void,
    /// JavaScript `null`, distinct from [`Void`](Self::Void).
    Null,
    /// JavaScript boolean.
    Bool(bool),
    /// JavaScript number.
    Number(f64),
    /// JavaScript `BigInt` as a canonical base-10 string for arbitrary precision.
    BigInt(String),
    /// JavaScript string.
    Text(String),
    /// Copied `Uint8Array` bytes.
    Bytes(Vec<u8>),
    /// Ephemeral mutable-buffer argument crossing the JS/Rust boundary.
    ///
    /// Backends initialize the cell from an `ArrayBuffer` view before invoking a
    /// synchronous op; handlers mutate the cell in place, and the backend copies the
    /// resulting bytes back into the original JavaScript view after the call. The
    /// value is only valid for the duration of that call and is not a general
    /// returnable value; backends that convert it to JavaScript copy its bytes.
    MutableBytes(Rc<RefCell<Vec<u8>>>),
    /// Copied `ArrayBuffer` bytes, distinct from [`Bytes`](Self::Bytes).
    ArrayBuffer(Vec<u8>),
    /// JavaScript array; elements preserve their order.
    Array(Vec<Self>),
    /// Plain JavaScript object as ordered own enumerable string properties.
    Object(Vec<(String, Self)>),
    /// Error thrown or rejected by an op.
    Error(Box<JsError>),
}

impl OpValue {
    /// Wraps a [`JsError`] in an [`OpValue::Error`] variant.
    #[must_use]
    pub fn error(error: JsError) -> Self {
        Self::Error(Box::new(error))
    }
}
