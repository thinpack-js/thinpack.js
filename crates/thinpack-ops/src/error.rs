//! Portable JavaScript-shaped op errors.

use std::fmt;

use thinpack_engine::OpError;

use crate::convert::IntoOpError;

/// JavaScript exception payload returned by fallible `#[op2]` functions.
///
/// Messages are preserved verbatim, including embedded NUL separators such as the
/// production `code\0detail` convention consumed by JavaScript wrappers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsErrorBox {
    name: String,
    message: String,
}

impl JsErrorBox {
    /// Creates an error with an explicit JavaScript error name and message.
    #[must_use]
    pub fn new(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
        }
    }

    /// Creates an error with the generic `Error` name.
    #[must_use]
    pub fn generic(message: impl Into<String>) -> Self {
        Self::new("Error", message)
    }

    /// Creates an error with the `TypeError` name.
    #[must_use]
    pub fn type_error(message: impl Into<String>) -> Self {
        Self::new("TypeError", message)
    }
}

impl IntoOpError for JsErrorBox {
    fn into_op_error(self) -> OpError {
        OpError::named(self.name, self.message)
    }
}

impl fmt::Display for JsErrorBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}

impl std::error::Error for JsErrorBox {}
