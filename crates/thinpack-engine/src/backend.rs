use std::fmt;
use std::time::Instant;

use crate::dispatch::InstalledOp;
use crate::error::{EngineError, ExceptionInfo};
use crate::module::{ModuleId, ModuleStatus};
use crate::value::{OpError, OpId, OpValue, PromiseId};

/// The operation-centric boundary between the runtime core and a JavaScript engine.
///
/// Implementations own the engine-side runtime state and translate these operations
/// into engine-specific calls. No engine handle or value hierarchy appears here.
///
/// # JavaScript-visible composition contract
///
/// Backends must provide this minimal JavaScript-visible surface in addition to the
/// Rust-side operations below so the shared conformance suite in
/// `crates/thinpack-engine-contract` can run unchanged across backends. Thinpack
/// targets Node.js and must not expose a public `Deno` global or Deno compatibility
/// API.
///
/// - Installed ops are callable as `globalThis.__thinpack.ops.<name>`. The
///   `globalThis.__thinpack` namespace is a hidden non-enumerable property of
///   `globalThis`; ops are registered under its `ops` object.
/// - Async and lazy ops return real JS Promises linked internally to their core
///   [`PromiseId`]. The hidden non-enumerable helpers
///   `__thinpack.cancelPromise(promise)`, `__thinpack.refPromise(promise)` and
///   `__thinpack.unrefPromise(promise)` control pending promises: cancellation drops
///   the pending driver future synchronously, returns `true` when the promise was
///   pending, and queues an `AbortError` rejection delivered by the core; ref/unref
///   update loop liveness and return whether the promise was pending. Unknown,
///   non-promise or already-settled arguments return `false`.
/// - Node-style `setTimeout`/`clearTimeout`, `setInterval`/`clearInterval` and
///   `setImmediate`/`clearImmediate` globals are available. Timer callbacks receive
///   extra arguments after the delay and immediate callbacks after the callback;
///   handles expose `ref()`, `unref()`, `hasRef()` and, for timers, `refresh()`, with
///   `ref`/`unref`/`refresh` returning the handle. Unrefed handles do not keep the
///   core loop alive, and callback exceptions surface through the backend error path
///   while the failed handle is removed.
///
/// The shared suite asserts only this contract and the engine-neutral
/// [`crate::RuntimeCore`] behavior; engine-specific stack text, unsupported-value
/// conversion details and backend failure injection stay in backend-specific tests.
pub trait EngineBackend {
    /// Engine-side runtime state owned by [`crate::RuntimeCore`].
    type Runtime;

    /// Engine failure surfaced by the core.
    type Error: EngineError;

    /// Creates the engine runtime state.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the backend cannot create its runtime state.
    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error>;

    /// Atomically installs a batch of registered ops into the engine runtime.
    ///
    /// The backend is expected to expose each `binding.name()` under the hidden
    /// non-enumerable `globalThis.__thinpack.ops` namespace described by the trait-level
    /// JavaScript-visible contract, and call `binding.invoke(args)` when JS invokes it.
    /// Dispatching through a binding only
    /// touches shared core state; eager async settlements are queued and delivered by
    /// the core through [`resolve_promise`](Self::resolve_promise) /
    /// [`reject_promise`](Self::reject_promise) after the current backend call returns.
    ///
    /// Installation is all-or-nothing: if this method returns `Err`, none of the
    /// bindings in the batch may become callable and every previously installed op
    /// must remain intact. Backends must prepare callbacks before mutating their JS
    /// bindings and roll back or avoid partial mutation on failure. The core commits
    /// op metadata and registry entries only after this call succeeds, so op ids from
    /// a failed batch are not consumed. Backends must not invoke bindings during
    /// installation.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the backend rejects the batch.
    fn install_ops(
        &mut self,
        runtime: &mut Self::Runtime,
        bindings: &[InstalledOp],
    ) -> Result<(), Self::Error>;

    /// Compiles and evaluates a script, returning its engine-neutral result.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when evaluation fails.
    fn eval_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<OpValue, Self::Error>;

