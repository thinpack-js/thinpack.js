use std::cell::RefCell;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use crate::extension::{
    AsyncHandler, AsyncSharedStateHandler, AsyncStateHandler, OpDecl, OpFuture, OpHandler, OpMode,
    SharedOpState, SyncHandler, SyncSharedStateHandler, SyncStateHandler,
};
use crate::runtime::OpOutcome;
use crate::state::{CoreState, PendingFuture, SettledValue};
use crate::value::{OpId, OpValue, PromiseId};

/// Failure while dispatching an op through an [`OpDispatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DispatchError {
    /// No op is registered for this id.
    #[error("op {} is not registered", .0.0)]
    UnknownOp(OpId),
    /// The op is asynchronous and cannot be dispatched through [`OpDispatcher::invoke_sync`].
    #[error("op {} is not synchronous", .0.0)]
    NotSync(OpId),
    /// The op uses a direct `rquickjs` trampoline and cannot be invoked without a JS context.
    #[error("op {} requires a direct JS context", .0.0)]
    DirectOp(OpId),
}

enum PreparedOp {
    Sync(SyncHandler),
    SyncWithState(SyncStateHandler, SharedOpState),
    SyncWithSharedState(SyncSharedStateHandler, SharedOpState),
    Async(PromiseId, AsyncHandler, bool),
    AsyncWithState(PromiseId, AsyncStateHandler, SharedOpState, bool),
    AsyncWithSharedState(PromiseId, AsyncSharedStateHandler, SharedOpState, bool),
}

enum PreparedSync {
    Plain(SyncHandler),
    WithState(SyncStateHandler, SharedOpState),
    WithSharedState(SyncSharedStateHandler, SharedOpState),
}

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

    pub(crate) fn core_state(&self) -> Rc<RefCell<CoreState>> {
        Rc::clone(&self.state)
    }

    /// Dispatches an op with engine-neutral arguments from a JavaScript callback.
    /// # Errors
    /// Returns [`DispatchError::UnknownOp`] when `op_id` is not registered, or
    /// [`DispatchError::DirectOp`] when `op_id` uses a direct `rquickjs` trampoline.
    pub fn invoke(&self, op_id: OpId, args: Vec<OpValue>) -> Result<OpOutcome, DispatchError> {
        dispatch_with_origin(&self.state, op_id, args, false)
    }

    /// Dispatches a synchronous op with borrowed arguments without allocating an argument `Vec`.
    /// # Errors
    /// Returns [`DispatchError::UnknownOp`] when `op_id` is not registered, or
    /// [`DispatchError::NotSync`] when `op_id` is an async or lazy op.
    pub fn invoke_sync(&self, op_id: OpId, args: &[OpValue]) -> Result<OpValue, DispatchError> {
        let prepared = {
            let state = self.state.borrow();
            let handler = state
                .handler(op_id)
                .ok_or(DispatchError::UnknownOp(op_id))?;
            match handler {
                OpHandler::Sync(call) => PreparedSync::Plain(call),
                OpHandler::SyncWithState(call) => {
                    PreparedSync::WithState(call, Rc::clone(&state.op_state))
                }
                OpHandler::SyncWithSharedState(call) => {
                    PreparedSync::WithSharedState(call, Rc::clone(&state.op_state))
                }
                OpHandler::Async(_, _)
                | OpHandler::AsyncWithState(_, _)
                | OpHandler::AsyncWithSharedState(_, _)
                | OpHandler::DirectAsync(_, _)
                | OpHandler::DirectAsyncWithSharedState(_, _) => {
                    return Err(DispatchError::NotSync(op_id));
                }
                OpHandler::DirectSync(_)
                | OpHandler::DirectSyncWithState(_)
                | OpHandler::DirectSyncWithSharedState(_) => {
                    return Err(DispatchError::DirectOp(op_id));
                }
            }
        };
        Ok(match prepared {
            PreparedSync::Plain(call) => call(args),
            PreparedSync::WithState(call, op_state) => call(&mut op_state.borrow_mut(), args),
            PreparedSync::WithSharedState(call, op_state) => call(op_state, args),
        })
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
}

