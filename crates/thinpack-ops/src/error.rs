//! Portable JavaScript-shaped op errors.

use std::borrow::Cow;
use std::fmt;

use thinpack_engine::JsError;

use crate::convert::IntoOpError;

/// Portable JavaScript error-class description for capability error types.
///
/// The default [`class`](Self::class) is `"Error"`, the default [`message`](Self::message)
/// is [`Display`](fmt::Display), and [`additional_properties`](Self::additional_properties)
/// is empty. The methods are intentionally named without the `get_` prefix; implementors
/// with an inherent `message` method should call these through the trait (for example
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
pub struct JsErrorBox(JsError);

impl JsErrorBox {
    /// Creates an error with an explicit JavaScript error name and message.
    #[must_use]
    pub fn new(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self(JsError::new(name, message))
    }

    /// Creates an error with the generic `Error` name.
    #[must_use]
    pub fn generic(message: impl Into<String>) -> Self {
        Self(JsError::generic(message))
    }

    /// Creates a generic `Error` encoding a `code\0detail` wire payload.
    #[must_use]
    pub fn coded(code: impl fmt::Display, detail: impl fmt::Display) -> Self {
        Self::generic(format!("{code}\0{detail}"))
    }

    /// Creates an error with the `TypeError` name.
    #[must_use]
    pub fn type_error(message: impl Into<String>) -> Self {
        Self(JsError::type_error(message))
    }

    /// Creates an error with the `RangeError` name.
    #[must_use]
    pub fn range_error(message: impl Into<String>) -> Self {
        Self(JsError::range_error(message))
    }

    /// Creates an error from any owned [`JsErrorClass`] implementation.
    #[must_use]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "owned from_err matches map_err usability at call sites"
    )]
    pub fn from_err<E: JsErrorClass>(error: E) -> Self {
        Self(
            JsError::new(error.class().into_owned(), error.message().into_owned())
                .with_properties(error.additional_properties()),
        )
    }

    /// Adds a string-valued property assigned on the JavaScript error object.
    #[must_use]
    pub fn with_property(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.0 = self.0.with_property(name, value);
        self
    }

    /// Adds multiple string-valued properties assigned on the JavaScript error object.
    #[must_use]
    pub fn with_properties(
        mut self,
        properties: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        self.0 = self.0.with_properties(properties);
        self
    }

    /// Looks up the last value assigned to `name`, if present.
    #[must_use]
    pub fn property(&self, name: &str) -> Option<&str> {
        self.0.property(name)
    }

    /// Returns the JavaScript error constructor or class name.
    #[must_use]
    pub const fn get_class(&self) -> &str {
        self.0.name.as_str()
    }

    /// Returns the JavaScript error message without the class prefix.
    #[must_use]
    pub const fn get_message(&self) -> &str {
        self.0.message.as_str()
    }

    /// Consumes this error and returns the underlying [`JsError`].
    #[must_use]
    pub fn into_op_error(self) -> JsError {
        self.0
    }
}

impl From<JsError> for JsErrorBox {
    fn from(error: JsError) -> Self {
        Self(error)
    }
}

impl IntoOpError for JsErrorBox {
    fn into_op_error(self) -> JsError {
        self.0
    }
}

impl JsErrorClass for JsErrorBox {
    fn class(&self) -> Cow<'static, str> {
        Cow::Owned(self.0.name.clone())
    }

    fn message(&self) -> Cow<'static, str> {
        Cow::Owned(self.0.message.clone())
    }

    fn additional_properties(&self) -> Vec<(String, String)> {
        self.0.properties.clone()
    }
}

impl fmt::Display for JsErrorBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for JsErrorBox {}

#[cfg(test)]
mod tests {
    use super::JsErrorBox;

    #[test]
    fn coded_and_accessors_wrap_js_error() {
        let error = JsErrorBox::coded("ENOENT", "missing file").with_property("code", "ENOENT");
        assert_eq!(error.get_class(), "Error");
        assert_eq!(error.get_message(), "ENOENT\0missing file");
        assert_eq!(error.property("code"), Some("ENOENT"));
        let range = JsErrorBox::range_error("out of bounds");
        assert_eq!(range.get_class(), "RangeError");
        assert_eq!(range.get_message(), "out of bounds");
        let js_error = error.into_op_error();
        assert_eq!(js_error.name, "Error");
        assert_eq!(js_error.message, "ENOENT\0missing file");
        assert_eq!(js_error.code.as_deref(), Some("ENOENT"));
    }
}
