use std::fmt;

use crate::module::ModuleId;
use crate::qjs_backend::RQuickJsError;
use crate::source::SourceError;
use crate::value::{OpId, PromiseId};

/// Unified engine-neutral description of a JavaScript exception or op/module error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsError {
    /// Exception class or constructor name, such as `TypeError`.
    pub name: String,
    /// Exception message without the name prefix.
    pub message: String,
    /// Machine-readable `code` own property when the error carries one.
    pub code: Option<String>,
    /// Engine-formatted or custom stack trace when present.
    pub stack: Option<String>,
    /// Additional string-valued own properties carried by the error.
    ///
    /// Common entries are `code`, `url`, and custom `stack` values so loader, module,
    /// and op errors can be reconstructed without inspecting a live JavaScript value.
    pub properties: Vec<(String, String)>,
}

impl JsError {
    /// Creates a structured JavaScript error with an explicit name and message.
    #[must_use]
    pub fn new(name: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            message: message.into(),
            code: None,
            stack: None,
            properties: Vec::new(),
        }
    }

    /// Creates a generic `Error`.
    #[must_use]
    pub fn generic(message: impl Into<String>) -> Self {
        Self::new("Error", message)
    }

    /// Creates a `TypeError`.
    #[must_use]
    pub fn type_error(message: impl Into<String>) -> Self {
        Self::new("TypeError", message)
    }

    /// Creates a `RangeError`.
    #[must_use]
    pub fn range_error(message: impl Into<String>) -> Self {
        Self::new("RangeError", message)
    }

    /// Attaches a machine-readable error code, keeping the `"code"` property synced.
    #[must_use]
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        let code = code.into();
        self.code = Some(code.clone());
        set_code_property(&mut self.properties, code);
        self
    }

    /// Attaches a stack trace.
    #[must_use]
    pub fn with_stack(mut self, stack: impl Into<String>) -> Self {
        self.stack = Some(stack.into());
        self
    }

    /// Adds a string-valued property carried by the error.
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

    /// Adds multiple string-valued properties carried by the error.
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

impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plain_header = format_header(&self.name, None, &self.message);
        let code = self.code.as_deref().or_else(|| self.property("code"));
        let coded_header = code.map(|code| format_header(&self.name, Some(code), &self.message));
        let display_header = coded_header.as_deref().unwrap_or(&plain_header);
        f.write_str(display_header)?;
        if let Some(stack) = &self.stack {
            let body =
                strip_redundant_header(stack, display_header, &plain_header).trim_end_matches('\n');
            if !body.is_empty() {
                write!(f, "\n{body}")?;
            }
        }
        Ok(())
    }
}

fn format_header(name: &str, code: Option<&str>, message: &str) -> String {
    match (name, code, message) {
        (name, Some(code), "") => format!("{name} [{code}]"),
        (name, Some(code), message) => format!("{name} [{code}]: {message}"),
        (name, None, "") => name.to_owned(),
        ("", None, message) => message.to_owned(),
        (name, None, message) => format!("{name}: {message}"),
    }
}

fn strip_redundant_header<'a>(stack: &'a str, display_header: &str, plain_header: &str) -> &'a str {
    for header in [display_header, plain_header] {
        if header.is_empty() {
            continue;
        }
        if stack == header {
            return "";
        }
        if let Some(rest) = stack
            .strip_prefix(header)
            .and_then(|rest| rest.strip_prefix('\n'))
        {
            return rest;
        }
    }
    stack
}

impl std::error::Error for JsError {}

/// Ensures at most one `"code"` entry exists in `properties`, updating the first in place
/// or pushing a new entry when absent.
fn set_code_property(properties: &mut Vec<(String, String)>, code: String) {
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

/// Runtime-core operation failure or engine error.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// An op with this name is already registered.
    #[error("op `{0}` is already registered")]
    DuplicateOp(&'static str),
    /// No op is registered for this id.
    #[error("op {} is not registered", .0.0)]
    UnknownOp(OpId),
    /// No pending promise exists for this id.
    #[error("promise {} is not pending", .0.0)]
    UnknownPromise(PromiseId),
    /// No module is registered for this id.
    #[error("module {} is not registered", .0.0)]
    UnknownModule(ModuleId),
    /// No module is registered under this specifier.
    #[error("module `{0}` is not registered")]
    UnknownModuleSpecifier(String),
    /// A module is already registered under this specifier with different source.
    #[error("module `{0}` is already registered with a different source")]
    ConflictingModuleSource(String),
    /// An embedded extension source could not be decoded.
    #[error("cannot load extension source: {0}")]
    Source(#[source] SourceError),
    /// The engine backend returned an error.
    #[error("engine backend error: {0}")]
    Backend(#[source] RQuickJsError),
}

impl CoreError {
    /// Returns the structured JavaScript exception carried by a backend error, if any.
    #[must_use]
    pub const fn exception(&self) -> Option<&JsError> {
        match self {
            Self::Backend(error) => error.exception(),
            _ => None,
        }
    }
}
