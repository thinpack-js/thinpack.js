use std::fmt;

use deno_core::error::{CoreError, JsError};
use thinpack_engine::{EngineError, ExceptionInfo};

/// Failure surfaced by the legacy `deno_core` compatibility backend.
#[derive(Debug)]
pub enum LegacyError {
    /// Failure reported by the underlying `deno_core` runtime.
    Engine(CoreError),
    /// A JavaScript exception with engine-neutral structured details.
    JsException(ExceptionInfo),
    /// A JavaScript value that cannot cross the engine-neutral op boundary.
    UnsupportedValue(String),
    /// A module specifier that is not present in the registered module store.
    UnknownModule(String),
    /// Test-only injected op installation failure at the given batch index.
    #[cfg(test)]
    InstallFailure(usize),
}

impl LegacyError {
    pub(crate) fn from_js_error(error: &JsError) -> Self {
        Self::JsException(js_error_to_exception(error))
    }
}

impl fmt::Display for LegacyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine(error) => write!(formatter, "engine backend error: {error}"),
            Self::JsException(exception) => write!(formatter, "{exception}"),
            Self::UnsupportedValue(message) => write!(formatter, "{message}"),
            Self::UnknownModule(specifier) => {
                write!(formatter, "module `{specifier}` is not registered")
            }
            #[cfg(test)]
            Self::InstallFailure(index) => write!(formatter, "op installation failed at {index}"),
        }
    }
}

impl std::error::Error for LegacyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Engine(error) => Some(error),
            Self::JsException(_) | Self::UnsupportedValue(_) | Self::UnknownModule(_) => None,
            #[cfg(test)]
            Self::InstallFailure(_) => None,
        }
    }
}

impl EngineError for LegacyError {
    fn exception(&self) -> Option<&ExceptionInfo> {
        match self {
            Self::JsException(exception) => Some(exception),
            Self::Engine(_) | Self::UnsupportedValue(_) | Self::UnknownModule(_) => None,
            #[cfg(test)]
            Self::InstallFailure(_) => None,
        }
    }
}

pub(crate) fn js_error_to_exception(error: &JsError) -> ExceptionInfo {
    let name = error.name.clone().unwrap_or_else(|| "Error".to_owned());
    let message = error.message.clone().unwrap_or_else(|| {
        if error.exception_message.is_empty() {
            error.to_string()
        } else {
            error.exception_message.clone()
        }
    });
    ExceptionInfo::new(name, message, error.stack.clone())
}
