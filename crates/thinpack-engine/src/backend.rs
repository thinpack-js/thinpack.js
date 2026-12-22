use std::rc::Rc;
use std::time::Instant;

use crate::dispatch::InstalledOp;
use crate::error::{EngineError, ExceptionInfo};
use crate::host::HostCallbacks;
use crate::loader::ModuleLoader;
use crate::module::{ModuleId, ModuleStatus};
use crate::source::SourceError;
use crate::value::{OpError, OpId, OpValue, PromiseId};

/// Operation-centric seam between [`crate::RuntimeCore`] and a JavaScript engine.
///
/// Backends satisfy `crates/thinpack-engine-contract` without a public `Deno` global:
/// ops live under hidden `__thinpack.ops`; async/lazy ops return Promises linked to
/// [`PromiseId`] with hidden cancel/ref/unref helpers (`false` for unknown/non-promise/
/// settled arguments, cancel drops the future and queues `AbortError`, ref/unref control
/// liveness); Node timers/intervals/immediates, clears and handle refs exist, unrefed
/// handles do not hold the loop open, and callback exceptions remove the failed handle.
pub trait EngineBackend {
    /// Engine-side runtime state owned by [`crate::RuntimeCore`].
    type Runtime;

    /// Engine failure surfaced by the core.
    type Error: EngineError;

    /// Creates the engine runtime state.
    /// # Errors
    /// Returns [`Self::Error`] when the backend cannot create its runtime state.
    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error>;

    /// Returns the backend host callback interface for `runtime`, when supported.
    ///
    /// The core installs the returned handle on its [`crate::OpState`] so capability
    /// ops can synchronously invoke registered JavaScript callbacks while the runtime
    /// is alive.
    fn host(&self, _runtime: &Self::Runtime) -> Option<Rc<dyn HostCallbacks>> {
        None
    }

    /// Atomically installs a batch of registered ops.
    /// Exposes each binding under hidden `__thinpack.ops`, invokes it on JS calls, and
    /// delivers eager settlements through the core after the call; installation is
    /// all-or-nothing with rollback and failed batches consume no ids.
    /// # Errors
    /// Returns [`Self::Error`] when the backend rejects the batch.
    fn install_ops(
        &mut self,
        runtime: &mut Self::Runtime,
        bindings: &[InstalledOp],
    ) -> Result<(), Self::Error>;

    /// Compiles and evaluates a script, returning its engine-neutral result.
    /// # Errors
    /// Returns [`Self::Error`] when evaluation fails.
    fn eval_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<OpValue, Self::Error>;

    /// Evaluates a script for its side effects, discarding its completion value.
    /// # Errors
    /// Returns [`Self::Error`] when evaluation fails.
    fn execute_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<(), Self::Error> {
        self.eval_script(runtime, source).map(|_| ())
    }

    /// Compiles and evaluates a script attributed to `name` for stack traces and
    /// debugger filenames.
    ///
    /// Backends that cannot attach source names fall back to [`Self::eval_script`].
    /// # Errors
    /// Returns [`Self::Error`] when evaluation fails.
    fn eval_script_named(
        &mut self,
        runtime: &mut Self::Runtime,
        _name: &str,
        source: &str,
    ) -> Result<OpValue, Self::Error> {
        self.eval_script(runtime, source)
    }

    /// Evaluates a named script for its side effects, discarding its completion value.
    /// # Errors
    /// Returns [`Self::Error`] when evaluation fails.
    fn execute_script_named(
        &mut self,
        runtime: &mut Self::Runtime,
        name: &str,
        source: &str,
    ) -> Result<(), Self::Error> {
        self.eval_script_named(runtime, name, source).map(|_| ())
    }

    /// Resolves, loads and compiles a module without evaluating it.
    ///
    /// Used by warm-cache compilation. Backends may validate only the entry module's
    /// source and leave static dependencies to load during evaluation; backends
    /// without a compile step return `Ok(())`.
    /// # Errors
    /// Returns [`Self::Error`] when resolution, loading or compilation fails.
    fn precompile_module(
        &mut self,
        _runtime: &mut Self::Runtime,
        _specifier: &str,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Registers a module source without evaluating, once before
    /// [`evaluate_module`](Self::evaluate_module).
    /// # Errors
    /// Returns [`Self::Error`] when the backend cannot register the source.
    fn register_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
        source: &str,
    ) -> Result<(), Self::Error>;

