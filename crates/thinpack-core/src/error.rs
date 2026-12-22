use std::error::Error as StdError;
use std::fmt;

use thinpack_engine::{CoreError, JsError, RQuickJsError, SourceError};

#[derive(Debug)]
pub struct Error(Box<dyn StdError + Send + Sync>);

impl Error {
    pub fn new(error: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self(error.into())
    }

    pub(crate) fn js_exception(exception: JsError) -> Self {
        Self::from(CoreError::Backend(RQuickJsError::JsException(exception)))
    }

    fn exception(&self) -> Option<&JsError> {
        if let Some(error) = self.0.downcast_ref::<CoreError>() {
            return error.exception();
        }
        if let Some(error) = self.0.downcast_ref::<RQuickJsError>() {
            return error.exception();
        }
        None
    }

    /// The JavaScript error's `code` property, when the failure came from one.
    #[must_use]
    pub fn code(&self) -> Option<String> {
        self.exception().and_then(exception_code)
    }

    /// The JavaScript error's constructor name, when the failure came from one.
    #[must_use]
    pub fn name(&self) -> Option<String> {
        self.exception().map(|exception| exception.name.clone())
    }
}

fn exception_code(exception: &JsError) -> Option<String> {
    exception
        .code
        .clone()
        .or_else(|| exception.property("code").map(str::to_owned))
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(exception) = self.exception() {
            return fmt::Display::fmt(exception, formatter);
        }
        fmt::Display::fmt(&self.0, formatter)
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0.source()
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::new(error)
    }
}

impl From<SourceError> for Error {
    fn from(error: SourceError) -> Self {
        Self::new(error)
    }
}

impl From<CoreError> for Error {
    fn from(error: CoreError) -> Self {
        Self::new(error)
    }
}

impl From<RQuickJsError> for Error {
    fn from(error: RQuickJsError) -> Self {
        Self::new(error)
    }
}

#[cfg(test)]
mod tests {
    use thinpack_engine::{CoreError, JsError, RQuickJsError};

    use super::Error;

    #[test]
    fn js_exception_with_code_reports_code_and_preserves_display() {
        let exception = JsError::generic("Cannot find module '/app/missing.mjs'")
            .with_code("ERR_MODULE_NOT_FOUND");
        let error = Error::from(CoreError::Backend(RQuickJsError::JsException(exception)));
        assert_eq!(error.code().as_deref(), Some("ERR_MODULE_NOT_FOUND"));
        assert_eq!(
            error.to_string(),
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find module '/app/missing.mjs'"
        );
    }

    #[test]
    fn js_exception_with_code_and_stack_keeps_both() {
        let exception = JsError::generic("Cannot find module '/app/missing.mjs'")
            .with_code("ERR_MODULE_NOT_FOUND")
            .with_stack("at main.js:1:1");
        let error = Error::from(CoreError::Backend(RQuickJsError::JsException(exception)));
        assert_eq!(error.code().as_deref(), Some("ERR_MODULE_NOT_FOUND"));
        assert_eq!(
            error.to_string(),
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find module '/app/missing.mjs'\nat main.js:1:1"
        );
    }

    #[test]
    fn js_exception_without_code_keeps_stack() {
        let exception = JsError::range_error("boom").with_stack("at main.js:1:1");
        let error = Error::from(CoreError::Backend(RQuickJsError::JsException(exception)));
        assert_eq!(error.code(), None);
        assert_eq!(error.to_string(), "RangeError: boom\nat main.js:1:1");
    }
}
