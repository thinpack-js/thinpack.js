use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt;
use std::rc::Rc;
use std::task::{Context, Poll};

use rustc_hash::FxHashMap;

use crate::error::JsError;
#[cfg(test)]
use crate::extension::OpFuture;
use crate::extension::{DirectOpFuture, DirectOpOutput, OpDecl, OpHandler};
use crate::op_state::OpState;
use crate::value::{OpId, OpValue, PromiseId};

pub(crate) enum SettledValue {
    #[cfg(test)]
    Value(OpValue),
    Direct(Result<DirectOpOutput, JsError>),
}

pub(crate) struct SettledOp {
    pub(crate) promise_id: PromiseId,
    pub(crate) value: SettledValue,
    pub(crate) host: bool,
}

pub(crate) struct PromiseState {
    pub(crate) refed: bool,
    pub(crate) host: bool,
}

pub(crate) enum PendingFuture {
    #[cfg(test)]
    Value(OpFuture),
    Direct(DirectOpFuture),
}

pub(crate) struct PendingOp {
    pub(crate) promise_id: PromiseId,
    pub(crate) future: PendingFuture,
}

pub(crate) struct CoreState {
    pub(crate) ops: Vec<OpDecl>,
    pub(crate) op_ids: FxHashMap<&'static str, OpId>,
    pub(crate) op_state: Rc<RefCell<OpState>>,
    pub(crate) next_promise_id: u32,
    pub(crate) pending_promises: FxHashMap<PromiseId, PromiseState>,
    refed_promises: usize,
    pub(crate) pending_ops: Vec<PendingOp>,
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
            pending_ops: Vec::new(),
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

    pub(crate) fn register_pending_op(&mut self, promise_id: PromiseId, future: PendingFuture) {
        self.pending_ops.push(PendingOp { promise_id, future });
    }

    pub(crate) fn poll_pending_ops(&mut self, cx: &mut Context<'_>) -> Poll<bool> {
        if self.pending_ops.is_empty() {
            return Poll::Ready(false);
        }
        let mut settled_any = false;
        let mut index = 0;
        while index < self.pending_ops.len() {
            #[cfg(test)]
            let polled = match &mut self.pending_ops[index].future {
                PendingFuture::Value(future) => future.as_mut().poll(cx).map(SettledValue::Value),
                PendingFuture::Direct(future) => future.as_mut().poll(cx).map(SettledValue::Direct),
            };
            #[cfg(not(test))]
            let polled = {
                let PendingFuture::Direct(future) = &mut self.pending_ops[index].future;
                future.as_mut().poll(cx).map(SettledValue::Direct)
            };
            if let Poll::Ready(value) = polled {
                let op = self.pending_ops.swap_remove(index);
                self.queue_settlement(op.promise_id, value);
                settled_any = true;
            } else {
                index += 1;
            }
        }
        if settled_any {
            Poll::Ready(true)
        } else {
            Poll::Pending
        }
    }

    pub(crate) fn queue_settlement(&mut self, promise_id: PromiseId, value: SettledValue) {
        let host = if let Some(state) = self.pending_promises.remove(&promise_id) {
            if state.refed {
                self.refed_promises -= 1;
            }
            #[cfg(test)]
            if state.host
                && let SettledValue::Value(ref op_value) = value
            {
                let result = match op_value {
                    OpValue::Error(error) => Err((**error).clone()),
                    val => Ok(val.clone()),
                };
                self.host_results.insert(promise_id, result);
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
        if let Some(index) = self
            .pending_ops
            .iter()
            .position(|op| op.promise_id == promise)
        {
            drop(self.pending_ops.swap_remove(index));
        }
        self.queue_settlement(
            promise,
            SettledValue::Direct(Err(JsError::new("AbortError", "The operation was aborted"))),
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
