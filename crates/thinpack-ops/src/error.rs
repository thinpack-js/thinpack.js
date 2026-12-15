//! Portable JavaScript-shaped op errors.

use std::borrow::Cow;
use std::fmt;

use thinpack_engine::OpError;

use crate::convert::IntoOpError;

/// Portable JavaScript error-class description for capability error types.
///
/// This mirrors the subset of `deno_error::JsErrorClass` needed by Thinpack ops without
/// depending on the V8-oriented crate: the default [`class`](Self::class) is `"Error"`,
/// the default [`message`](Self::message) is [`Display`](fmt::Display), and
/// [`additional_properties`](Self::additional_properties) is empty. The methods are
/// intentionally named without the `get_` prefix; implementors with an inherent
/// `message` method should call these through the trait (for example
/// `JsErrorClass::message(self)`).
pub trait JsErrorClass: std::error::Error + Send + Sync + 'static {
    /// Returns the JavaScript error constructor or class name.
    fn class(&self) -> Cow<'static, str> {
        Cow::Borrowed("Error")
    }

    /// Returns the JavaScript error message.
    fn message(&self) -> Cow<'static, str> {
        Cow::Owned(self.to_string())
    }

    /// Returns additional string properties assigned on the JavaScript error object.
    fn additional_properties(&self) -> Vec<(String, String)> {
        Vec::new()
    }
}

/// JavaScript exception payload returned by fallible `#[op2]` functions.
///
/// Messages are preserved verbatim, including embedded NUL separators such as the
/// production `code\0detail` convention consumed by JavaScript wrappers. Additional
/// string properties (such as `code`, `url`, or a custom `stack`) are assigned as own
/// properties on the thrown or rejected JavaScript error object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsErrorBox {
    name: String,
    message: String,
    properties: Vec<(String, String)>,
}

impl JsErrorBox {
    /// Creates an error with an explicit JavaScript error name and message.
    #[must_use]
    pub fn new(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
            properties: Vec::new(),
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

    /// Creates an error from any owned [`JsErrorClass`] implementation.
    #[must_use]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "owned from_err matches map_err usability and deno_error's JsErrorBox::from_err"
    )]
    pub fn from_err<E: JsErrorClass>(error: E) -> Self {
        let name = error.class().into_owned();
        let message = error.message().into_owned();
        let properties = error.additional_properties();
        Self {
            name,
            message,
            properties,
        }
    }

    /// Adds a string-valued property assigned on the JavaScript error object.
    #[must_use]
    pub fn with_property(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.properties.push((name.into(), value.into()));
        self
    }

    /// Adds multiple string-valued properties assigned on the JavaScript error object.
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

impl IntoOpError for JsErrorBox {
    fn into_op_error(self) -> OpError {
        OpError::named(self.name, self.message).with_properties(self.properties)
    }
}

impl JsErrorClass for JsErrorBox {
    fn class(&self) -> Cow<'static, str> {
        Cow::Owned(self.name.clone())
    }

    fn message(&self) -> Cow<'static, str> {
        Cow::Owned(self.message.clone())
    }

    fn additional_properties(&self) -> Vec<(String, String)> {
        self.properties.clone()
    }
}

impl fmt::Display for JsErrorBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}

impl std::error::Error for JsErrorBox {}