pub(crate) fn dispatch_with_origin(
    state: &RefCell<CoreState>,
    op_id: OpId,
    args: Vec<OpValue>,
    host: bool,
) -> Result<OpOutcome, DispatchError> {
    let prepared = {
        let mut core_state = state.borrow_mut();
        let handler = core_state
            .handler(op_id)
            .ok_or(DispatchError::UnknownOp(op_id))?;
        match handler {
            OpHandler::Sync(call) => PreparedOp::Sync(call),
            OpHandler::SyncWithState(call) => {
                PreparedOp::SyncWithState(call, Rc::clone(&core_state.op_state))
            }
            OpHandler::SyncWithSharedState(call) => {
                PreparedOp::SyncWithSharedState(call, Rc::clone(&core_state.op_state))
            }
            OpHandler::Async(call, lazy) => {
                let id = core_state.allocate_promise(host);
                PreparedOp::Async(id, call, lazy)
            }
            OpHandler::AsyncWithState(call, lazy) => {
                let id = core_state.allocate_promise(host);
                PreparedOp::AsyncWithState(id, call, Rc::clone(&core_state.op_state), lazy)
            }
            OpHandler::AsyncWithSharedState(call, lazy) => {
                let id = core_state.allocate_promise(host);
                PreparedOp::AsyncWithSharedState(id, call, Rc::clone(&core_state.op_state), lazy)
            }
            OpHandler::DirectSync(_)
            | OpHandler::DirectSyncWithState(_)
            | OpHandler::DirectSyncWithSharedState(_)
            | OpHandler::DirectAsync(_, _)
            | OpHandler::DirectAsyncWithSharedState(_, _) => {
                return Err(DispatchError::DirectOp(op_id));
            }
        }
    };
    let outcome = match prepared {
        PreparedOp::Sync(call) => OpOutcome::Value(call(&args)),
        PreparedOp::SyncWithState(call, op_state) => {
            OpOutcome::Value(call(&mut op_state.borrow_mut(), &args))
        }
        PreparedOp::SyncWithSharedState(call, op_state) => OpOutcome::Value(call(op_state, &args)),
        PreparedOp::Async(id, call, lazy) => finish_async(state, id, call(args), lazy),
        PreparedOp::AsyncWithState(id, call, op_state, lazy) => {
            let future = call(&mut op_state.borrow_mut(), args);
            finish_async(state, id, future, lazy)
        }
        PreparedOp::AsyncWithSharedState(id, call, op_state, lazy) => {
            finish_async(state, id, call(op_state, args), lazy)
        }
    };
    Ok(outcome)
}

fn finish_async(
    state: &RefCell<CoreState>,
    promise_id: PromiseId,
    mut future: OpFuture,
    lazy: bool,
) -> OpOutcome {
    if !lazy {
        let mut context = Context::from_waker(Waker::noop());
        if let Poll::Ready(value) = future.as_mut().poll(&mut context) {
            state
                .borrow_mut()
                .queue_settlement(promise_id, SettledValue::Value(value));
            return OpOutcome::Promise(promise_id);
        }
    }
    state
        .borrow_mut()
        .register_pending_op(promise_id, PendingFuture::Value(future));
    OpOutcome::Promise(promise_id)
}

/// Backend-facing description of one op installed into a JS realm.
#[derive(Debug, Clone)]
pub struct InstalledOp {
    id: OpId,
    name: &'static str,
    mode: OpMode,
    mutable_buffer_mask: u64,
    handler: OpHandler,
    dispatcher: OpDispatcher,
}

impl InstalledOp {
    pub(crate) const fn new(id: OpId, decl: &OpDecl, dispatcher: OpDispatcher) -> Self {
        Self {
            id,
            name: decl.name(),
            mode: decl.mode(),
            mutable_buffer_mask: decl.mutable_buffer_mask(),
            handler: decl.handler(),
            dispatcher,
        }
    }

    pub(crate) const fn handler(&self) -> OpHandler {
        self.handler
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

    /// Dispatches this synchronous op with borrowed arguments without allocating an argument `Vec`.
    /// # Errors
    /// Returns [`DispatchError::UnknownOp`] when the op is not registered, or
    /// [`DispatchError::NotSync`] when this op is async or lazy.
    pub fn invoke_sync(&self, args: &[OpValue]) -> Result<OpValue, DispatchError> {
        self.dispatcher.invoke_sync(self.id, args)
    }
}
