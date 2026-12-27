use std::cell::{Ref, RefCell, RefMut};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
use std::time::Instant;

use rustc_hash::{FxBuildHasher, FxHashSet};

use crate::dispatch::{InstalledOp, OpDispatcher};
use crate::error::{CoreError, JsError};
use crate::extension::{Extension, OpDecl};
use crate::loader::ModuleLoader;
use crate::module::{ModuleId, ModuleRegistry, ModuleStatus, Registration};
use crate::op_state::OpState;
use crate::qjs_backend::RQuickJsRuntime;
use crate::state::CoreState;
use crate::value::{OpId, OpValue, PromiseId};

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

/// Tokio-driven runtime core backed by `rquickjs`.
#[derive(Debug)]
pub struct RuntimeCore {
    runtime: RQuickJsRuntime,
    state: Rc<RefCell<CoreState>>,
    op_state: Rc<RefCell<OpState>>,
    modules: ModuleRegistry,
    exit_code: Option<i32>,
}

impl RuntimeCore {
    /// Creates an `rquickjs` runtime and an empty core.
    /// # Errors
    /// Returns [`CoreError::Backend`] on runtime creation failure.
    pub fn new() -> Result<Self, CoreError> {
        let op_state = Rc::new(RefCell::new(OpState::new()));
        let state = Rc::new(RefCell::new(CoreState::new(Rc::clone(&op_state))));
        let runtime = RQuickJsRuntime::new().map_err(CoreError::Backend)?;
        op_state.borrow_mut().set_host(runtime.host());
        Ok(Self {
            runtime,
            state,
            op_state,
            modules: ModuleRegistry::default(),
            exit_code: None,
        })
    }

    #[cfg(test)]
    pub(crate) fn set_fail_install_after(&self, index: usize) {
        self.runtime.set_fail_install_after(index);
    }

    #[cfg(test)]
    pub(crate) const fn runtime(&self) -> &RQuickJsRuntime {
        &self.runtime
    }

    #[cfg(test)]
    pub(crate) fn dispatcher(&self) -> OpDispatcher {
        OpDispatcher::new(Rc::clone(&self.state))
    }