    /// Starts evaluating a registered module; failures report via
    /// [`module_status`](Self::module_status) as [`ModuleStatus::Rejected`], backend
    /// errors are for failures outside evaluation, and rejected promises must be handled.
    /// # Errors
    /// Returns [`Self::Error`] for engine failures outside module evaluation.
    fn evaluate_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<(), Self::Error>;

    /// Returns the current evaluation status of a registered module.
    /// # Errors
    /// Returns [`Self::Error`] when the backend cannot query the status.
    fn module_status(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<ModuleStatus, Self::Error>;

    /// Installs the synchronous host module resolver/loader used for specifiers
    /// absent from the in-memory registered module store.
    ///
    /// Registered sources always take precedence. Install the loader before
    /// evaluating modules; replacing it affects later resolutions and loads without
    /// clearing already registered or loaded sources.
    /// # Errors
    /// Returns [`Self::Error`] when the backend rejects the loader.
    fn set_module_loader(
        &mut self,
        runtime: &mut Self::Runtime,
        loader: Rc<dyn ModuleLoader>,
    ) -> Result<(), Self::Error>;

    /// Marks `specifier` as the main entry module reported by `import.meta.main`.
    ///
    /// Backends that populate `import.meta.main` set it to `true` only for this
    /// module and `false` for every other module. Call this before the entry module
    /// is declared, since metadata is populated when a module is compiled. Backends
    /// without `import.meta` metadata ignore the marker.
    /// # Errors
    /// Returns [`Self::Error`] when the backend rejects the marker.
    fn set_main_module(
        &mut self,
        _runtime: &mut Self::Runtime,
        _specifier: &str,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Delivers a settled value to a pending promise resolver.
    /// # Errors
    /// Returns [`Self::Error`] when the resolver cannot be delivered.
    fn resolve_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        value: OpValue,
    ) -> Result<(), Self::Error>;

    /// Delivers an error to a pending promise rejector.
    /// # Errors
    /// Returns [`Self::Error`] when the rejector cannot be delivered.
    fn reject_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        error: OpError,
    ) -> Result<(), Self::Error>;

    /// Runs all currently queued jobs/microtasks and returns how many ran.
    /// # Errors
    /// Returns [`Self::Error`] when a queued job throws an engine failure.
    fn drain_jobs(&mut self, runtime: &mut Self::Runtime) -> Result<usize, Self::Error>;

    /// Returns the earliest active timer deadline, including repeating timers.
    /// # Errors
    /// Returns [`Self::Error`] when the backend cannot inspect its timers.
    fn next_timer_deadline(
        &mut self,
        _runtime: &mut Self::Runtime,
    ) -> Result<Option<Instant>, Self::Error> {
        Ok(None)
    }

    /// Returns whether a refed timer or immediate holds the event loop open.
    /// # Errors
    /// Returns [`Self::Error`] when the backend cannot inspect its handles.
    fn has_refed_timers_or_immediates(
        &mut self,
        _runtime: &mut Self::Runtime,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// Runs at most one timer callback due at or before `now`, removing one-shot timers
    /// and rescheduling repeating ones before execution; returns whether one ran.
    /// # Errors
    /// Returns [`Self::Error`] when callback execution fails.
    fn run_due_timer(
        &mut self,
        _runtime: &mut Self::Runtime,
        _now: Instant,
    ) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// Runs at most one queued immediate callback in FIFO order, returning whether one ran.
    /// # Errors
    /// Returns [`Self::Error`] when callback execution fails.
    fn run_immediate(&mut self, _runtime: &mut Self::Runtime) -> Result<bool, Self::Error> {
        Ok(false)
    }

    /// Returns unhandled promise rejections in report order without clearing them.
    /// # Errors
    /// Returns [`Self::Error`] when the backend cannot snapshot rejections.
    fn unhandled_rejections(
        &mut self,
        _runtime: &mut Self::Runtime,
    ) -> Result<Vec<ExceptionInfo>, Self::Error> {
        Ok(Vec::new())
    }
}

/// Runtime-core operation failure or backend error.
#[derive(Debug, thiserror::Error)]
pub enum CoreError<E> {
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
    Backend(#[source] E),
}

impl<E: EngineError> CoreError<E> {
    /// Returns the structured JavaScript exception carried by a backend error, if any.
    #[must_use]
    pub fn exception(&self) -> Option<&ExceptionInfo> {
        match self {
            Self::Backend(error) => error.exception(),
            _ => None,
        }
    }
}
