use std::cell::{Ref, RefCell, RefMut};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Instant;

use crate::backend::{CoreError, EngineBackend};
use crate::dispatch::{DispatchError, InstalledOp, OpDispatcher};
use crate::error::ExceptionInfo;
use crate::extension::{Extension, OpDecl};
use crate::module::{ModuleId, ModuleRegistry, ModuleStatus, Registration};
use crate::op_state::OpState;
use crate::state::{CoreState, NextSettledOp, SettledOp};
use crate::value::{OpError, OpId, OpValue, PromiseId};

/// Result of invoking an op from the engine-facing binding.
#[derive(Debug, Clone, PartialEq)]
pub enum OpOutcome {
    /// Synchronous result delivered directly to the caller.
    Value(OpValue),
    /// Promise allocated for an async/lazy op; settled on the driver.
    Promise(PromiseId),
}

/// One event-loop turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// Jobs ran, a timer/immediate callback ran, or an op completed; the loop should
    /// keep turning.
    Work,
    /// No refed promises, timers or immediates remain and no jobs ran.
    Idle,
    /// The host requested exit with this code.
    Exit(i32),
}

/// Final outcome of [`RuntimeCore::run_until_idle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopExit {
    /// No refed promises, timers or immediates remain and jobs are drained.
    Idle,
    /// The host requested exit with this code.
    Exit(i32),
}

/// Engine-neutral runtime state around an [`EngineBackend`].
///
/// The core owns the backend runtime state, the registered extension ops, pending
/// op futures and pending promise ref state. Async turns are driven by the host's
/// Tokio runtime; op futures and timer deadlines may use Tokio timers or scheduling,
/// while the backend owns the engine-facing timer/immediate callbacks and handles.
pub struct RuntimeCore<B: EngineBackend> {
    backend: B,
    runtime: B::Runtime,
    state: Rc<RefCell<CoreState>>,
    modules: ModuleRegistry,
    exit_code: Option<i32>,
}

impl<B: EngineBackend + std::fmt::Debug> std::fmt::Debug for RuntimeCore<B>
where
    B::Runtime: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeCore")
            .field("backend", &self.backend)
            .field("runtime", &self.runtime)
            .field("modules", &self.modules)
            .field("exit_code", &self.exit_code)
            .finish_non_exhaustive()
    }
}

impl<B: EngineBackend> RuntimeCore<B> {
    /// Creates the backend runtime state and an empty core.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Backend`] when the backend cannot create its runtime state.
    pub fn new(mut backend: B) -> Result<Self, CoreError<B::Error>> {
        let state = Rc::new(RefCell::new(CoreState::new()));
        let runtime = backend.create_runtime().map_err(CoreError::Backend)?;
        Ok(Self {
            backend,
            runtime,
            state,
            modules: ModuleRegistry::new(),
            exit_code: None,
        })
    }

    /// Returns the backend runtime state for host inspection.
    #[must_use]
    pub const fn runtime(&self) -> &B::Runtime {
        &self.runtime
    }

    /// Returns the backend runtime state mutably for host setup.
    #[must_use]
    pub const fn runtime_mut(&mut self) -> &mut B::Runtime {
        &mut self.runtime
    }

