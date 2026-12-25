use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Wake, Waker};

use rustc_hash::FxHashMap;

use crate::error::JsError;
use crate::extension::{DirectOpFuture, DirectOpOutput, OpDecl, OpHandler};
use crate::op_state::OpState;
use crate::value::{OpId, OpValue, PromiseId};

pub(crate) struct SettledOp {
    pub(crate) promise_id: PromiseId,
    pub(crate) value: Result<DirectOpOutput, JsError>,
    pub(crate) host: bool,
}

pub(crate) struct PromiseState {
    pub(crate) refed: bool,
    pub(crate) host: bool,
}

#[derive(Default)]
struct ReadyQueue {
    /// Slot indices whose futures have been woken and should be polled.
    ready: Vec<usize>,
    /// Outer event-loop task waker to notify when any slot becomes ready.
    task_waker: Option<Waker>,
}

struct SlotWaker {
    slot: usize,
    /// Deduplicates repeated wakes for the same slot before it is polled.
    queued: AtomicBool,
    queue: Arc<Mutex<ReadyQueue>>,
}

impl Wake for SlotWaker {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        if !self.queued.swap(true, Ordering::AcqRel) {
            let task_waker = {
                let mut guard = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                guard.ready.push(self.slot);
                guard.task_waker.take()
            };
            if let Some(waker) = task_waker {
                waker.wake();
            }
        }
    }
}

struct ActiveOp {
    promise_id: PromiseId,
    future: DirectOpFuture,
}

struct PendingSlot {
    active: Option<ActiveOp>,
    slot_waker: Arc<SlotWaker>,
    waker: Waker,
}

pub(crate) struct CoreState {
    pub(crate) ops: Vec<OpDecl>,
    pub(crate) op_ids: FxHashMap<&'static str, OpId>,
    pub(crate) op_state: Rc<RefCell<OpState>>,
    pub(crate) next_promise_id: u32,
    pub(crate) pending_promises: FxHashMap<PromiseId, PromiseState>,
    refed_promises: usize,
    pending_slots: Vec<PendingSlot>,
    free_slots: Vec<usize>,
    promise_to_slot: FxHashMap<PromiseId, usize>,
    ready_queue: Arc<Mutex<ReadyQueue>>,
    ready_scratch: Vec<usize>,
    pub(crate) queued_settlements: VecDeque<SettledOp>,
    pub(crate) host_results: FxHashMap<PromiseId, Result<OpValue, JsError>>,
}

impl CoreState {
    pub(crate) fn new(op_state: Rc<RefCell<OpState>>) -> Self {
        Self {
            ops: Vec::new(),
            op_ids: FxHashMap::default(),
            op_state,
            next_promise_id: 0,
            pending_promises: FxHashMap::default(),
            refed_promises: 0,
            pending_slots: Vec::new(),
            free_slots: Vec::new(),
            promise_to_slot: FxHashMap::default(),
            ready_queue: Arc::new(Mutex::new(ReadyQueue::default())),
            ready_scratch: Vec::new(),
            queued_settlements: VecDeque::new(),
            host_results: FxHashMap::default(),
        }
    }

    pub(crate) fn handler(&self, op_id: OpId) -> Option<OpHandler> {
        let index = usize::try_from(op_id.0).ok()?;
        self.ops.get(index).map(OpDecl::handler)
    }

    pub(crate) fn allocate_promise(&mut self, host: bool) -> PromiseId {
        let id = PromiseId(self.next_promise_id);
        self.next_promise_id = self
            .next_promise_id
            .checked_add(1)
            .expect("promise id space exhausted");
        self.pending_promises
            .insert(id, PromiseState { refed: true, host });
        self.refed_promises += 1;
        id
    }

