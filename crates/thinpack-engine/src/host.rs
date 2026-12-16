use crate::error::ExceptionInfo;
use crate::value::OpValue;

/// Engine-neutral identifier for a JavaScript callback registered through the hidden
/// `__thinpack.core.registerCallback` helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CallbackId(pub u32);

/// Failure while invoking a JavaScript callback from a capability op.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HostCallbackError {
    /// No live JavaScript call frame is available for re-entering the engine.
    #[error("JavaScript callbacks are unavailable")]
    Unavailable,
    /// The callback id is unknown or was unregistered.
    #[error("unknown JavaScript callback {}", .0.0)]
    UnknownCallback(CallbackId),
    /// The callback threw a JavaScript exception.
    #[error("{0}")]
    Exception(ExceptionInfo),
    /// The callback's return value cannot cross the engine-neutral op boundary.
    #[error("{0}")]
    UnsupportedValue(String),
    /// A non-exception engine failure.
    #[error("{0}")]
    Engine(String),
}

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