    #[cfg(test)]
    pub(crate) fn pending_promise_ids(&self) -> Vec<PromiseId> {
        self.state
            .borrow()
            .pending_promises
            .keys()
            .copied()
            .collect()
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
    pub fn register_extension(&mut self, extension: Extension) -> Result<(), CoreError> {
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
                file.load_script_code()
                    .map(|code| (file.specifier, code))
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
                .map(|(_, decl)| InstalledOp::new(decl, dispatcher.clone()))
                .collect();
            self.runtime
                .install_ops(&bindings)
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
                .runtime
                .execute_extension_code(name, &script)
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
    pub fn invoke(&mut self, op_id: OpId, args: Vec<OpValue>) -> Result<OpOutcome, CoreError> {
        let handler = self
            .state
            .borrow()
            .handler(op_id)
            .ok_or(CoreError::UnknownOp(op_id))?;
        let outcome = self
            .runtime
            .invoke_direct_host(&self.state, handler, args)
            .map_err(CoreError::Backend)?;
        self.flush_settlements()?;
        Ok(outcome)
    }

    /// Takes a host promise's one-shot result, or `None` while pending/unknown/taken.
    #[must_use]
    pub fn take_promise_result(&mut self, promise: PromiseId) -> Option<Result<OpValue, JsError>> {
        self.state.borrow_mut().host_results.remove(&promise)
    }

    /// Cancels a pending promise, dropping its future and rejecting with `AbortError`
    /// (exposed to host callers); unknown or settled ids fail.
    /// # Errors
    /// Returns [`CoreError::UnknownPromise`] or [`CoreError::Backend`].
    pub fn cancel_promise(&mut self, promise: PromiseId) -> Result<(), CoreError> {
        let canceled = self.state.borrow_mut().cancel_promise(promise);
        if !canceled {
            return Err(CoreError::UnknownPromise(promise));
        }
        self.flush_settlements()
    }

    /// Evaluates a script through the backend.
    /// # Errors
    /// Returns [`CoreError::Backend`] on evaluation or settlement failure.
    pub fn evaluate(&mut self, source: &str) -> Result<OpValue, CoreError> {
        let result = self.runtime.eval_script(source).map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Evaluates a script attributed to `name` for stack traces and debugger filenames.
    /// # Errors
    /// Returns [`CoreError::Backend`] on evaluation or settlement failure.
    pub fn evaluate_named(&mut self, name: &str, source: &str) -> Result<OpValue, CoreError> {
        let result = self
            .runtime
            .eval_script_named(name, source)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Evaluates a named script for its side effects, discarding its completion value.
    /// # Errors
    /// Returns [`CoreError::Backend`] on evaluation or settlement failure.
    pub fn execute_script(&mut self, name: &str, source: &str) -> Result<(), CoreError> {
        let result = self
            .runtime
            .execute_script_named(name, source)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Resolves, loads and compiles a host module without evaluating it.
    /// # Errors
    /// Returns [`CoreError::Backend`] when resolution, loading or compilation fails.
    pub fn precompile_host_module(&mut self, specifier: &str) -> Result<(), CoreError> {
        let result = self
            .runtime
            .precompile_module(specifier)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Configures whether host-provided in-memory precompiled ES module bytecode
    /// (`ModuleLoader::load_bytecode`) is preferred over compiling to the on-disk
    /// `.qbc` cache.
    ///
    /// Enabled by default so normal execution of packed payloads loads embedded
    /// bytecode without touching disk; `--warm-cache` disables it so explicit
    /// warming populates `.qbc` files on disk.
    pub fn set_prefer_embedded_bytecode(&mut self, prefer: bool) {
        self.runtime.set_prefer_embedded_bytecode(prefer);
    }

    /// Installs a synchronous host module loader for specifiers not present in the
    /// registered module store.
    ///
    /// Registered sources take precedence, and the loader must be installed before
    /// evaluating modules that rely on it. Replacing the loader affects later
    /// resolutions and loads without clearing already registered or loaded sources.
    /// # Errors
    /// Returns [`CoreError::Backend`] when the backend rejects the loader.
    pub fn set_module_loader(&mut self, loader: Rc<dyn ModuleLoader>) -> Result<(), CoreError> {
        self.runtime.set_module_loader(loader);
        Ok(())
    }

    /// Marks `specifier` as the main entry module reported by `import.meta.main`.
    ///
    /// `import.meta.main` is `true` only for this module and `false` for every other
    /// module. Call this before the entry module is loaded or declared, since metadata
    /// is populated when a module is compiled.
    /// # Errors
    /// Returns [`CoreError::Backend`] when the backend rejects the marker.
    pub fn set_main_module(&mut self, specifier: &str) -> Result<(), CoreError> {
        self.runtime.set_main_module(specifier);
        self.finish_backend_call(Ok(()))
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
    ) -> Result<ModuleId, CoreError> {
        let id = match self.modules.check_registration(specifier, source) {
            Registration::Existing(id) => return Ok(id),
            Registration::Conflicting => {
                return Err(CoreError::ConflictingModuleSource(specifier.to_owned()));
            }
            Registration::New(id) => id,
        };
        self.runtime.register_module(specifier, source);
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
    pub fn evaluate_module(&mut self, specifier: &str) -> Result<ModuleId, CoreError> {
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
    pub fn evaluate_host_module(&mut self, specifier: &str) -> Result<ModuleId, CoreError> {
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
    ) -> Result<ModuleId, CoreError> {
        if !started {
            self.start_module_evaluation(specifier)?;
            self.modules.mark_evaluation_started(id);
        }
        Ok(id)
    }

    fn start_module_evaluation(&self, specifier: &str) -> Result<(), CoreError> {
        let result = self
            .runtime
            .evaluate_module(specifier)
            .map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    /// Returns a registered module's backend evaluation status.
    /// # Errors
    /// Returns [`CoreError::UnknownModule`] or [`CoreError::Backend`].
    pub fn module_status(&mut self, id: ModuleId) -> Result<ModuleStatus, CoreError> {
        let specifier = self
            .modules
            .specifier(id)
            .ok_or(CoreError::UnknownModule(id))?;
        Ok(self.runtime.module_status(specifier))
    }

    /// Keeps a pending op promise refed, holding the loop open.
    /// # Errors
    /// Returns [`CoreError::UnknownPromise`] for an unknown or settled promise.
    pub fn ref_promise(&mut self, promise: PromiseId) -> Result<(), CoreError> {
        self.set_promise_refed(promise, true)
    }

    /// Drops the loop-keeping ref on a pending op promise.
    /// # Errors
    /// Returns [`CoreError::UnknownPromise`] for an unknown or settled promise.
    pub fn unref_promise(&mut self, promise: PromiseId) -> Result<(), CoreError> {
        self.set_promise_refed(promise, false)
    }

    /// Requests that the event loop terminate with `code`.
    pub const fn request_exit(&mut self, code: i32) {
        self.exit_code = Some(code);
    }

    /// Returns a snapshot of unhandled rejections without clearing tracking.
    /// # Errors
    /// Returns [`CoreError::Backend`] if rejections cannot be snapshotted.
    pub fn unhandled_rejections(&mut self) -> Result<Vec<JsError>, CoreError> {
        Ok(self.runtime.unhandled_rejections())
    }

    /// Runs one turn: drains jobs, fires at most one due timer/immediate while refed
    /// handles remain, or waits for a settlement/timer; unrefed handles report [`Turn::Idle`].
    /// # Errors
    /// Returns [`CoreError::Backend`] on backend failure.
    pub async fn turn(&mut self) -> Result<Turn, CoreError> {
        if let Some(code) = self.exit_code {
            return Ok(Turn::Exit(code));
        }

        let mut worked = self.drain_jobs()? > 0;
        let mut sleep = std::pin::pin!(tokio::time::sleep(std::time::Duration::ZERO));
        let mut armed_deadline: Option<Instant> = None;

        loop {
            if !self.has_active_handles() {
                return Ok(if worked { Turn::Work } else { Turn::Idle });
            }

            if self.run_due_timer_at(Instant::now())? || self.run_immediate_before(u32::MAX)? {
                return Ok(Turn::Work);
            }

            let deadline = self.runtime.next_timer_deadline();
            let timer = deadline.map(|deadline| {
                if armed_deadline != Some(deadline) {
                    sleep.as_mut().reset(deadline.into());
                    armed_deadline = Some(deadline);
                }
                sleep.as_mut()
            });
            let wait = WaitForEvent {
                // Poll pending op futures even when their promises are unrefed: a refed
                // timer may keep the loop alive while an unrefed watcher still delivers
                // work. Liveness is decided by `has_active_handles` above.
                next_op: Some(&self.state),
                timer,
            };
            match wait.await {
                LoopWait::Settled => {
                    self.flush_settlements()?;
                    self.drain_jobs()?;
                    return Ok(Turn::Work);
                }
                LoopWait::Timer => {
                    armed_deadline = None;
                    worked = true;
                }
                LoopWait::NoWork => return Ok(if worked { Turn::Work } else { Turn::Idle }),
            }
        }
    }

    /// Turns the event loop until idle or exit was requested.
    /// # Errors
    /// Returns [`CoreError::Backend`] on backend failure.
    pub async fn run_until_idle(&mut self) -> Result<LoopExit, CoreError> {
        let mut sleep = std::pin::pin!(tokio::time::sleep(std::time::Duration::ZERO));
        let mut armed_deadline: Option<Instant> = None;

        loop {
            if let Some(code) = self.exit_code {
                return Ok(LoopExit::Exit(code));
            }
            self.drain_jobs()?;
            if let Some(code) = self.exit_code {
                return Ok(LoopExit::Exit(code));
            }
            if !self.has_active_handles() {
                return Ok(LoopExit::Idle);
            }

            // Drain all currently due timers in order, draining microtasks after
            // each callback to preserve Node timer/microtask interleaving.
            let mut ran_callback = false;
            let now = Instant::now();
            while self.has_active_handles() && self.run_due_timer_at(now)? {
                ran_callback = true;
                if let Some(code) = self.exit_code {
                    return Ok(LoopExit::Exit(code));
                }
            }

            // Drain one snapshot batch of queued immediates; immediates scheduled
            // by callbacks run on the next iteration after I/O and timers.
            if self.runtime.has_queued_immediates() {
                let cutoff_id = self.runtime.next_immediate_cutoff();
                while self.has_active_handles() && self.run_immediate_before(cutoff_id)? {
                    ran_callback = true;
                    if let Some(code) = self.exit_code {
                        return Ok(LoopExit::Exit(code));
                    }
                }
            }

            if !self.has_active_handles() {
                return Ok(LoopExit::Idle);
            }

            // If callbacks scheduled more immediates or another timer is already
            // due, keep spinning without allocating a sleep. When async ops are
            // also pending on a `current_thread` runtime, yield once per batch so
            // Tokio's reactor can deliver I/O readiness without starving.
            let more_sync_work = self.runtime.has_queued_immediates()
                || self
                    .runtime
                    .next_timer_deadline()
                    .is_some_and(|deadline| deadline <= Instant::now());
            if ran_callback && more_sync_work {
                if self.state.borrow().has_pending_ops() {
                    tokio::task::yield_now().await;
                    if self.poll_ready_ops_once().await {
                        self.flush_settlements()?;
                        self.drain_jobs()?;
                    }
                }
                continue;
            }

            let deadline = self.runtime.next_timer_deadline();
            let timer = deadline.map(|deadline| {
                if armed_deadline != Some(deadline) {
                    sleep.as_mut().reset(deadline.into());
                    armed_deadline = Some(deadline);
                }
                sleep.as_mut()
            });
            let wait = WaitForEvent {
                next_op: Some(&self.state),
                timer,
            };
            match wait.await {
                LoopWait::Settled => {
                    self.flush_settlements()?;
                    self.drain_jobs()?;
                }
                LoopWait::Timer => {
                    armed_deadline = None;
                }
                LoopWait::NoWork => return Ok(LoopExit::Idle),
            }
        }
    }

    /// Returns whether any refed async op promise, timer, or immediate keeps the event loop alive.
    #[must_use]
    pub fn has_active_handles(&self) -> bool {
        self.state.borrow().has_refed_promise() || self.runtime.has_refed_timers_or_immediates()
    }

    /// Drains queued `process.nextTick` callbacks, Promise microtasks, and
    /// settled op checkpoints without waiting for timers or async I/O.
    ///
    /// # Errors
    /// Returns [`CoreError::Backend`] if draining jobs surfaces an uncaught
    /// JavaScript exception or unhandled rejection.
    pub fn drain_microtasks(&self) -> Result<usize, CoreError> {
        self.drain_jobs()
    }

    async fn poll_ready_ops_once(&self) -> bool {
        std::future::poll_fn(|cx| {
            Poll::Ready(matches!(
                self.state.borrow_mut().poll_pending_ops(cx),
                Poll::Ready(true)
            ))
        })
        .await
    }

    fn run_due_timer_at(&self, now: Instant) -> Result<bool, CoreError> {
        let result = self.runtime.run_due_timer(now);
        let ran = self.finish_backend_call(result.map_err(CoreError::Backend))?;
        if ran {
            self.drain_jobs()?;
        }
        Ok(ran)
    }

    fn run_immediate_before(&self, cutoff_id: u32) -> Result<bool, CoreError> {
        let result = self.runtime.run_immediate_before(cutoff_id);
        let ran = self.finish_backend_call(result.map_err(CoreError::Backend))?;
        if ran {
            self.drain_jobs()?;
        }
        Ok(ran)
    }

    /// Takes the Node-formatted string rendered from the most recent uncaught
    /// JavaScript exception or unhandled rejection, if one was captured.
    #[must_use]
    pub fn take_formatted_exception(&self) -> Option<String> {
        self.runtime.take_formatted_exception()
    }

    fn flush_settlements(&self) -> Result<(), CoreError> {
        self.runtime
            .flush_settlements(&self.state)
            .map_err(CoreError::Backend)
    }

    fn finish_backend_call<T>(&self, result: Result<T, CoreError>) -> Result<T, CoreError> {
        let flushed = self.flush_settlements();
        result.and_then(|value| flushed.map(|()| value))
    }

    fn drain_jobs(&self) -> Result<usize, CoreError> {
        let result = self.runtime.drain_jobs().map_err(CoreError::Backend);
        self.finish_backend_call(result)
    }

    fn set_promise_refed(&self, promise: PromiseId, refed: bool) -> Result<(), CoreError> {
        let updated = self.state.borrow_mut().set_promise_refed(promise, refed);
        updated
            .then_some(())
            .ok_or(CoreError::UnknownPromise(promise))
    }
}

enum LoopWait {
    Settled,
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
            match state.borrow_mut().poll_pending_ops(cx) {
                Poll::Ready(true) => return Poll::Ready(LoopWait::Settled),
                Poll::Pending => this.next_op = Some(state),
                Poll::Ready(false) => {}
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