    pub(crate) fn register_pending_op(&mut self, promise_id: PromiseId, future: DirectOpFuture) {
        let slot = if let Some(slot) = self.free_slots.pop() {
            slot
        } else {
            let slot = self.pending_slots.len();
            let slot_waker = Arc::new(SlotWaker {
                slot,
                queued: AtomicBool::new(false),
                queue: Arc::clone(&self.ready_queue),
            });
            let waker = Waker::from(Arc::clone(&slot_waker));
            self.pending_slots.push(PendingSlot {
                active: None,
                slot_waker,
                waker,
            });
            slot
        };
        let entry = &mut self.pending_slots[slot];
        entry.active = Some(ActiveOp { promise_id, future });
        self.promise_to_slot.insert(promise_id, slot);
        if !entry.slot_waker.queued.swap(true, Ordering::AcqRel) {
            let mut guard = self
                .ready_queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.ready.push(slot);
        }
    }

    pub(crate) fn has_pending_ops(&self) -> bool {
        !self.promise_to_slot.is_empty()
    }

    pub(crate) fn poll_pending_ops(&mut self, cx: &Context<'_>) -> Poll<bool> {
        if self.promise_to_slot.is_empty() {
            return Poll::Ready(false);
        }
        self.ready_scratch.clear();
        {
            let mut guard = self
                .ready_queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            // Store the outer task waker under the same lock before draining
            // `ready` so any concurrent wake either appears in `ready_scratch`
            // now or wakes `cx.waker()` immediately.
            if !guard
                .task_waker
                .as_ref()
                .is_some_and(|waker| waker.will_wake(cx.waker()))
            {
                guard.task_waker = Some(cx.waker().clone());
            }
            std::mem::swap(&mut guard.ready, &mut self.ready_scratch);
        }

        let mut settled_any = false;
        let ready_len = self.ready_scratch.len();
        for index in 0..ready_len {
            let slot = self.ready_scratch[index];
            let Some(pending) = self.pending_slots.get_mut(slot) else {
                continue;
            };
            // Clear `queued` BEFORE polling so wakes triggered during `poll`
            // (including self-wakes like `yield_now`) re-enqueue the slot.
            pending.slot_waker.queued.store(false, Ordering::Release);
            let Some(active) = pending.active.as_mut() else {
                continue;
            };
            let mut slot_cx = Context::from_waker(&pending.waker);
            if let Poll::Ready(value) = active.future.as_mut().poll(&mut slot_cx) {
                let promise_id = active.promise_id;
                pending.active = None;
                self.free_slots.push(slot);
                self.promise_to_slot.remove(&promise_id);
                self.queue_settlement(promise_id, value);
                settled_any = true;
            }
        }
        self.ready_scratch.clear();

        if settled_any {
            Poll::Ready(true)
        } else {
            Poll::Pending
        }
    }

    pub(crate) fn queue_settlement(
        &mut self,
        promise_id: PromiseId,
        value: Result<DirectOpOutput, JsError>,
    ) {
        let host = if let Some(state) = self.pending_promises.remove(&promise_id) {
            if state.refed {
                self.refed_promises -= 1;
            }
            state.host
        } else {
            false
        };
        self.queued_settlements.push_back(SettledOp {
            promise_id,
            value,
            host,
        });
    }

    pub(crate) const fn has_refed_promise(&self) -> bool {
        self.refed_promises != 0
    }

    pub(crate) fn cancel_promise(&mut self, promise: PromiseId) -> bool {
        if !self.pending_promises.contains_key(&promise) {
            return false;
        }
        if let Some(slot) = self.promise_to_slot.remove(&promise) {
            drop(self.pending_slots[slot].active.take());
            self.free_slots.push(slot);
        }
        self.queue_settlement(
            promise,
            Err(JsError::new("AbortError", "The operation was aborted")),
        );
        true
    }

    pub(crate) fn set_promise_refed(&mut self, promise: PromiseId, refed: bool) -> bool {
        let Some(state) = self.pending_promises.get_mut(&promise) else {
            return false;
        };
        if state.refed != refed {
            state.refed = refed;
            if refed {
                self.refed_promises += 1;
            } else {
                self.refed_promises -= 1;
            }
        }
        true
    }
}

impl fmt::Debug for CoreState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CoreState").finish_non_exhaustive()
    }
}
