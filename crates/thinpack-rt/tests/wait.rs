//! Shared child-process polling and output collection for the integration test runners.

use std::io;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

pub(super) struct CapturedRun {
    pub(super) status: ExitStatus,
    pub(super) timed_out: bool,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

pub(super) fn wait_for_output(
    mut child: Child,
    stdout: thread::JoinHandle<io::Result<String>>,
    stderr: thread::JoinHandle<io::Result<String>>,
    timeout: Duration,
    label: &str,
) -> Result<CapturedRun, String> {
    let pid = child.id();
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        super::kill_process_group(pid);
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!(
            "timeout of {} ms is too large",
            timeout.as_millis()
        ));
    };
    let mut timed_out = false;
    let mut poll = PollDelay::new();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => return Err(format!("cannot wait for {label}: {error}")),
        }
        if Instant::now() >= deadline {
            timed_out = true;
            super::kill_process_group(pid);
            if let Err(error) = child.kill() {
                return Err(format!("cannot kill timed-out {label}: {error}"));
            }
            match child.wait() {
                Ok(status) => break status,
                Err(error) => return Err(format!("cannot reap timed-out {label}: {error}")),
            }
        }
        poll.sleep();
    };

    // A successful primary can leave workers behind. They inherit the pipes,
    // so the reader threads would block forever without this cleanup.
    if !timed_out {
        super::kill_process_group(pid);
    }

    Ok(CapturedRun {
        status,
        timed_out,
        stdout: super::read(stdout),
        stderr: super::read(stderr),
    })
}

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
