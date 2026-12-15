//! Shared child-process polling for the integration test runners.

use std::thread;
use std::time::Duration;

/// Exponential delay between `Child::try_wait` polls: short-lived children are
/// noticed within a millisecond, while long-lived ones back off to the previous
/// 25 ms ceiling instead of spinning.
pub(super) struct PollDelay {
    next: Duration,
}

impl PollDelay {
    const INITIAL: Duration = Duration::from_millis(1);
    const MAX: Duration = Duration::from_millis(25);

    pub(super) const fn new() -> Self {
        Self {
            next: Self::INITIAL,
        }
    }

    pub(super) fn sleep(&mut self) {
        thread::sleep(self.next);
        self.next = (self.next * 2).min(Self::MAX);
    }
}