    /// Returns a shared borrow of the core-owned op state for host inspection.
    ///
    /// The returned guard borrows the shared core state. Hosts must not invoke ops or
    /// run event-loop turns while the guard is alive; drop it first.
    #[must_use]
    pub fn op_state(&self) -> Ref<'_, OpState> {
        Ref::map(self.state.borrow(), |state| &state.op_state)
    }

    /// Returns a mutable borrow of the core-owned op state for host setup.
    ///
    /// The returned guard borrows the shared core state. Hosts must not invoke ops or
    /// run event-loop turns while the guard is alive; drop it first.
    #[must_use]
    pub fn op_state_mut(&mut self) -> RefMut<'_, OpState> {
        RefMut::map(self.state.borrow_mut(), |state| &mut state.op_state)
    }

    /// Registers all ops from an extension atomically.
    ///
    /// Duplicate names against existing registrations or within the extension are
    /// rejected before any state changes. The backend receives the whole batch through
    /// [`EngineBackend::install_ops`] and must install all ops or none of them.
    /// Metadata and registry entries are committed only after backend installation
    /// succeeds, so a backend failure leaves previous ops intact and makes the failed
    /// extension's names and ids unavailable for lookup or dispatch. Ids from a failed
    /// batch are not consumed.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::DuplicateOp`] before calling the backend, or [`CoreError::Backend`] when the backend rejects the batch.
    ///
    /// # Panics
    ///
    /// Panics if the op registry exceeds `u32::MAX` entries.
    pub fn register_extension(&mut self, extension: Extension) -> Result<(), CoreError<B::Error>> {
        let ops = extension.into_ops();
        if ops.is_empty() {
            return Ok(());
        }
        let first_id = {
            let state = self.state.borrow();
            let mut seen = HashSet::with_capacity(ops.len());
            for op in &ops {
                if state.op_ids.contains_key(op.name()) || !seen.insert(op.name()) {
                    return Err(CoreError::DuplicateOp(op.name()));
                }
            }
            u32::try_from(state.ops.len()).expect("op registry exceeded u32 ids")
        };

        let dispatcher = OpDispatcher::new(Rc::clone(&self.state));
        let mut bindings = Vec::with_capacity(ops.len());
        for (offset, decl) in ops.iter().enumerate() {
            let offset = u32::try_from(offset).expect("extension contains too many ops");
            let raw_id = first_id
                .checked_add(offset)
                .expect("op registry exceeded u32 ids");
            bindings.push(InstalledOp::new(OpId(raw_id), decl, dispatcher.clone()));
        }

        self.backend
            .install_ops(&mut self.runtime, &bindings)
            .map_err(CoreError::Backend)?;

        let mut state = self.state.borrow_mut();
        for (offset, decl) in ops.into_iter().enumerate() {
            let raw_id = first_id + u32::try_from(offset).expect("extension contains too many ops");
            state.op_ids.insert(decl.name(), OpId(raw_id));
            state.ops.push(decl);
        }
        Ok(())
    }

    /// Looks up a registered op by name.
    #[must_use]
    pub fn op_id(&self, name: &str) -> Option<OpId> {
        self.state.borrow().op_ids.get(name).copied()
    }

    /// Looks up registered op metadata by id.
    #[must_use]
    pub fn op_decl(&self, id: OpId) -> Option<OpDecl> {
        let index = usize::try_from(id.0).ok()?;
        self.state.borrow().ops.get(index).copied()
    }

    /// Invokes a registered op with engine-neutral arguments.
    ///
    /// Promises created by this host invocation retain their settlement for
    /// [`take_promise_result`](Self::take_promise_result); promises created while
    /// JavaScript invokes an installed op do not.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::UnknownOp`] for an unregistered op id, or [`CoreError::Backend`] when settlement delivery fails.
    pub fn invoke(
        &mut self,
        op_id: OpId,
        args: Vec<OpValue>,
    ) -> Result<OpOutcome, CoreError<B::Error>> {
        let dispatcher = OpDispatcher::new(Rc::clone(&self.state));
        let outcome = dispatcher
            .invoke_from_host(op_id, args)
            .map_err(DispatchError::into_core)?;
        self.flush_settlements()?;
        Ok(outcome)
    }

    /// Takes the settled result of a host-invoked promise, if one is available.
    ///
    /// The result is one-shot: a successful call removes it from the core. `None` is
    /// returned while the promise is still pending, when it was not created through
    /// [`invoke`](Self::invoke), or after the result was already taken. Results for
    /// host-invoked promises that are never taken remain stored until the core is
    /// dropped.
    #[must_use]
    pub fn take_promise_result(&mut self, promise: PromiseId) -> Option<Result<OpValue, OpError>> {
        self.state.borrow_mut().host_results.remove(&promise)
    }

    /// Cancels a pending async or lazy op promise.
    ///
    /// The driver future is removed and dropped immediately, the pending ref state is
    /// cleared, and `AbortError` is queued for delivery through the backend's
    /// [`reject_promise`](EngineBackend::reject_promise) path before this call returns.
    /// If the promise was created by [`invoke`](Self::invoke), its host-visible result
    /// is `Err(AbortError)`; JavaScript-created promises reject through their stub.
    /// Unknown or already-settled promise ids return [`CoreError::UnknownPromise`].
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::UnknownPromise`] when the promise is unknown or already settled, or [`CoreError::Backend`] when settlement delivery fails.
    pub fn cancel_promise(&mut self, promise: PromiseId) -> Result<(), CoreError<B::Error>> {
        let canceled = self.state.borrow_mut().cancel_promise(promise);
        if !canceled {
            return Err(CoreError::UnknownPromise(promise));
        }
        self.flush_settlements()
    }

    /// Evaluates a script through the backend.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Backend`] when script evaluation or settlement delivery fails.
    pub fn evaluate(&mut self, source: &str) -> Result<OpValue, CoreError<B::Error>> {
        let result = self
            .backend
            .eval_script(&mut self.runtime, source)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Registers an ES module source under `specifier`.
    ///
    /// Registration is idempotent for identical source and returns the existing
    /// [`ModuleId`]. Registering a different source under an already-used specifier
    /// fails with [`CoreError::ConflictingModuleSource`] and leaves the original
    /// registration intact. The module is not compiled or evaluated until
    /// [`evaluate_module`](Self::evaluate_module) is called.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::ConflictingModuleSource`] for a conflicting source, or [`CoreError::Backend`] when backend registration fails.
    pub fn register_module(
        &mut self,
        specifier: &str,
        source: &str,
    ) -> Result<ModuleId, CoreError<B::Error>> {
        let id = match self.modules.check_registration(specifier, source) {
            Registration::Existing(id) => return Ok(id),
            Registration::Conflicting => {
                return Err(CoreError::ConflictingModuleSource(specifier.to_owned()));
            }
            Registration::New(id) => id,
        };
        self.backend
            .register_module(&mut self.runtime, specifier, source)
            .map_err(CoreError::Backend)?;
        self.modules
            .insert(id, specifier.to_owned(), source.to_owned());
        Ok(id)
    }

    /// Starts evaluating a registered module and returns its cached [`ModuleId`].
    ///
    /// The first call asks the backend to evaluate the module. Repeated calls for the
    /// same specifier return the cached id without invoking the backend again, so
    /// module side effects execute at most once. Module compilation, linking and
    /// evaluation failures are surfaced through [`module_status`](Self::module_status)
    /// rather than as core errors; asynchronous evaluation, including top-level await,
    /// settles as the event loop delivers op results and drains jobs.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::UnknownModuleSpecifier`] for an unregistered specifier, or [`CoreError::Backend`] when backend evaluation fails.
    pub fn evaluate_module(&mut self, specifier: &str) -> Result<ModuleId, CoreError<B::Error>> {
        let (id, started) = self
            .modules
            .evaluation(specifier)
            .ok_or_else(|| CoreError::UnknownModuleSpecifier(specifier.to_owned()))?;
        if started {
            return Ok(id);
        }
        let result = self
            .backend
            .evaluate_module(&mut self.runtime, specifier)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)?;
        self.modules.mark_evaluation_started(id);
        Ok(id)
    }

    /// Returns the backend's current evaluation status for a registered module.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::UnknownModule`] for an unknown module id, or [`CoreError::Backend`] when the backend query fails.
    pub fn module_status(&mut self, id: ModuleId) -> Result<ModuleStatus, CoreError<B::Error>> {
        let specifier = self
            .modules
            .specifier(id)
            .ok_or(CoreError::UnknownModule(id))?
            .to_owned();
        self.backend
            .module_status(&mut self.runtime, &specifier)
            .map_err(CoreError::Backend)
    }

    /// Keeps a pending op promise refed, so it holds the loop open.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::UnknownPromise`] when the promise is unknown or settled.
    pub fn ref_promise(&mut self, promise: PromiseId) -> Result<(), CoreError<B::Error>> {
        self.set_promise_refed(promise, true)
    }

    /// Drops the loop-keeping ref on a pending op promise.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::UnknownPromise`] when the promise is unknown or settled.
    pub fn unref_promise(&mut self, promise: PromiseId) -> Result<(), CoreError<B::Error>> {
        self.set_promise_refed(promise, false)
    }

    /// Requests that the event loop terminate with `code`.
    pub const fn request_exit(&mut self, code: i32) {
        self.exit_code = Some(code);
    }

    /// Returns a snapshot of currently unhandled backend promise rejections.
    ///
    /// The snapshot does not clear the backend's rejection tracking; entries disappear
    /// when the promise is later marked handled.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Backend`] when the backend cannot snapshot rejections.
    pub fn unhandled_rejections(&mut self) -> Result<Vec<ExceptionInfo>, CoreError<B::Error>> {
        self.backend
            .unhandled_rejections(&mut self.runtime)
            .map_err(CoreError::Backend)
    }

    /// Runs one event-loop turn.
    ///
    /// Jobs/microtasks are drained first. While any refed promise, timer or immediate
    /// keeps the loop alive, the turn runs at most one due timer or queued immediate
    /// callback and drains jobs after it. If no callback is ready, it waits for either
    /// a refed pending op to settle or the next timer deadline. When only unrefed
    /// handles remain, the turn reports [`Turn::Idle`] without running them.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Backend`] when the backend fails during a turn.
    pub async fn turn(&mut self) -> Result<Turn, CoreError<B::Error>> {
        if let Some(code) = self.exit_code {
            return Ok(Turn::Exit(code));
        }

        let mut worked = self.drain_jobs()? > 0;

        loop {
            let active_promises = self.has_refed_promise();
            let active_timers = self
                .backend
                .has_refed_timers_or_immediates(&mut self.runtime)
                .map_err(CoreError::Backend)?;
            if !active_promises && !active_timers {
                return Ok(if worked { Turn::Work } else { Turn::Idle });
            }

            let timer_call = self
                .backend
                .run_due_timer(&mut self.runtime, Instant::now())
                .map_err(CoreError::Backend);
            if self.finish_backend_call(timer_call)? {
                self.drain_jobs()?;
                return Ok(Turn::Work);
            }

            let immediate_call = self
                .backend
                .run_immediate(&mut self.runtime)
                .map_err(CoreError::Backend);
            if self.finish_backend_call(immediate_call)? {
                self.drain_jobs()?;
                return Ok(Turn::Work);
            }

            let deadline = self
                .backend
                .next_timer_deadline(&mut self.runtime)
                .map_err(CoreError::Backend)?;
            let wait = WaitForEvent {
                next_op: active_promises.then(|| NextSettledOp {
                    state: Rc::clone(&self.state),
                }),
                timer: deadline.map(|deadline| {
                    Box::pin(tokio::time::sleep_until(tokio::time::Instant::from(
                        deadline,
                    )))
                }),
            };
            match wait.await {
                LoopWait::Settled(settled) => {
                    self.state.borrow_mut().queue_settlement(settled);
                    self.flush_settlements()?;
                    self.drain_jobs()?;
                    return Ok(Turn::Work);
                }
                LoopWait::Timer => {
                    worked = true;
                }
                LoopWait::NoWork => {
                    return Ok(if worked { Turn::Work } else { Turn::Idle });
                }
            }
        }
    }

    /// Turns the event loop until it is idle or an exit was requested.
    ///
    /// # Errors
    ///
    /// Returns [`CoreError::Backend`] when the backend fails during a turn.
    pub async fn run_until_idle(&mut self) -> Result<LoopExit, CoreError<B::Error>> {
        loop {
            match self.turn().await? {
                Turn::Work => tokio::task::yield_now().await,
                Turn::Idle => return Ok(LoopExit::Idle),
                Turn::Exit(code) => return Ok(LoopExit::Exit(code)),
            }
        }
    }

    fn flush_settlements(&mut self) -> Result<(), CoreError<B::Error>> {
        loop {
            let next = self.state.borrow_mut().take_queued_settlement();
            let Some(SettledOp { promise_id, value }) = next else {
                break;
            };
            let delivery = match value {
                OpValue::Error(error) => {
                    self.backend
                        .reject_promise(&mut self.runtime, promise_id, error)
                }
                value => self
                    .backend
                    .resolve_promise(&mut self.runtime, promise_id, value),
            };
            delivery.map_err(CoreError::Backend)?;
        }
        Ok(())
    }

    fn finish_backend_call<T>(
        &mut self,
        result: Result<T, CoreError<B::Error>>,
    ) -> Result<T, CoreError<B::Error>> {
        let flushed = self.flush_settlements();
        match result {
            Ok(value) => {
                flushed?;
                Ok(value)
            }
            Err(error) => Err(error),
        }
    }

    fn drain_jobs(&mut self) -> Result<usize, CoreError<B::Error>> {
        let result = self
            .backend
            .drain_jobs(&mut self.runtime)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    fn has_refed_promise(&self) -> bool {
        self.state.borrow().has_refed_promise()
    }

    fn set_promise_refed(
        &self,
        promise: PromiseId,
        refed: bool,
    ) -> Result<(), CoreError<B::Error>> {
        if self.state.borrow_mut().set_promise_refed(promise, refed) {
            Ok(())
        } else {
            Err(CoreError::UnknownPromise(promise))
        }
    }
}

enum LoopWait {
    Settled(SettledOp),
    Timer,
    NoWork,
}

/// Waits for the next pending op settlement or timer deadline without holding any
/// state borrow across the await.
struct WaitForEvent {
    next_op: Option<NextSettledOp>,
    timer: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Future for WaitForEvent {
    type Output = LoopWait;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<LoopWait> {
        let this = self.get_mut();
        if let Some(mut next_op) = this.next_op.take() {
            match Pin::new(&mut next_op).poll(cx) {
                Poll::Ready(Some(settled)) => return Poll::Ready(LoopWait::Settled(settled)),
                Poll::Ready(None) => {}
                Poll::Pending => this.next_op = Some(next_op),
            }
        }
        if let Some(timer) = this.timer.as_mut()
            && timer.as_mut().poll(cx).is_ready()
        {
            this.timer = None;
            return Poll::Ready(LoopWait::Timer);
        }
        if this.next_op.is_none() && this.timer.is_none() {
            return Poll::Ready(LoopWait::NoWork);
        }
        Poll::Pending
    }
}
