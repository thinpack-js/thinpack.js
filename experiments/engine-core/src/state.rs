use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use futures::stream::{FuturesUnordered, StreamExt};

use crate::extension::{OpDecl, OpHandler};
use crate::value::{OpId, OpValue, PromiseId};

pub(crate) type PendingFuture = Pin<Box<dyn Future<Output = SettledOp> + 'static>>;

pub(crate) struct SettledOp {
    pub(crate) promise_id: PromiseId,
    pub(crate) value: OpValue,
}

pub(crate) struct PromiseState {
    pub(crate) refed: bool,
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
    pub(crate) next_promise_id: u32,
    pub(crate) pending_promises: HashMap<PromiseId, PromiseState>,
    pub(crate) pending_ops: FuturesUnordered<PendingFuture>,
    pub(crate) queued_settlements: VecDeque<SettledOp>,
}

impl CoreState {
    pub(crate) fn new() -> Self {
        Self {
            ops: Vec::new(),
            op_ids: HashMap::new(),
            next_promise_id: 0,
            pending_promises: HashMap::new(),
            pending_ops: FuturesUnordered::new(),
            queued_settlements: VecDeque::new(),
        }
    }

    pub(crate) fn handler(&self, op_id: OpId) -> Option<OpHandler> {
        usize::try_from(op_id.0)
            .ok()
            .and_then(|index| self.ops.get(index))
            .map(OpDecl::handler)
    }

    pub(crate) fn allocate_promise(&mut self) -> PromiseId {
        let id = PromiseId(self.next_promise_id);
        self.next_promise_id = self
            .next_promise_id
            .checked_add(1)
            .expect("promise id space exhausted");
        self.pending_promises
            .insert(id, PromiseState { refed: true });
        id
    }

    /// Marks a promise settled and queues delivery to the backend.
    ///
    /// The backend delivery itself is performed by `RuntimeCore` after the current
    /// backend call returns, so JS callbacks can dispatch ops without re-entering the
    /// backend recursively.
    pub(crate) fn queue_settlement(&mut self, settled: SettledOp) {
        self.pending_promises.remove(&settled.promise_id);
        self.queued_settlements.push_back(settled);
    }

    pub(crate) fn take_queued_settlement(&mut self) -> Option<SettledOp> {
        self.queued_settlements.pop_front()
    }

    pub(crate) fn has_refed_promise(&self) -> bool {
        self.pending_promises.values().any(|state| state.refed)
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
        state.pending_ops.poll_next_unpin(cx)
    }
}
