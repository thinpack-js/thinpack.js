use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use futures::stream::{FuturesUnordered, StreamExt};

use crate::backend::{CoreError, EngineBackend};
use crate::extension::{Extension, OpDecl, OpHandler};
use crate::value::{OpId, OpValue, PromiseId};

type PendingFuture = Pin<Box<dyn Future<Output = SettledOp> + 'static>>;

struct SettledOp {
    promise_id: PromiseId,
    value: OpValue,
}

struct PromiseState {
    refed: bool,
}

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
    /// Jobs ran or an op completed; the loop should keep turning.
    Work,
    /// No refed promises or backend jobs remain.
    Idle,
    /// The host requested exit with this code.
    Exit(i32),
}

/// Final outcome of [`RuntimeCore::run_until_idle`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopExit {
    Idle,
    Exit(i32),
}

/// Engine-neutral runtime state around an [`EngineBackend`].
///
/// The core owns the backend runtime state, the registered extension ops, pending
/// op futures and pending promise ref state. Async turns are driven by the host's
/// Tokio runtime; op futures themselves may use Tokio timers or scheduling.
pub struct RuntimeCore<B: EngineBackend> {
    backend: B,
    runtime: B::Runtime,
    ops: Vec<OpDecl>,
    op_ids: HashMap<&'static str, OpId>,
    next_promise_id: u32,
    pending_promises: HashMap<PromiseId, PromiseState>,
    pending_ops: FuturesUnordered<PendingFuture>,
    exit_code: Option<i32>,
}

impl<B: EngineBackend> RuntimeCore<B> {
    /// Creates the backend runtime state and an empty core.
    pub fn new(mut backend: B) -> Result<Self, CoreError<B::Error>> {
        let runtime = backend.create_runtime().map_err(CoreError::Backend)?;
        Ok(Self {
            backend,
            runtime,
            ops: Vec::new(),
            op_ids: HashMap::new(),
            next_promise_id: 0,
            pending_promises: HashMap::new(),
            pending_ops: FuturesUnordered::new(),
            exit_code: None,
        })
    }

    /// Returns the backend runtime state for host inspection.
    pub fn runtime(&self) -> &B::Runtime {
        &self.runtime
    }

    /// Returns the backend runtime state mutably for host setup.
    pub fn runtime_mut(&mut self) -> &mut B::Runtime {
        &mut self.runtime
    }

    /// Registers all ops from an extension atomically.
    pub fn register_extension(
        &mut self,
        extension: Extension,
    ) -> Result<(), CoreError<B::Error>> {
        let ops = extension.into_ops();
        for op in &ops {
            if self.op_ids.contains_key(op.name()) {
                return Err(CoreError::DuplicateOp(op.name()));
            }
        }
        for op in ops {
            let raw_id = u32::try_from(self.ops.len()).expect("op registry exceeded u32 ids");
            let id = OpId(raw_id);
            self.op_ids.insert(op.name(), id);
            self.ops.push(op);
        }
        Ok(())
    }

    /// Looks up a registered op by name.
    pub fn op_id(&self, name: &str) -> Option<OpId> {
        self.op_ids.get(name).copied()
    }

    /// Looks up registered op metadata by id.
    pub fn op_decl(&self, id: OpId) -> Option<&OpDecl> {
        usize::try_from(id.0)
            .ok()
            .and_then(|index| self.ops.get(index))
    }

    /// Invokes a registered op with engine-neutral arguments.
    pub fn invoke(
        &mut self,
        op_id: OpId,
        args: Vec<OpValue>,
    ) -> Result<OpOutcome, CoreError<B::Error>> {
        let handler = self
            .op_decl(op_id)
            .ok_or(CoreError::UnknownOp(op_id))?
            .handler();
        match handler {
            OpHandler::Sync(handler) => Ok(OpOutcome::Value(handler(&args))),
            OpHandler::Async { call, lazy } => {
                let promise_id = self.allocate_promise();
                let value_future = call(args);
                let mut future: PendingFuture = Box::pin(async move {
                    SettledOp {
                        promise_id,
                        value: value_future.await,
                    }
                });

                if !lazy
                    && let Poll::Ready(settled) =
                        future.as_mut().poll(&mut Context::from_waker(Waker::noop()))
                {
                    self.settle_promise(settled)?;
                    return Ok(OpOutcome::Promise(promise_id));
                }

                self.pending_ops.push(future);
                Ok(OpOutcome::Promise(promise_id))
            }
        }
    }

