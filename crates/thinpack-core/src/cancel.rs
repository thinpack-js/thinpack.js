use std::cell::Cell;
use std::fmt;
use std::pin::pin;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::task::Poll;

use rustc_hash::FxHashMap;
use tokio::sync::{Notify, oneshot};

pub struct CancelTable {
    senders: OnceLock<Mutex<FxHashMap<u32, oneshot::Sender<()>>>>,
}

impl fmt::Debug for CancelTable {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = formatter.debug_struct("CancelTable");
        if let Some(senders) = self.senders.get() {
            if let Ok(senders) = senders.try_lock() {
                return debug.field("pending", &senders.len()).finish();
            }
            return debug.field("pending", &"<locked>").finish();
        }
        debug.field("pending", &0usize).finish()
    }
}

impl Default for CancelTable {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelTable {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            senders: OnceLock::new(),
        }
    }

    fn senders(&self) -> MutexGuard<'_, FxHashMap<u32, oneshot::Sender<()>>> {
        self.senders
            .get_or_init(Default::default)
            .lock()
            .expect("cancel table")
    }

    pub fn register(&self, id: u32) -> oneshot::Receiver<()> {
        let (sender, receiver) = oneshot::channel();
        self.senders().insert(id, sender);
        receiver
    }

    pub fn remove(&self, id: u32) {
        self.senders().remove(&id);
    }

    #[must_use]
    pub fn cancel(&self, id: u32) -> bool {
        let Some(sender) = self.senders().remove(&id) else {
            return false;
        };
        sender.send(()).is_ok()
    }
}

/// Single-threaded cancellation flag paired with a `Notify` waiter.
#[derive(Debug)]
pub struct CancelFlag {
    cancelled: Cell<bool>,
    notify: Notify,
}

impl Default for CancelFlag {
    fn default() -> Self {
        Self::new()
    }
}

impl CancelFlag {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cancelled: Cell::new(false),
            notify: Notify::const_new(),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.set(true);
        self.notify.notify_waiters();
    }

    #[must_use]
    pub const fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }

    #[must_use]
    pub const fn take_cancelled(&self) -> bool {
        self.cancelled.replace(false)
    }

    /// Races `future` against cancellation without clearing the flag.
    ///
    /// Returns `None` if already cancelled or if cancellation fires before
    /// `future` completes.
    pub async fn race<T, F>(&self, future: F) -> Option<T>
    where
        F: Future<Output = T>,
    {
        self.race_inner(future, false).await
    }

    /// Races `future` against a one-shot cancellation, clearing the flag when
    /// cancellation is observed.
    pub async fn race_once<T, F>(&self, future: F) -> Option<T>
    where
        F: Future<Output = T>,
    {
        self.race_inner(future, true).await
    }

    async fn race_inner<T, F>(&self, future: F, clear_on_cancel: bool) -> Option<T>
    where
        F: Future<Output = T>,
    {
        let check = || {
            if clear_on_cancel {
                self.take_cancelled()
            } else {
                self.is_cancelled()
            }
        };
        if check() {
            return None;
        }
        let mut notified = pin!(self.notify.notified());
        notified.as_mut().enable();
        if check() {
            return None;
        }
        let mut future = pin!(future);
        std::future::poll_fn(|cx| {
            if notified.as_mut().poll(cx).is_ready() {
                if clear_on_cancel {
                    self.cancelled.set(false);
                }
                return Poll::Ready(None);
            }
            future.as_mut().poll(cx).map(Some)
        })
        .await
    }
}
