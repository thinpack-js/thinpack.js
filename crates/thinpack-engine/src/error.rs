use std::fmt;

/// Engine-neutral description of a JavaScript exception.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExceptionInfo {
    /// Exception class or constructor name, such as `TypeError`.
    pub name: String,
    /// Exception message without the name prefix.
    pub message: String,
    /// Machine-readable `code` own property when the JS exception carries one.
    pub code: Option<String>,
    /// Engine-formatted stack trace when the engine exposes one.
    pub stack: Option<String>,
}

impl ExceptionInfo {
    /// Creates a structured exception description.
    #[must_use]
    pub fn new(name: impl Into<String>, message: impl Into<String>, stack: Option<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
            code: None,
            stack,
        }
    }

    /// Attaches a machine-readable error code.
    #[must_use]
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
}

impl fmt::Display for ExceptionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)?;
        if let Some(stack) = &self.stack {
            write!(f, "\n{stack}")?;
        }
        Ok(())
    }
}

/// Backend error contract surfaced through [`crate::CoreError`] with optional
/// [`ExceptionInfo`].
pub trait EngineError: std::error::Error + 'static {
    /// Returns the structured JavaScript exception carried by this error, if any.
    fn exception(&self) -> Option<&ExceptionInfo> {
        None
    }
}