    /// Evaluates a script through the backend.
    pub fn evaluate(&mut self, source: &str) -> Result<OpValue, CoreError<B::Error>> {
        self.backend
            .eval_script(&mut self.runtime, source)
            .map_err(CoreError::Backend)
    }

    /// Keeps a pending op promise refed, so it holds the loop open.
    pub fn ref_promise(&mut self, promise: PromiseId) -> Result<(), CoreError<B::Error>> {
        self.pending_promise_mut(promise).map(|state| state.refed = true)
    }

    /// Drops the loop-keeping ref on a pending op promise.
    pub fn unref_promise(&mut self, promise: PromiseId) -> Result<(), CoreError<B::Error>> {
        self.pending_promise_mut(promise).map(|state| state.refed = false)
    }

    /// Requests that the event loop terminate with `code`.
    pub fn request_exit(&mut self, code: i32) {
        self.exit_code = Some(code);
    }

    /// Runs one event-loop turn: drain backend jobs, then settle an op if one is
    /// keeping the loop alive.
    pub async fn turn(&mut self) -> Result<Turn, CoreError<B::Error>> {
        if let Some(code) = self.exit_code {
            return Ok(Turn::Exit(code));
        }

        let drained_jobs = self.drain_jobs()?;

        if !self.has_refed_promise() {
            return Ok(if drained_jobs > 0 {
                Turn::Work
            } else {
                Turn::Idle
            });
        }

        let settled = self
            .pending_ops
            .next()
            .await
            .expect("a pending promise must have a driver future");
        self.settle_promise(settled)?;
        self.drain_jobs()?;
        Ok(Turn::Work)
    }

    /// Turns the event loop until it is idle or an exit was requested.
    pub async fn run_until_idle(&mut self) -> Result<LoopExit, CoreError<B::Error>> {
        loop {
            match self.turn().await? {
                Turn::Work => tokio::task::yield_now().await,
                Turn::Idle => return Ok(LoopExit::Idle),
                Turn::Exit(code) => return Ok(LoopExit::Exit(code)),
            }
        }
    }

    fn allocate_promise(&mut self) -> PromiseId {
        let id = PromiseId(self.next_promise_id);
        self.next_promise_id += 1;
        self.pending_promises.insert(id, PromiseState { refed: true });
        id
    }

    fn settle_promise(&mut self, settled: SettledOp) -> Result<(), CoreError<B::Error>> {
        let SettledOp { promise_id, value } = settled;
        let delivery = match value {
            OpValue::Error(error) => self
                .backend
                .reject_promise(&mut self.runtime, promise_id, error),
            value => self
                .backend
                .resolve_promise(&mut self.runtime, promise_id, value),
        };
        self.pending_promises.remove(&promise_id);
        delivery.map_err(CoreError::Backend)
    }

    fn drain_jobs(&mut self) -> Result<usize, CoreError<B::Error>> {
        self.backend
            .drain_jobs(&mut self.runtime)
            .map_err(CoreError::Backend)
    }

    fn has_refed_promise(&self) -> bool {
        self.pending_promises.values().any(|state| state.refed)
    }

    fn pending_promise_mut(
        &mut self,
        promise: PromiseId,
    ) -> Result<&mut PromiseState, CoreError<B::Error>> {
        self.pending_promises
            .get_mut(&promise)
            .ok_or(CoreError::UnknownPromise(promise))
    }
}
