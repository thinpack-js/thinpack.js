use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    future::Future,
    pin::Pin,
    rc::Rc,
    task::{Context, Poll, Waker},
};

use deno_error::JsErrorBox;

use crate::PromiseId;

pub(crate) const ABORT_ERROR_MESSAGE: &str = "The operation was aborted";

pub(crate) fn abort_error() -> JsErrorBox {
    JsErrorBox::new("AbortError", ABORT_ERROR_MESSAGE)
}

pub(crate) struct PendingLazyOp {
    canceled: Cell<bool>,
    drop_future: RefCell<Option<Box<dyn FnOnce()>>>,
    waker: RefCell<Option<Waker>>,
}

impl PendingLazyOp {
    fn new(drop_future: Box<dyn FnOnce()>) -> Self {
        Self {
            canceled: Cell::new(false),
            drop_future: RefCell::new(Some(drop_future)),
            waker: RefCell::new(None),
        }
    }

    pub(crate) fn is_canceled(&self) -> bool {
        self.canceled.get()
    }

    pub(crate) fn cancel(&self) -> bool {
        if self.canceled.replace(true) {
            return false;
        }
        let drop_future = self.drop_future.borrow_mut().take();
        if let Some(drop_future) = drop_future {
            drop_future();
        }
        let waker = self.waker.borrow_mut().take();
        if let Some(waker) = waker {
            waker.wake();
        }
        true
    }
}

#[derive(Default)]
pub(crate) struct PendingLazyOps {
    ops: HashMap<PromiseId, Rc<PendingLazyOp>>,
}

impl PendingLazyOps {
    pub(crate) fn register(&mut self, promise_id: PromiseId, op: Rc<PendingLazyOp>) {
        self.ops.insert(promise_id, op);
    }

    pub(crate) fn get(&self, promise_id: PromiseId) -> Option<Rc<PendingLazyOp>> {
        self.ops.get(&promise_id).cloned()
    }

    pub(crate) fn remove(&mut self, promise_id: PromiseId) -> Option<Rc<PendingLazyOp>> {
        self.ops.remove(&promise_id)
    }

    /// Number of pending async ops that have not been canceled.
    pub(crate) fn active_len(&self) -> usize {
        self.ops.values().filter(|op| !op.is_canceled()).count()
    }
}

/// Wrap an async op future so it can be canceled and dropped synchronously.
pub(crate) fn cancellable<F: Future + 'static>(
    future: F,
) -> (
    impl Future<Output = Option<F::Output>> + 'static,
    Rc<PendingLazyOp>,
) {
    let slot = Rc::new(RefCell::new(Some(Box::pin(future))));
    let drop_slot = slot.clone();
    let handle = Rc::new(PendingLazyOp::new(Box::new(move || {
        // Drop the captured future (and its resources) as soon as cancellation is
        // requested instead of waiting for the driver's next poll.
        drop(drop_slot.borrow_mut().take());
    })));
    let wrapper = CancellableFuture {
        slot,
        handle: handle.clone(),
    };
    (wrapper, handle)
}

struct CancellableFuture<F: Future> {
    slot: Rc<RefCell<Option<Pin<Box<F>>>>>,
    handle: Rc<PendingLazyOp>,
}

impl<F: Future> Future for CancellableFuture<F> {
    type Output = Option<F::Output>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if self.handle.is_canceled() {
            drop(self.slot.borrow_mut().take());
            return Poll::Ready(None);
        }
        *self.handle.waker.borrow_mut() = Some(cx.waker().clone());
        let mut slot = self.slot.borrow_mut();
        let Some(future) = slot.as_mut() else {
            return Poll::Ready(None);
        };
        match future.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(output) => {
                *slot = None;
                *self.handle.waker.borrow_mut() = None;
                Poll::Ready(Some(output))
            }
        }
    }
}
