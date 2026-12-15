use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use crate::extension::{OpDecl, OpFuture, OpHandler, OpMode};
use crate::runtime::OpOutcome;
use crate::state::{CoreState, SettledOp};
use crate::value::{OpId, OpValue, PromiseId};

/// Failure while dispatching an op through an [`OpDispatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchError {
    /// No op is registered for this id.
    UnknownOp(OpId),
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOp(id) => write!(f, "op {} is not registered", id.0),
        }
    }
}

impl std::error::Error for DispatchError {}

/// Cloneable handle for invoking registered ops from a backend callback without
/// calling back into the backend, so it is safe during JS execution.
#[derive(Debug, Clone)]
pub struct OpDispatcher {
    state: Rc<RefCell<CoreState>>,
}

impl OpDispatcher {
    pub(crate) const fn new(state: Rc<RefCell<CoreState>>) -> Self {
        Self { state }
    }

    /// Dispatches an op with engine-neutral arguments from a JavaScript callback.
    /// # Errors
    /// Returns [`DispatchError::UnknownOp`] when `op_id` is not registered.
    pub fn invoke(&self, op_id: OpId, args: Vec<OpValue>) -> Result<OpOutcome, DispatchError> {
        self.invoke_with_origin(op_id, args, false)
    }

    /// Cancels a pending op promise synchronously, queuing an `AbortError` settlement for
    /// the core to flush; returns `false` for unknown or settled ids.
    #[must_use]
    pub fn cancel_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().cancel_promise(promise)
    }

    /// Keeps a pending op promise refed; returns `false` when unknown or settled.
    #[must_use]
    pub fn ref_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().set_promise_refed(promise, true)
    }

    /// Drops the loop-keeping ref on a pending op promise; `false` if unknown or settled.
    #[must_use]
    pub fn unref_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().set_promise_refed(promise, false)
    }

    pub(crate) fn invoke_with_origin(
        &self,
        op_id: OpId,
        args: Vec<OpValue>,
        host: bool,
    ) -> Result<OpOutcome, DispatchError> {
        let handler = self
            .state
            .borrow()
            .handler(op_id)
            .ok_or(DispatchError::UnknownOp(op_id))?;
        let outcome = match handler {
            OpHandler::Sync(handler) => OpOutcome::Value(handler(&args)),
            OpHandler::SyncWithState(handler) => {
                let op_state = self.state.borrow().op_state.clone();
                OpOutcome::Value(handler(&mut op_state.borrow_mut(), &args))
            }
            OpHandler::SyncWithSharedState(handler) => {
                let op_state = self.state.borrow().op_state.clone();
                OpOutcome::Value(handler(op_state, &args))
            }
            OpHandler::Async(call, lazy) => {
                let id = self.state.borrow_mut().allocate_promise(host);
                self.finish_async(id, call(args), lazy)
            }
            OpHandler::AsyncWithState(call, lazy) => {
                let op_state = self.state.borrow().op_state.clone();
                let id = self.state.borrow_mut().allocate_promise(host);
                let future = call(&mut op_state.borrow_mut(), args);
                self.finish_async(id, future, lazy)
            }
            OpHandler::AsyncWithSharedState(call, lazy) => {
                let op_state = self.state.borrow().op_state.clone();
                let id = self.state.borrow_mut().allocate_promise(host);
                self.finish_async(id, call(op_state, args), lazy)
            }
        };
        Ok(outcome)
    }

    fn finish_async(&self, promise_id: PromiseId, mut future: OpFuture, lazy: bool) -> OpOutcome {
        if !lazy {
            let mut context = Context::from_waker(Waker::noop());
            if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
                self.state
                    .borrow_mut()
                    .queue_settlement(SettledOp { promise_id, value });
                return OpOutcome::Promise(promise_id);
            }
        }
        self.state
            .borrow_mut()
            .register_pending_op(promise_id, future);
        OpOutcome::Promise(promise_id)
    }
}

/// Backend-facing description of one op installed into a JS realm.
#[derive(Debug, Clone)]
pub struct InstalledOp {
    id: OpId,
    name: &'static str,
    mode: OpMode,
    mutable_buffer_mask: u64,
    dispatcher: OpDispatcher,
}

impl InstalledOp {
    pub(crate) const fn new(id: OpId, decl: &OpDecl, dispatcher: OpDispatcher) -> Self {
        Self {
            id,
            name: decl.name(),
            mode: decl.mode(),
            mutable_buffer_mask: decl.mutable_buffer_mask(),
            dispatcher,
        }
    }

    /// Returns the core-assigned op id.
    #[must_use]
    pub const fn id(&self) -> OpId {
        self.id
    }

    /// Returns the JavaScript-visible op name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the op's dispatch mode.
    #[must_use]
    pub const fn mode(&self) -> OpMode {
        self.mode
    }

    /// Returns the bitmask of value-argument indices that expect mutable buffers.
    #[must_use]
    pub const fn mutable_buffer_mask(&self) -> u64 {
        self.mutable_buffer_mask
    }

    /// Returns the shared dispatcher handle.
    #[must_use]
    pub const fn dispatcher(&self) -> &OpDispatcher {
        &self.dispatcher
    }

    /// Dispatches this op with engine-neutral arguments.
    /// # Errors
    /// Returns [`DispatchError::UnknownOp`] when the op is no longer registered.
    pub fn invoke(&self, args: Vec<OpValue>) -> Result<OpOutcome, DispatchError> {
        self.dispatcher.invoke(self.id, args)
    }
}
