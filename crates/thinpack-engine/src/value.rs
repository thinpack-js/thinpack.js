use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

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
    Error(Box<OpError>),
}

impl OpValue {
    /// Wraps an [`OpError`] in an [`OpValue::Error`] variant.
    #[must_use]
    pub fn error(error: OpError) -> Self {
        Self::Error(Box::new(error))
    }
}

/// Exception-shaped error returned by an op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError {
    /// Exception class or constructor name, such as `TypeError`.
    pub name: String,
    /// Exception message without the name prefix.
    pub message: String,
    /// Additional string-valued properties assigned to the JavaScript error object.
    ///
    /// Common entries are `code`, `url`, and custom `stack` values (for errors rebuilt
    /// across an execution boundary). Backends assign each entry as an own property
    /// without clobbering existing class properties, except that `stack` overrides the
    /// rebuilt stack when supplied.
    pub properties: Vec<(String, String)>,
}

impl OpError {
    /// Creates an error with the generic `Error` name.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self::named("Error", message)
    }

    /// Creates an error with an explicit engine-level error name.
    #[must_use]
    pub fn named(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
            properties: Vec::new(),
        }
    }

    /// Adds a string-valued property to be assigned on the JavaScript error object.
    #[must_use]
    pub fn with_property(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.properties.push((name.into(), value.into()));
        self
    }

    /// Adds multiple string-valued properties to the JavaScript error object.
    #[must_use]
    pub fn with_properties(
        mut self,
        properties: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        self.properties.extend(properties);
        self
    }

    /// Looks up the last value assigned to `name`, if present.
    #[must_use]
    pub fn property(&self, name: &str) -> Option<&str> {
        self.properties
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}

impl std::error::Error for OpError {}
