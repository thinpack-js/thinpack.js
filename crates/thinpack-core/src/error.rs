use std::error::Error as StdError;
use std::fmt;

use thinpack_engine::{CoreError, EngineError, ExceptionInfo, SourceError};
use thinpack_engine_rquickjs::RQuickJsError;

#[derive(Debug)]
pub struct Error(Box<dyn StdError + Send + Sync>);

impl Error {
    pub fn new(error: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self(error.into())
    }

    pub(crate) fn js_exception(exception: ExceptionInfo) -> Self {
        Self::from(CoreError::Backend(RQuickJsError::JsException(exception)))
    }

    /// The JavaScript error's `code` property, when the failure came from one.
    #[must_use]
    pub fn code(&self) -> Option<String> {
        if let Some(error) = self.0.downcast_ref::<CoreError<RQuickJsError>>() {
            return error.exception().and_then(exception_code);
        }
        if let Some(error) = self.0.downcast_ref::<RQuickJsError>() {
            return error.exception().and_then(exception_code);
        }
        None
    }
}

fn exception_code(exception: &ExceptionInfo) -> Option<String> {
    exception
        .property("code")
        .map(str::to_owned)
        .or_else(|| exception.code.clone())
}

fn write_exception(formatter: &mut fmt::Formatter<'_>, exception: &ExceptionInfo) -> fmt::Result {
    if let Some(code) = exception.property("code") {
        return write!(
            formatter,
            "{} [{code}]: {}",
            exception.name, exception.message
        );
    }
    write!(formatter, "{}: {}", exception.name, exception.message)?;
    if let Some(stack) = &exception.stack {
        write!(formatter, "\n{stack}")?;
    }
    Ok(())
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(error) = self.0.downcast_ref::<CoreError<RQuickJsError>>()
            && let Some(exception) = error.exception()
        {
            return write_exception(formatter, exception);
        }
        if let Some(error) = self.0.downcast_ref::<RQuickJsError>()
            && let Some(exception) = error.exception()
        {
            return write_exception(formatter, exception);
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

impl From<CoreError<RQuickJsError>> for Error {
    fn from(error: CoreError<RQuickJsError>) -> Self {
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
    use thinpack_engine::{CoreError, ExceptionInfo};
    use thinpack_engine_rquickjs::RQuickJsError;

    use super::Error;

    #[test]
    fn js_exception_with_code_reports_code_and_preserves_display() {
        let exception = ExceptionInfo::new("Error", "Cannot find module '/app/missing.mjs'", None)
            .with_code("ERR_MODULE_NOT_FOUND");
        let error = Error::from(CoreError::Backend(RQuickJsError::JsException(exception)));
        assert_eq!(error.code().as_deref(), Some("ERR_MODULE_NOT_FOUND"));
        assert_eq!(
            error.to_string(),
            "Error [ERR_MODULE_NOT_FOUND]: Cannot find module '/app/missing.mjs'"
        );
    }

    #[test]
    fn js_exception_without_code_keeps_stack() {
        let exception = ExceptionInfo::new("RangeError", "boom", Some("at main.js:1:1".to_owned()));
        let error = Error::from(CoreError::Backend(RQuickJsError::JsException(exception)));
        assert_eq!(error.code(), None);
        assert_eq!(error.to_string(), "RangeError: boom\nat main.js:1:1");
    }
}
