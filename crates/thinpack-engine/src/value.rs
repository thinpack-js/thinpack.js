use std::fmt;

/// Engine-neutral identifier assigned to a registered op.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OpId(pub u32);

/// Identifier for a pending async op promise, matching the JS promise stub's id.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PromiseId(pub u32);

/// Engine-neutral value crossing the op boundary.
///
/// This is deliberately a small operation result envelope rather than a portable
/// JavaScript object model. Object, symbol, function, promise and module values stay
/// behind the backend seam until a concrete extension needs them.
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
    /// JavaScript `BigInt`, represented as a canonical base-10 string so arbitrary
    /// precision round-trips without an engine-sized integer limit.
    BigInt(String),
    /// JavaScript string.
    Text(String),
    /// Raw bytes that map to a `Uint8Array` in JavaScript and are copied at the
    /// boundary.
    Bytes(Vec<u8>),
    /// Raw bytes that map to an `ArrayBuffer` in JavaScript and are copied at the
    /// boundary, distinct from [`Bytes`](Self::Bytes).
    ArrayBuffer(Vec<u8>),
    /// Error thrown or rejected by an op.
    Error(OpError),
}

/// Exception-shaped error returned by an op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError {
    /// Exception class or constructor name, such as `TypeError`.
    pub name: String,
    /// Exception message without the name prefix.
    pub message: String,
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
        }
    }
}

impl fmt::Display for OpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}

impl std::error::Error for OpError {}
