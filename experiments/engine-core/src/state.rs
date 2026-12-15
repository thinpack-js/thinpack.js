use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use crate::extension::{OpDecl, OpHandler};
use crate::op_state::OpState;
use crate::value::{OpError, OpId, OpValue, PromiseId};

pub(crate) type PendingFuture = Pin<Box<dyn Future<Output = SettledOp> + 'static>>;

pub(crate) struct SettledOp {
    pub(crate) promise_id: PromiseId,
    pub(crate) value: OpValue,
}

/// Whether a promise was created by a host `RuntimeCore::invoke` call or by a JS op call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromiseOrigin {
    Host,
    Js,
}

pub(crate) struct PromiseState {
    pub(crate) refed: bool,
    pub(crate) origin: PromiseOrigin,
}

pub(crate) struct PendingOp {
    pub(crate) promise_id: PromiseId,
    pub(crate) future: PendingFuture,
}

/// Shared mutable core state reachable from both the host-facing [`crate::RuntimeCore`]
/// and the backend-facing [`crate::OpDispatcher`].
///
/// The single-threaded prototype shares this through `Rc<RefCell<_>>`; borrows are only
/// held for short state transitions and never across handler calls, backend calls or
/// await points.
pub(crate) struct CoreState {
    pub(crate) ops: Vec<OpDecl>,
    pub(crate) op_ids: HashMap<&'static str, OpId>,
    pub(crate) op_state: OpState,
    pub(crate) next_promise_id: u32,
    pub(crate) pending_promises: HashMap<PromiseId, PromiseState>,
    pub(crate) pending_ops: Vec<PendingOp>,
    pub(crate) queued_settlements: VecDeque<SettledOp>,
    pub(crate) host_results: HashMap<PromiseId, Result<OpValue, OpError>>,
}

impl CoreState {
    pub(crate) fn new() -> Self {
        Self {
            ops: Vec::new(),
            op_ids: HashMap::new(),
            op_state: OpState::new(),
            next_promise_id: 0,
            pending_promises: HashMap::new(),
            pending_ops: Vec::new(),
            queued_settlements: VecDeque::new(),
            host_results: HashMap::new(),
        }
    }

    pub(crate) fn handler(&self, op_id: OpId) -> Option<OpHandler> {
        usize::try_from(op_id.0)
            .ok()
            .and_then(|index| self.ops.get(index))
            .map(OpDecl::handler)
    }

    pub(crate) fn allocate_promise(&mut self, origin: PromiseOrigin) -> PromiseId {
        let id = PromiseId(self.next_promise_id);
        self.next_promise_id = self
            .next_promise_id
            .checked_add(1)
            .expect("promise id space exhausted");
        self.pending_promises.insert(
            id,
            PromiseState {
                refed: true,
                origin,
            },
        );
        id
    }

    pub(crate) fn register_pending_op(&mut self, promise_id: PromiseId, future: PendingFuture) {
        self.pending_ops.push(PendingOp { promise_id, future });
    }

    /// Removes and drops a pending op's driver future.
    pub(crate) fn remove_pending_op(&mut self, promise_id: PromiseId) {
        if let Some(index) = self
            .pending_ops
            .iter()
            .position(|op| op.promise_id == promise_id)
        {
            drop(self.pending_ops.swap_remove(index));
        }
    }

    /// Polls pending ops once, returning the first completed driver future.
    ///
    /// A ready future is removed and dropped before returning. Remaining futures are
    /// polled with the same waker until one completes or all are pending.
    pub(crate) fn poll_pending_ops(&mut self, cx: &mut Context<'_>) -> Poll<Option<SettledOp>> {
        if self.pending_ops.is_empty() {
            return Poll::Ready(None);
        }
        let mut index = 0;
        while index < self.pending_ops.len() {
            match self.pending_ops[index].future.as_mut().poll(cx) {
                Poll::Ready(settled) => {
                    drop(self.pending_ops.swap_remove(index));
                    return Poll::Ready(Some(settled));
                }
                Poll::Pending => index += 1,
            }
        }
        Poll::Pending
    }

    /// Marks a promise settled and queues delivery to the backend.
    ///
    /// The backend delivery itself is performed by `RuntimeCore` after the current
    /// backend call returns, so JS callbacks can dispatch ops without re-entering the
    /// backend recursively. Settlements of host-invoked promises are retained for
    /// [`RuntimeCore::take_promise_result`](crate::RuntimeCore::take_promise_result).
    pub(crate) fn queue_settlement(&mut self, settled: SettledOp) {
        let promise_state = self.pending_promises.remove(&settled.promise_id);
        if matches!(
            promise_state.map(|state| state.origin),
            Some(PromiseOrigin::Host)
        ) {
            let result = match &settled.value {
                OpValue::Error(error) => Err(error.clone()),
                value => Ok(value.clone()),
            };
            self.host_results.insert(settled.promise_id, result);
        }
        self.queued_settlements.push_back(settled);
    }

    pub(crate) fn take_queued_settlement(&mut self) -> Option<SettledOp> {
        self.queued_settlements.pop_front()
    }

    pub(crate) fn has_refed_promise(&self) -> bool {
        self.pending_promises.values().any(|state| state.refed)
    }

    /// Cancels a pending promise, dropping its driver future and queuing an
    /// `AbortError` settlement.
    ///
    /// Returns `false` when the promise id is unknown or already settled, leaving
    /// all other pending ops untouched.
    pub(crate) fn cancel_promise(&mut self, promise: PromiseId) -> bool {
        if !self.pending_promises.contains_key(&promise) {
            return false;
        }
        self.remove_pending_op(promise);
        self.queue_settlement(SettledOp {
            promise_id: promise,
            value: OpValue::Error(OpError::named("AbortError", "The operation was aborted")),
        });
        true
    }

    /// Updates the loop-keeping ref state of a pending promise.
    ///
    /// Returns `false` when the promise id is unknown or already settled.
    pub(crate) fn set_promise_refed(&mut self, promise: PromiseId, refed: bool) -> bool {
        match self.pending_promises.get_mut(&promise) {
            Some(promise_state) => {
                promise_state.refed = refed;
                true
            }
            None => false,
        }
    }
}

/// Awaits the next completed op future without holding the shared state borrow across
/// await points.
pub(crate) struct NextSettledOp {
    pub(crate) state: Rc<RefCell<CoreState>>,
}

impl Future for NextSettledOp {
    type Output = Option<SettledOp>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut state = this.state.borrow_mut();
        state.poll_pending_ops(cx)
    }
}
