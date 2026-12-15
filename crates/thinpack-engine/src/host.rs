use std::fmt;

use crate::error::ExceptionInfo;
use crate::value::OpValue;

/// Engine-neutral identifier for a JavaScript callback registered through the hidden
/// `__thinpack.core.registerCallback` helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CallbackId(pub u32);

/// Failure while invoking a JavaScript callback from a capability op.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostCallbackError {
    /// No live JavaScript call frame is available for re-entering the engine.
    Unavailable,
    /// The callback id is unknown or was unregistered.
    UnknownCallback(CallbackId),
    /// The callback threw a JavaScript exception.
    Exception(ExceptionInfo),
    /// The callback's return value cannot cross the engine-neutral op boundary.
    UnsupportedValue(String),
    /// A non-exception engine failure.
    Engine(String),
}

impl fmt::Display for HostCallbackError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => write!(formatter, "JavaScript callbacks are unavailable"),
            Self::UnknownCallback(id) => write!(formatter, "unknown JavaScript callback {}", id.0),
            Self::Exception(error) => write!(formatter, "{error}"),
            Self::UnsupportedValue(message) | Self::Engine(message) => {
                write!(formatter, "{message}")
            }
        }
    }
}

impl std::error::Error for HostCallbackError {}

/// Backend host interface for synchronously invoking JavaScript callbacks from ops.
///
/// `OpState::host` returns a shared handle owned by the runtime. Implementations are
/// engine-backed and only valid while the runtime is alive.
pub trait HostCallbacks {
    /// Calls the registered JavaScript callback with engine-neutral arguments and returns
    /// its engine-neutral result.
    /// # Errors
    /// Returns [`HostCallbackError`] when the callback throws or cannot be invoked.
    fn call_callback(
        &self,
        callback: CallbackId,
        args: &[OpValue],
    ) -> Result<OpValue, HostCallbackError>;

    /// Releases a registered callback so the backend can drop its strong JS reference.
    fn release_callback(&self, callback: CallbackId);
}
