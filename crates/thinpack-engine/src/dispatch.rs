use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use crate::backend::CoreError;
use crate::extension::{OpDecl, OpFuture, OpHandler, OpMode};
use crate::runtime::OpOutcome;
use crate::state::{CoreState, PendingFuture, PromiseOrigin, SettledOp};
use crate::value::{OpId, OpValue, PromiseId};

/// Failure while dispatching an op through an [`OpDispatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchError {
    /// No op is registered for this id.
    UnknownOp(OpId),
}

impl DispatchError {
    pub(crate) const fn into_core<E>(self) -> CoreError<E> {
        match self {
            Self::UnknownOp(id) => CoreError::UnknownOp(id),
        }
    }
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownOp(id) => write!(f, "op {} is not registered", id.0),
        }
    }
}

impl std::error::Error for DispatchError {}

/// Cloneable handle for invoking registered ops from a backend callback.
///
/// Dispatch only touches shared core state. Sync ops run immediately; async/lazy ops
/// allocate a promise id, create the future, and either queue an immediate settlement
/// or register the future with the core. It never calls back into the backend, so it
/// is safe to invoke while the backend holds its runtime lock or is executing JS.
#[derive(Clone)]
pub struct OpDispatcher {
    state: Rc<RefCell<CoreState>>,
}

impl fmt::Debug for OpDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpDispatcher").finish_non_exhaustive()
    }
}

impl OpDispatcher {
    pub(crate) const fn new(state: Rc<RefCell<CoreState>>) -> Self {
        Self { state }
    }

    /// Dispatches an op with engine-neutral arguments from a JavaScript callback.
    ///
    /// # Errors
    ///
    /// Returns [`DispatchError::UnknownOp`] when `op_id` is not registered.
    pub fn invoke(&self, op_id: OpId, args: Vec<OpValue>) -> Result<OpOutcome, DispatchError> {
        self.invoke_with_origin(op_id, args, PromiseOrigin::Js)
    }

    /// Cancels a pending op promise from backend-shared state.
    ///
    /// Drops the driver future synchronously, clears the promise's pending/ref state
    /// and queues an `AbortError` settlement for delivery through the normal
    /// `RuntimeCore` flush after the current backend call returns. This method never
    /// calls back into the backend. Returns `false` when the promise id is unknown or
    /// already settled.
    #[must_use]
    pub fn cancel_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().cancel_promise(promise)
    }

    /// Keeps a pending op promise refed from backend-shared state.
    ///
    /// Returns `false` when the promise id is unknown or already settled.
    #[must_use]
    pub fn ref_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().set_promise_refed(promise, true)
    }

    /// Drops the loop-keeping ref on a pending op promise from backend-shared state.
    ///
    /// Returns `false` when the promise id is unknown or already settled.
    #[must_use]
    pub fn unref_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().set_promise_refed(promise, false)
    }

    /// Dispatches an op from the host, marking any promise as host-owned.
    pub(crate) fn invoke_from_host(
        &self,
        op_id: OpId,
        args: Vec<OpValue>,
    ) -> Result<OpOutcome, DispatchError> {
        self.invoke_with_origin(op_id, args, PromiseOrigin::Host)
    }

    fn invoke_with_origin(
        &self,
        op_id: OpId,
        args: Vec<OpValue>,
        origin: PromiseOrigin,
    ) -> Result<OpOutcome, DispatchError> {
        let handler = self
            .state
            .borrow()
            .handler(op_id)
            .ok_or(DispatchError::UnknownOp(op_id))?;
        match handler {
            OpHandler::Sync(handler) => Ok(OpOutcome::Value(handler(&args))),
            OpHandler::SyncWithState(handler) => {
                let value = {
                    let mut state = self.state.borrow_mut();
                    handler(&mut state.op_state, &args)
                };
                Ok(OpOutcome::Value(value))
            }
            OpHandler::Async { call, lazy } => {
                let promise_id = self.state.borrow_mut().allocate_promise(origin);
                let value_future = call(args);
                Ok(self.finish_async(promise_id, value_future, lazy))
            }
            OpHandler::AsyncWithState { call, lazy } => {
                let (promise_id, value_future) = {
                    let mut state = self.state.borrow_mut();
                    let promise_id = state.allocate_promise(origin);
                    let value_future = call(&mut state.op_state, args);
                    (promise_id, value_future)
                };
                Ok(self.finish_async(promise_id, value_future, lazy))
            }
        }
    }

    fn finish_async(&self, promise_id: PromiseId, value_future: OpFuture, lazy: bool) -> OpOutcome {
        let mut future: PendingFuture = Box::pin(async move {
            SettledOp {
                promise_id,
                value: value_future.await,
            }
        });

        if !lazy {
            let mut context = Context::from_waker(Waker::noop());
            if let Poll::Ready(settled) = future.as_mut().poll(&mut context) {
                self.state.borrow_mut().queue_settlement(settled);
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
#[derive(Clone)]
pub struct InstalledOp {
    id: OpId,
    name: &'static str,
    mode: OpMode,
    dispatcher: OpDispatcher,
}

impl InstalledOp {
    pub(crate) const fn new(id: OpId, decl: &OpDecl, dispatcher: OpDispatcher) -> Self {
        Self {
            id,
            name: decl.name(),
            mode: decl.mode(),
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

    /// Returns the shared dispatcher handle.
    #[must_use]
    pub const fn dispatcher(&self) -> &OpDispatcher {
        &self.dispatcher
    }

    /// Dispatches this op with engine-neutral arguments.
    ///
    /// # Errors
    ///
    /// Returns [`DispatchError::UnknownOp`] when the op is no longer registered.
    pub fn invoke(&self, args: Vec<OpValue>) -> Result<OpOutcome, DispatchError> {
        self.dispatcher.invoke(self.id, args)
    }
}

impl fmt::Debug for InstalledOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InstalledOp")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}
