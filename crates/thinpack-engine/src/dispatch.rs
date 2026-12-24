use std::cell::RefCell;
use std::rc::Rc;

use crate::extension::{OpDecl, OpHandler};
use crate::state::CoreState;
use crate::value::PromiseId;

/// Cloneable handle for promise lifecycle controls invoked from backend callbacks
/// without re-entering the JS runtime.
#[derive(Debug, Clone)]
pub(crate) struct OpDispatcher {
    state: Rc<RefCell<CoreState>>,
}

impl OpDispatcher {
    pub(crate) const fn new(state: Rc<RefCell<CoreState>>) -> Self {
        Self { state }
    }

    pub(crate) fn core_state(&self) -> Rc<RefCell<CoreState>> {
        Rc::clone(&self.state)
    }

    /// Cancels a pending op promise synchronously, queuing an `AbortError` settlement for
    /// the core to flush; returns `false` for unknown or settled ids.
    #[must_use]
    pub(crate) fn cancel_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().cancel_promise(promise)
    }

    /// Keeps a pending op promise refed; returns `false` when unknown or settled.
    #[must_use]
    pub(crate) fn ref_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().set_promise_refed(promise, true)
    }

    /// Drops the loop-keeping ref on a pending op promise; `false` if unknown or settled.
    #[must_use]
    pub(crate) fn unref_promise(&self, promise: PromiseId) -> bool {
        self.state.borrow_mut().set_promise_refed(promise, false)
    }
}

/// Backend-facing description of one op installed into a JS realm.
#[derive(Debug, Clone)]
pub(crate) struct InstalledOp {
    name: &'static str,
    handler: OpHandler,
    dispatcher: OpDispatcher,
}

impl InstalledOp {
    pub(crate) const fn new(decl: &OpDecl, dispatcher: OpDispatcher) -> Self {
        Self {
            name: decl.name(),
            handler: decl.handler(),
            dispatcher,
        }
    }

    pub(crate) const fn handler(&self) -> OpHandler {
        self.handler
    }

    /// Returns the JavaScript-visible op name.
    #[must_use]
    pub(crate) const fn name(&self) -> &'static str {
        self.name
    }

    /// Returns the shared dispatcher handle.
    #[must_use]
    pub(crate) const fn dispatcher(&self) -> &OpDispatcher {
        &self.dispatcher
    }
}
