use std::cell::{Ref, RefCell, RefMut};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Instant;

use rustc_hash::{FxBuildHasher, FxHashSet};

use crate::backend::{CoreError, EngineBackend};
use crate::dispatch::{InstalledOp, OpDispatcher, dispatch_with_origin};
use crate::error::ExceptionInfo;
use crate::extension::{Extension, OpDecl};
use crate::loader::ModuleLoader;
use crate::module::{ModuleId, ModuleRegistry, ModuleStatus, Registration};
use crate::op_state::OpState;
use crate::state::{CoreState, SettledOp};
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
    /// Jobs ran, a callback ran, or an op completed; keep turning.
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
#[derive(Debug)]
pub struct RuntimeCore<B: EngineBackend> {
    backend: B,
    runtime: B::Runtime,
    state: Rc<RefCell<CoreState>>,
    op_state: Rc<RefCell<OpState>>,
    modules: ModuleRegistry,
    exit_code: Option<i32>,
}

impl<B: EngineBackend> RuntimeCore<B> {
    /// Creates the backend runtime state and an empty core.
    /// # Errors
    /// Returns [`CoreError::Backend`] on runtime creation failure.
    pub fn new(mut backend: B) -> Result<Self, CoreError<B::Error>> {
        let op_state = Rc::new(RefCell::new(OpState::new()));
        let state = Rc::new(RefCell::new(CoreState::new(Rc::clone(&op_state))));
        let runtime = backend.create_runtime().map_err(CoreError::Backend)?;
        if let Some(host) = backend.host(&runtime) {
            op_state.borrow_mut().set_host(host);
        }
        Ok(Self {
            backend,
            runtime,
            state,
            op_state,
            modules: ModuleRegistry::default(),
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

    /// Borrows the core op state; drop the guard before invoking ops or running turns.
    #[must_use]
    pub fn op_state(&self) -> Ref<'_, OpState> {
        self.op_state.borrow()
    }

    /// Mutably borrows the core op state; drop the guard before invoking ops or turns.
    #[must_use]
    pub fn op_state_mut(&mut self) -> RefMut<'_, OpState> {
        self.op_state.borrow_mut()
    }

    /// Registers an extension's ops and scripts atomically for op failures; duplicate op
    /// names fail before any backend call, and op ids commit only after installation.
    /// # Errors
    /// Returns [`CoreError::DuplicateOp`] for duplicates, [`CoreError::Source`] for an
    /// undecodable embedded source, or [`CoreError::Backend`] if the backend rejects ops
    /// or a startup script.
    /// # Panics
    /// Panics if the op registry exceeds `u32::MAX` entries.
    pub fn register_extension(&mut self, extension: Extension) -> Result<(), CoreError<B::Error>> {
        let Extension {
            ops,
            js_files,
            op_state_fn,
            ..
        } = extension;
        let ops = ops.into_owned();
        let first_id = if ops.is_empty() {
            None
        } else {
            let state = self.state.borrow();
            let mut seen = FxHashSet::with_capacity_and_hasher(ops.len(), FxBuildHasher);
            for op in &ops {
                let name = op.name();
                if state.op_ids.contains_key(name) || !seen.insert(name) {
                    return Err(CoreError::DuplicateOp(name));
                }
            }
            Some(u32::try_from(state.ops.len()).expect("op registry exceeded u32 ids"))
        };
        let scripts = js_files
            .iter()
            .map(|file| {
                file.load()
                    .map(|source| (file.specifier, source))
                    .map_err(CoreError::Source)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(first_id) = first_id {
            let count = u32::try_from(ops.len()).expect("extension contains too many ops");
            let last_id = first_id
                .checked_add(count - 1)
                .expect("op registry exceeded u32 ids");
            let dispatcher = OpDispatcher::new(Rc::clone(&self.state));
            let bindings: Vec<_> = (first_id..=last_id)
                .zip(&ops)
                .map(|(raw_id, decl)| InstalledOp::new(OpId(raw_id), decl, dispatcher.clone()))
                .collect();
            self.backend
                .install_ops(&mut self.runtime, &bindings)
                .map_err(CoreError::Backend)?;
            let mut state = self.state.borrow_mut();
            for (raw_id, decl) in (first_id..=last_id).zip(ops) {
                state.op_ids.insert(decl.name(), OpId(raw_id));
                state.ops.push(decl);
            }
        }
        if let Some(init) = op_state_fn {
            init(&mut self.op_state.borrow_mut());
        }
        for (name, script) in scripts {
            let result = self
                .backend
                .execute_script_named(&mut self.runtime, name, &script)
                .map_err(CoreError::Backend);
            self.finish_backend_call(result)?;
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

    /// Invokes a registered op, retaining host promise results for
    /// [`take_promise_result`](Self::take_promise_result).
    /// # Errors
    /// Returns [`CoreError::UnknownOp`] or [`CoreError::Backend`].
    pub fn invoke(
        &mut self,
        op_id: OpId,
        args: Vec<OpValue>,
    ) -> Result<OpOutcome, CoreError<B::Error>> {
        let outcome =
            dispatch_with_origin(&self.state, op_id, args, true).map_err(CoreError::UnknownOp)?;
        self.flush_settlements()?;
        Ok(outcome)
    }

    /// Takes a host promise's one-shot result, or `None` while pending/unknown/taken.
    #[must_use]
    pub fn take_promise_result(&mut self, promise: PromiseId) -> Option<Result<OpValue, OpError>> {
        self.state.borrow_mut().host_results.remove(&promise)
    }

    /// Cancels a pending promise, dropping its future and rejecting with `AbortError`
    /// (exposed to host callers); unknown or settled ids fail.
    /// # Errors
    /// Returns [`CoreError::UnknownPromise`] or [`CoreError::Backend`].
    pub fn cancel_promise(&mut self, promise: PromiseId) -> Result<(), CoreError<B::Error>> {
        let canceled = self.state.borrow_mut().cancel_promise(promise);
        if !canceled {
            return Err(CoreError::UnknownPromise(promise));
        }
        self.flush_settlements()
    }

    /// Evaluates a script through the backend.
    /// # Errors
    /// Returns [`CoreError::Backend`] on evaluation or settlement failure.
    pub fn evaluate(&mut self, source: &str) -> Result<OpValue, CoreError<B::Error>> {
        let result = self
            .backend
            .eval_script(&mut self.runtime, source)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Evaluates a script attributed to `name` for stack traces and debugger filenames.
    /// # Errors
    /// Returns [`CoreError::Backend`] on evaluation or settlement failure.
    pub fn evaluate_named(
        &mut self,
        name: &str,
        source: &str,
    ) -> Result<OpValue, CoreError<B::Error>> {
        let result = self
            .backend
            .eval_script_named(&mut self.runtime, name, source)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Evaluates a named script for its side effects, discarding its completion value.
    /// # Errors
    /// Returns [`CoreError::Backend`] on evaluation or settlement failure.
    pub fn execute_script(&mut self, name: &str, source: &str) -> Result<(), CoreError<B::Error>> {
        let result = self
            .backend
            .execute_script_named(&mut self.runtime, name, source)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Resolves, loads and compiles a host module without evaluating it.
    /// # Errors
    /// Returns [`CoreError::Backend`] when resolution, loading or compilation fails.
    pub fn precompile_host_module(&mut self, specifier: &str) -> Result<(), CoreError<B::Error>> {
        let result = self
            .backend
            .precompile_module(&mut self.runtime, specifier)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Installs a synchronous host module loader for specifiers not present in the
    /// registered module store.
    ///
    /// Registered sources take precedence, and the loader must be installed before
    /// evaluating modules that rely on it. Replacing the loader affects later
    /// resolutions and loads without clearing already registered or loaded sources.
    /// # Errors
    /// Returns [`CoreError::Backend`] when the backend rejects the loader.
    pub fn set_module_loader(
        &mut self,
        loader: Rc<dyn ModuleLoader>,
    ) -> Result<(), CoreError<B::Error>> {
        self.backend
            .set_module_loader(&mut self.runtime, loader)
            .map_err(CoreError::Backend)
    }

    /// Marks `specifier` as the main entry module reported by `import.meta.main`.
    ///
    /// Backends that populate `import.meta.main` set it to `true` only for this
    /// module and `false` for every other module. Call this before the entry module
    /// is loaded or declared, since metadata is populated when a module is compiled.
    /// Backends without `import.meta` metadata ignore the marker.
    /// # Errors
    /// Returns [`CoreError::Backend`] when the backend rejects the marker.
    pub fn set_main_module(&mut self, specifier: &str) -> Result<(), CoreError<B::Error>> {
        let result = self
            .backend
            .set_main_module(&mut self.runtime, specifier)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Registers a module source under `specifier`, idempotently for identical source;
    /// conflicts fail and keep the original.
    ///
    /// A specifier previously claimed by [`evaluate_host_module`](Self::evaluate_host_module)
    /// is owned by the host loader and conflicts with registration.
    /// # Errors
    /// Returns [`CoreError::ConflictingModuleSource`] or [`CoreError::Backend`].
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
        self.modules.insert(id, specifier, source.to_owned());
        Ok(id)
    }

    /// Starts evaluating a registered module once, returning its cached [`ModuleId`];
    /// failures surface via [`module_status`](Self::module_status).
    ///
    /// Unknown specifiers fail with [`CoreError::UnknownModuleSpecifier`]; entry
    /// specifiers resolved by a host [`ModuleLoader`] use
    /// [`evaluate_host_module`](Self::evaluate_host_module).
    /// # Errors
    /// Returns [`CoreError::UnknownModuleSpecifier`] or [`CoreError::Backend`].
    pub fn evaluate_module(&mut self, specifier: &str) -> Result<ModuleId, CoreError<B::Error>> {
        let (id, started) = self
            .modules
            .evaluation(specifier)
            .ok_or_else(|| CoreError::UnknownModuleSpecifier(specifier.to_owned()))?;
        self.start_module_if_needed(specifier, id, started)
    }

    /// Evaluates an entry specifier resolved by the installed host [`ModuleLoader`].
    ///
    /// If `specifier` is already in the core module registry, this follows the same
    /// evaluation path as [`evaluate_module`](Self::evaluate_module). Otherwise it
    /// allocates a [`ModuleId`] and records a host-loaded entry without source, then
    /// asks the backend to evaluate the specifier through the loader. The backend
    /// starts the entry in [`ModuleStatus::Pending`] and reports completion or
    /// rejection through [`module_status`](Self::module_status).
    ///
    /// Repeated calls return the same id without re-evaluating; evaluation starts are
    /// cached regardless of whether the module later evaluates or rejects, matching
    /// [`evaluate_module`](Self::evaluate_module). A host-loaded entry conflicts with
    /// a later [`register_module`](Self::register_module) call for the same specifier.
    /// # Errors
    /// Returns [`CoreError::Backend`] when no loader is installed or the backend
    /// cannot start evaluation.
    pub fn evaluate_host_module(
        &mut self,
        specifier: &str,
    ) -> Result<ModuleId, CoreError<B::Error>> {
        if let Some((id, started)) = self.modules.evaluation(specifier) {
            return self.start_module_if_needed(specifier, id, started);
        }
        let id = self.modules.next_id();
        self.start_module_evaluation(specifier)?;
        self.modules.insert_host(id, specifier);
        Ok(id)
    }

    fn start_module_if_needed(
        &mut self,
        specifier: &str,
        id: ModuleId,
        started: bool,
    ) -> Result<ModuleId, CoreError<B::Error>> {
        if !started {
            self.start_module_evaluation(specifier)?;
            self.modules.mark_evaluation_started(id);
        }
        Ok(id)
    }

    fn start_module_evaluation(&mut self, specifier: &str) -> Result<(), CoreError<B::Error>> {
        let result = self
            .backend
            .evaluate_module(&mut self.runtime, specifier)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Returns a registered module's backend evaluation status.
    /// # Errors
    /// Returns [`CoreError::UnknownModule`] or [`CoreError::Backend`].
    pub fn module_status(&mut self, id: ModuleId) -> Result<ModuleStatus, CoreError<B::Error>> {
        let specifier = self
            .modules
            .specifier(id)
            .ok_or(CoreError::UnknownModule(id))?;
        self.backend
            .module_status(&mut self.runtime, specifier)
            .map_err(CoreError::Backend)
    }

    /// Keeps a pending op promise refed, holding the loop open.
    /// # Errors
    /// Returns [`CoreError::UnknownPromise`] for an unknown or settled promise.
    pub fn ref_promise(&mut self, promise: PromiseId) -> Result<(), CoreError<B::Error>> {
        self.set_promise_refed(promise, true)
    }

    /// Drops the loop-keeping ref on a pending op promise.
    /// # Errors
    /// Returns [`CoreError::UnknownPromise`] for an unknown or settled promise.
    pub fn unref_promise(&mut self, promise: PromiseId) -> Result<(), CoreError<B::Error>> {
        self.set_promise_refed(promise, false)
    }

    /// Requests that the event loop terminate with `code`.
    pub const fn request_exit(&mut self, code: i32) {
        self.exit_code = Some(code);
    }

    /// Returns a snapshot of unhandled rejections without clearing tracking.
    /// # Errors
    /// Returns [`CoreError::Backend`] if rejections cannot be snapshotted.
    pub fn unhandled_rejections(&mut self) -> Result<Vec<ExceptionInfo>, CoreError<B::Error>> {
        self.backend
            .unhandled_rejections(&mut self.runtime)
            .map_err(CoreError::Backend)
    }

    /// Runs one turn: drains jobs, fires at most one due timer/immediate while refed
    /// handles remain, or waits for a settlement/timer; unrefed handles report [`Turn::Idle`].
    /// # Errors
    /// Returns [`CoreError::Backend`] on backend failure.
    pub async fn turn(&mut self) -> Result<Turn, CoreError<B::Error>> {
        if let Some(code) = self.exit_code {
            return Ok(Turn::Exit(code));
        }

        let mut worked = self.drain_jobs()? > 0;

        loop {
            let active_promises = self.state.borrow().has_refed_promise();
            let active_timers = self
                .backend
                .has_refed_timers_or_immediates(&mut self.runtime)
                .map_err(CoreError::Backend)?;
            if !active_promises && !active_timers {
                return Ok(if worked { Turn::Work } else { Turn::Idle });
            }

            if self.run_due_callback(false)? || self.run_due_callback(true)? {
                return Ok(Turn::Work);
            }

            let deadline = self
                .backend
                .next_timer_deadline(&mut self.runtime)
                .map_err(CoreError::Backend)?;
            let sleep =
                std::pin::pin!(deadline.map(|deadline| tokio::time::sleep_until(deadline.into())));
            let wait = WaitForEvent {
                // Poll pending op futures even when their promises are unrefed: a refed
                // timer may keep the loop alive while an unrefed watcher still delivers
                // work. Liveness is decided by `active_promises`/`active_timers` above.
                next_op: Some(&self.state),
                timer: sleep.as_pin_mut(),
            };
            match wait.await {
                LoopWait::Settled(settled) => {
                    self.state.borrow_mut().queue_settlement(settled);
                    self.flush_settlements()?;
                    self.drain_jobs()?;
                    return Ok(Turn::Work);
                }
                LoopWait::Timer => worked = true,
                LoopWait::NoWork => return Ok(if worked { Turn::Work } else { Turn::Idle }),
            }
        }
    }

    /// Turns the event loop until idle or exit was requested.
    /// # Errors
    /// Returns [`CoreError::Backend`] on backend failure.
    pub async fn run_until_idle(&mut self) -> Result<LoopExit, CoreError<B::Error>> {
        loop {
            match self.turn().await? {
                Turn::Work => tokio::task::yield_now().await,
                Turn::Idle => return Ok(LoopExit::Idle),
                Turn::Exit(code) => return Ok(LoopExit::Exit(code)),
            }
        }
    }

    fn run_due_callback(&mut self, immediate: bool) -> Result<bool, CoreError<B::Error>> {
        let result = if immediate {
            self.backend.run_immediate(&mut self.runtime)
        } else {
            self.backend
                .run_due_timer(&mut self.runtime, Instant::now())
        };
        let ran = self.finish_backend_call(result.map_err(CoreError::Backend))?;
        if ran {
            self.drain_jobs()?;
        }
        Ok(ran)
    }

    fn flush_settlements(&mut self) -> Result<(), CoreError<B::Error>> {
        while let Some(SettledOp { promise_id, value }) =
            self.state.borrow_mut().queued_settlements.pop_front()
        {
            let delivery = match value {
                OpValue::Error(error) => {
                    self.backend
                        .reject_promise(&mut self.runtime, promise_id, *error)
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
        result.and_then(|value| flushed.map(|()| value))
    }

    fn drain_jobs(&mut self) -> Result<usize, CoreError<B::Error>> {
        let result = self
            .backend
            .drain_jobs(&mut self.runtime)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    fn set_promise_refed(
        &self,
        promise: PromiseId,
        refed: bool,
    ) -> Result<(), CoreError<B::Error>> {
        let updated = self.state.borrow_mut().set_promise_refed(promise, refed);
        updated
            .then_some(())
            .ok_or(CoreError::UnknownPromise(promise))
    }
}

enum LoopWait {
    Settled(SettledOp),
    Timer,
    NoWork,
}

struct WaitForEvent<'a> {
    next_op: Option<&'a RefCell<CoreState>>,
    timer: Option<Pin<&'a mut tokio::time::Sleep>>,
}

impl Future for WaitForEvent<'_> {
    type Output = LoopWait;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<LoopWait> {
        let this = self.get_mut();
        if let Some(state) = this.next_op.take() {
            let polled = state.borrow_mut().poll_pending_ops(cx);
            match polled {
                Poll::Ready(Some(settled)) => return Poll::Ready(LoopWait::Settled(settled)),
                Poll::Pending => this.next_op = Some(state),
                Poll::Ready(None) => {}
            }
        }
        if this
            .timer
            .as_mut()
            .is_some_and(|timer| timer.as_mut().poll(cx).is_ready())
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
