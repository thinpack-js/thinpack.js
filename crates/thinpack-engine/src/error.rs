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
    /// Additional string-valued own properties carried by the exception.
    ///
    /// Production engines report properties such as `code` and `url` here so loader and
    /// module errors can be reconstructed without inspecting a live JavaScript value.
    pub properties: Vec<(String, String)>,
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
            properties: Vec::new(),
        }
    }

    /// Attaches a machine-readable error code.
    #[must_use]
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        let code = code.into();
        self.code = Some(code.clone());
        set_code_property(&mut self.properties, code);
        self
    }

    /// Adds a string-valued property captured from the JavaScript exception.
    #[must_use]
    pub fn with_property(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into();
        let value = value.into();
        if name == "code" {
            self.code = Some(value.clone());
            set_code_property(&mut self.properties, value);
        } else {
            self.properties.push((name, value));
        }
        self
    }

    /// Adds multiple string-valued properties captured from the JavaScript exception.
    #[must_use]
    pub fn with_properties(
        mut self,
        properties: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        for (name, value) in properties {
            self = self.with_property(name, value);
        }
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

impl fmt::Display for ExceptionInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)?;
        if let Some(stack) = &self.stack {
            write!(f, "\n{stack}")?;
        }
        Ok(())
    }
}

/// Ensures at most one `"code"` entry exists in `properties`, updating the first in place
/// or pushing a new entry when absent.
pub(crate) fn set_code_property(properties: &mut Vec<(String, String)>, code: String) {
    let mut code = Some(code);
    properties.retain_mut(|(key, value)| {
        if key != "code" {
            return true;
        }
        code.take().is_some_and(|next| {
            *value = next;
            true
        })
    });
    if let Some(code) = code {
        properties.push(("code".to_owned(), code));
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
