use std::fmt;

use crate::dispatch::InstalledOp;
use crate::error::{EngineError, ExceptionInfo};
use crate::module::{ModuleId, ModuleStatus};
use crate::value::{OpError, OpId, OpValue, PromiseId};

/// The operation-centric boundary between the runtime core and a JavaScript engine.
///
/// Implementations own the engine-side runtime state and translate these operations
/// into engine-specific calls. No engine handle or value hierarchy appears here.
pub trait EngineBackend {
    /// Engine-side runtime state owned by [`crate::RuntimeCore`].
    type Runtime;

    /// Engine failure surfaced by the core.
    type Error: EngineError;

    /// Creates the engine runtime state.
    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error>;

    /// Installs one registered op into the engine runtime so JS can invoke it.
    ///
    /// The backend is expected to expose `binding.name()` to scripts and call
    /// `binding.invoke(args)` when JS invokes it. Dispatching through the binding only
    /// touches shared core state; eager async settlements are queued and delivered by
    /// the core through [`resolve_promise`](Self::resolve_promise) /
    /// [`reject_promise`](Self::reject_promise) after the current backend call returns.
    fn install_op(
        &mut self,
        runtime: &mut Self::Runtime,
        binding: InstalledOp,
    ) -> Result<(), Self::Error>;

    /// Compiles and evaluates a script, returning its engine-neutral result.
    fn eval_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<OpValue, Self::Error>;

    /// Registers a module source under `specifier` without evaluating it.
    ///
    /// The core calls this at most once per specifier and before
    /// [`evaluate_module`](Self::evaluate_module).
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
    fn evaluate_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<(), Self::Error>;

    /// Returns the current evaluation status of a registered module.
    fn module_status(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<ModuleStatus, Self::Error>;

    /// Delivers a settled value to a pending promise resolver.
    fn resolve_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        value: OpValue,
    ) -> Result<(), Self::Error>;

    /// Delivers an error to a pending promise rejector.
    fn reject_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        error: OpError,
    ) -> Result<(), Self::Error>;

    /// Runs all currently queued jobs/microtasks and returns how many ran.
    fn drain_jobs(&mut self, runtime: &mut Self::Runtime) -> Result<usize, Self::Error>;

    /// Returns a snapshot of currently unhandled promise rejections in report order.
    ///
    /// Snapshot calls do not clear entries; backends remove entries when the promise is
    /// later handled. Backends without rejection tracking use this default empty result.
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
    DuplicateOp(&'static str),
    UnknownOp(OpId),
    UnknownPromise(PromiseId),
    UnknownModule(ModuleId),
    UnknownModuleSpecifier(String),
    ConflictingModuleSource(String),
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