    /// Registers a module source under `specifier` without evaluating it.
    ///
    /// The core calls this at most once per specifier and before
    /// [`evaluate_module`](Self::evaluate_module).
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the backend cannot register the source.
    fn register_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
        source: &str,
    ) -> Result<(), Self::Error>;

    /// Starts evaluating a registered module.
    ///
    /// Module compilation, linking and evaluation failures are reported through
    /// [`module_status`](Self::module_status) as [`ModuleStatus::Rejected`] when the
    /// engine can represent them as exceptions. Backend errors are reserved for
    /// engine failures outside module evaluation. Evaluation may complete
    /// asynchronously after jobs are drained or op settlements are delivered.
    /// Backends that track unhandled rejections must mark module evaluation rejection
    /// promises handled so rejected modules are reported through
    /// [`ModuleStatus::Rejected`] instead of surfacing as unhandled rejections.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] for engine failures outside module evaluation.
    fn evaluate_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<(), Self::Error>;

    /// Returns the current evaluation status of a registered module.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the backend cannot query the status.
    fn module_status(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<ModuleStatus, Self::Error>;

    /// Delivers a settled value to a pending promise resolver.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the resolver cannot be delivered.
    fn resolve_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        value: OpValue,
    ) -> Result<(), Self::Error>;

    /// Delivers an error to a pending promise rejector.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the rejector cannot be delivered.
    fn reject_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        error: OpError,
    ) -> Result<(), Self::Error>;

    /// Runs all currently queued jobs/microtasks and returns how many ran.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when a queued job throws an engine failure.
    fn drain_jobs(&mut self, runtime: &mut Self::Runtime) -> Result<usize, Self::Error>;

    /// Returns the earliest deadline among active timers, including repeating timers'
    /// next fire time.
    ///
    /// Immediates have no deadline; they are run through
    /// [`run_immediate`](Self::run_immediate). Backends without timers keep the default
    /// `None`.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the backend cannot inspect its timers.
    fn next_timer_deadline(
        &mut self,
        _runtime: &mut Self::Runtime,
    ) -> Result<Option<Instant>, Self::Error> {
        Ok(None)
    }

    /// Returns whether a refed timer or refed immediate holds the event loop open.
    ///
    /// Unrefed handles must not keep the core turning.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the backend cannot inspect its handles.
    fn has_refed_timers_or_immediates(
        &mut self,
        _runtime: &mut Self::Runtime,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// Runs at most one timer callback whose deadline is at or before `now`.
    ///
    /// One-shot timers are removed and repeating timers rescheduled before the
    /// callback runs, so callbacks observe cancellation and refresh consistently.
    /// Returns `true` when a callback ran. Callback exceptions surface through the
    /// backend error path; the core drains jobs after this call returns.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when callback execution fails.
    fn run_due_timer(
        &mut self,
        _runtime: &mut Self::Runtime,
        _now: Instant,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// Runs at most one queued immediate callback.
    ///
    /// Immediates already queued when the loop checks them run in FIFO order. Returns
    /// `true` when a callback ran. Callback exceptions surface through the backend
    /// error path; the core drains jobs after this call returns.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when callback execution fails.
    fn run_immediate(&mut self, _runtime: &mut Self::Runtime) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// Returns a snapshot of currently unhandled promise rejections in report order.
    ///
    /// Snapshot calls do not clear entries; backends remove entries when the promise is
    /// later handled. Backends without rejection tracking use this default empty result.
    ///
    /// # Errors
    ///
    /// Returns [`Self::Error`] when the backend cannot snapshot rejections.
    fn unhandled_rejections(
        &mut self,
        _runtime: &mut Self::Runtime,
    ) -> Result<Vec<ExceptionInfo>, Self::Error> {
        Ok(Vec::new())
    }
}

/// Runtime-core operation failure or backend error.
#[derive(Debug)]
pub enum CoreError<E> {
    /// An op with this name is already registered.
    DuplicateOp(&'static str),
    /// No op is registered for this id.
    UnknownOp(OpId),
    /// No pending promise exists for this id.
    UnknownPromise(PromiseId),
    /// No module is registered for this id.
    UnknownModule(ModuleId),
    /// No module is registered under this specifier.
    UnknownModuleSpecifier(String),
    /// A module is already registered under this specifier with different source.
    ConflictingModuleSource(String),
    /// The engine backend returned an error.
    Backend(E),
}

impl<E: fmt::Display> fmt::Display for CoreError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateOp(name) => write!(f, "op `{name}` is already registered"),
            Self::UnknownOp(id) => write!(f, "op {} is not registered", id.0),
            Self::UnknownPromise(id) => write!(f, "promise {} is not pending", id.0),
            Self::UnknownModule(id) => write!(f, "module {} is not registered", id.0),
            Self::UnknownModuleSpecifier(specifier) => {
                write!(f, "module `{specifier}` is not registered")
            }
            Self::ConflictingModuleSource(specifier) => {
                write!(
                    f,
                    "module `{specifier}` is already registered with a different source"
                )
            }
            Self::Backend(error) => write!(f, "engine backend error: {error}"),
        }
    }
}

impl<E: EngineError> CoreError<E> {
    /// Returns the structured JavaScript exception carried by a backend error, if any.
    #[must_use]
    pub fn exception(&self) -> Option<&ExceptionInfo> {
        match self {
            Self::Backend(error) => error.exception(),
            Self::DuplicateOp(_)
            | Self::UnknownOp(_)
            | Self::UnknownPromise(_)
            | Self::UnknownModule(_)
            | Self::UnknownModuleSpecifier(_)
            | Self::ConflictingModuleSource(_) => None,
        }
    }
}

impl<E: EngineError> std::error::Error for CoreError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Backend(error) => Some(error),
            _ => None,
        }
    }
}
