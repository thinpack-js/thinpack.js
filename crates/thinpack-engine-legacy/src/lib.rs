//! Legacy `deno_core`/`v8x` compatibility adapter for the engine-agnostic core seam.
//!
//! This crate implements [`thinpack_engine::EngineBackend`] on top of `deno_core` for
//! contract and differential tests: it installs ops under the hidden `globalThis.__thinpack`
//! namespace, maps engine-neutral values, bridges async ops, module evaluation and timers,
//! and tracks unhandled rejections without exposing a public `Deno` global.
//!
//! It intentionally does not bridge `deno_core` extensions/`#[op2]` ops, dynamic `import()`,
//! Thinpack's loader/`ModuleMap`/`CommonJS` integration, workers, shared-memory transfer,
//! or V8-only capability shapes; see `docs/engine-agnostic-core.md`.
#![deny(missing_docs)]
#![allow(
    unused_crate_dependencies,
    reason = "dev-dependencies are exercised only by the integration contract test"
)]

use std::fmt;

use deno_core::error::{CoreError, JsError};
use thinpack_engine::{EngineError, ExceptionInfo};

mod module;
mod runtime;
mod value;

#[cfg(test)]
mod tests;

pub use runtime::{LegacyBackend, LegacyRuntime};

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
        let name = error.name.clone().unwrap_or_else(|| "Error".to_owned());
        let message = error.message.clone().unwrap_or_else(|| {
            let fallback = &error.exception_message;
            if fallback.is_empty() {
                error.to_string()
            } else {
                fallback.clone()
            }
        });
        Self::JsException(ExceptionInfo::new(name, message, error.stack.clone()))
    }
}

impl fmt::Display for LegacyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine(error) => write!(formatter, "engine backend error: {error}"),
            Self::JsException(exception) => write!(formatter, "{exception}"),
            Self::UnsupportedValue(message) => formatter.write_str(message),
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
            _ => None,
        }
    }
}

impl EngineError for LegacyError {
    fn exception(&self) -> Option<&ExceptionInfo> {
        match self {
            Self::JsException(exception) => Some(exception),
            _ => None,
        }
    }
}
