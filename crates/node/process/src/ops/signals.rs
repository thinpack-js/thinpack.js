//! OS signal delivery for `process.on('SIG…')` listeners.
//!
//! On Unix, the OS handler only writes the signal number to a non-blocking
//! self-pipe. A background reader forwards each number to the per-runtime watch
//! tokens, so JavaScript and allocations stay out of the signal handler and the
//! runtime's event loop wakes through its ordinary pending-op machinery.
//!
//! On Windows, a lazily installed `SetConsoleCtrlHandler` callback runs on an
//! OS-managed thread and forwards `CTRL_C_EVENT` (`SIGINT`), `CTRL_BREAK_EVENT`
//! (`SIGBREAK`), and `CTRL_CLOSE_EVENT` (`SIGHUP`) to active watch tokens.

use thinpack_ops::op2;
#[cfg(any(unix, windows))]
use thinpack_ops::{JsErrorBox, OpState};

#[cfg(any(unix, windows))]
use std::cell::RefCell;
#[cfg(any(unix, windows))]
use std::collections::{HashMap, HashSet};
#[cfg(any(unix, windows))]
use std::rc::Rc;

#[cfg(any(unix, windows))]
use thinpack_core::IsMainIsolate;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

#[cfg(any(unix, windows))]
#[derive(Default)]
struct SignalRuntime {
    tokens: HashSet<u32>,
    receivers: HashMap<u32, tokio::sync::mpsc::UnboundedReceiver<i32>>,
}

#[cfg(any(unix, windows))]
impl SignalRuntime {
    fn register(&mut self, token: u32, receiver: tokio::sync::mpsc::UnboundedReceiver<i32>) {
        self.tokens.insert(token);
        self.receivers.insert(token, receiver);
    }

    fn close(&mut self, token: u32) {
        if self.tokens.remove(&token) {
            self.receivers.remove(&token);
            platform::close(token);
        }
    }
}

#[cfg(any(unix, windows))]
impl Drop for SignalRuntime {
    fn drop(&mut self) {
        for token in self.tokens.drain() {
            platform::close(token);
        }
    }
}

#[cfg(any(unix, windows))]
fn signal_runtime(state: &mut OpState) -> &mut SignalRuntime {
    if state.get_mut::<SignalRuntime>().is_none() {
        let _ = state.put(SignalRuntime::default());
    }
    state
        .get_mut::<SignalRuntime>()
        .expect("signal runtime was just inserted")
}

/// Opens a watch token for a catchable signal.
///
/// Token `0` means native signal delivery is unavailable for this signal,
/// platform, or isolate (worker threads do not receive process signals, like Node).
#[cfg(any(unix, windows))]
#[op2]
pub(crate) fn op_process_signal_open(
    state: &mut OpState,
    #[smi] signal: i32,
) -> Result<u32, JsErrorBox> {
    if !state
        .try_borrow::<IsMainIsolate>()
        .is_none_or(|main| main.0)
    {
        return Ok(0);
    }
    let Some((token, receiver)) =
        platform::open(signal).map_err(|error| JsErrorBox::generic(error.to_string()))?
    else {
        return Ok(0);
    };
    signal_runtime(state).register(token, receiver);
    Ok(token)
}

#[cfg(not(any(unix, windows)))]
#[op2]
pub(crate) fn op_process_signal_open(#[smi] _signal: i32) -> u32 {
    0
}

/// Waits for the next signal delivered to `token`, returning `0` after close.
#[cfg(any(unix, windows))]
#[op2(async(lazy))]
pub(crate) async fn op_process_signal_wait(state: Rc<RefCell<OpState>>, #[smi] token: u32) -> i32 {
    let Some(mut receiver) = ({
        let mut state = state.borrow_mut();
        state
            .get_mut::<SignalRuntime>()
            .and_then(|runtime| runtime.receivers.remove(&token))
    }) else {
        return 0;
    };
    let signal = receiver.recv().await.unwrap_or(0);
    let mut state = state.borrow_mut();
    if let Some(runtime) = state.get_mut::<SignalRuntime>()
        && runtime.tokens.contains(&token)
    {
        runtime.receivers.insert(token, receiver);
    }
    signal
}

#[cfg(not(any(unix, windows)))]
#[op2]
pub(crate) fn op_process_signal_wait(#[smi] _token: u32) -> i32 {
    0
}

/// Stops a watch token and restores the previous OS action for its signal once
/// the last token for that signal closes.
#[cfg(any(unix, windows))]
#[op2]
pub(crate) fn op_process_signal_close(state: &mut OpState, #[smi] token: u32) {
    if let Some(runtime) = state.get_mut::<SignalRuntime>() {
        runtime.close(token);
    }
}

#[cfg(not(any(unix, windows)))]
#[op2]
pub(crate) fn op_process_signal_close(#[smi] _token: u32) {}

#[cfg(unix)]
mod unix {
    use std::collections::HashMap;
    use std::io;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
    use std::sync::{LazyLock, Mutex, PoisonError};
    use std::thread;

    use libc::{c_int, c_void, sigaction, siginfo_t};
    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

    const MAX_SIGNAL: usize = 128;

    static PREVIOUS_HANDLERS: [AtomicUsize; MAX_SIGNAL] =
        [const { AtomicUsize::new(0) }; MAX_SIGNAL];
    static PREVIOUS_FLAGS: [AtomicI32; MAX_SIGNAL] = [const { AtomicI32::new(0) }; MAX_SIGNAL];
    static WRITE_FD: AtomicI32 = AtomicI32::new(-1);
    static PIPE_INIT: Mutex<()> = Mutex::new(());

    struct InstalledSignal {
        saved: sigaction,
        count: usize,
        /// Another handler (such as tokio's SIGCHLD hook) replaced our action
        /// while our action stayed chained underneath it.
        buried: bool,
    }

    struct SignalToken {
        signal: c_int,
        sender: UnboundedSender<c_int>,
    }

    struct SignalHub {
        next_token: u32,
        installed: HashMap<c_int, InstalledSignal>,
        tokens: HashMap<u32, SignalToken>,
    }

    static HUB: LazyLock<Mutex<SignalHub>> = LazyLock::new(|| {
        Mutex::new(SignalHub {
            next_token: 0,
            installed: HashMap::new(),
            tokens: HashMap::new(),
        })
    });

    fn lock_hub() -> std::sync::MutexGuard<'static, SignalHub> {
        HUB.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn open(signal: c_int) -> io::Result<Option<(u32, UnboundedReceiver<c_int>)>> {
        signal_index(signal)?;
        ensure_pipe()?;
        let mut hub = lock_hub();
        if let Some(installed) = hub.installed.get_mut(&signal) {
            if installed.buried && current_action(signal)? == our_handler() {
                installed.buried = false;
            }
        } else {
            let saved = install_handler(signal)?;
            hub.installed.insert(
                signal,
                InstalledSignal {
                    saved,
                    count: 0,
                    buried: false,
                },
            );
        }
        let token = hub
            .next_token
            .checked_add(1)
            .expect("signal token space exhausted");
        hub.next_token = token;
        let (sender, receiver) = unbounded_channel();
        if let Some(installed) = hub.installed.get_mut(&signal) {
            installed.count += 1;
        }
        hub.tokens.insert(token, SignalToken { signal, sender });
        Ok(Some((token, receiver)))
    }

    pub(super) fn close(token: u32) {
        let mut hub = lock_hub();
        let Some(entry) = hub.tokens.remove(&token) else {
            return;
        };
        let last = match hub.installed.get_mut(&entry.signal) {
            Some(installed) => {
                installed.count -= 1;
                installed.count == 0
            }
            None => return,
        };
        if !last {
            return;
        }
        if current_action(entry.signal).is_ok_and(|action| action == our_handler()) {
            let Some(installed) = hub.installed.remove(&entry.signal) else {
                return;
            };
            // SAFETY: `installed.saved` was captured by `sigaction` for this
            // signal before our handler replaced it, and our action is still the
            // current one, so restoring it is valid.
            let _ = unsafe {
                libc::sigaction(
                    entry.signal,
                    &raw const installed.saved,
                    std::ptr::null_mut(),
                )
            };
        } else if let Some(installed) = hub.installed.get_mut(&entry.signal) {
            installed.buried = true;
        }
    }

    fn our_handler() -> usize {
        handle_signal as *const () as usize
    }

    fn current_action(signal: c_int) -> io::Result<usize> {
        // SAFETY: a null new action queries the current action into `current`.
        let mut current: sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: `current` is a valid output slot and a null action only reads.
        if unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut current) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(current.sa_sigaction)
    }

    fn ensure_pipe() -> io::Result<()> {
        if WRITE_FD.load(Ordering::Acquire) >= 0 {
            return Ok(());
        }
        let _guard = PIPE_INIT.lock().unwrap_or_else(PoisonError::into_inner);
        if WRITE_FD.load(Ordering::Acquire) >= 0 {
            return Ok(());
        }
        let (read_fd, write_fd) = create_pipe()?;
        let spawned = thread::Builder::new()
            .name("thinpack-signals".to_owned())
            .spawn(move || read_signals(read_fd));
        if let Err(error) = spawned {
            // SAFETY: both descriptors were created by `create_pipe` above and
            // are owned by this function until the reader thread starts.
            unsafe {
                libc::close(read_fd);
                libc::close(write_fd);
            }
            return Err(error);
        }
        WRITE_FD.store(write_fd, Ordering::Release);
        Ok(())
    }

    fn create_pipe() -> io::Result<(c_int, c_int)> {
        let mut fds: [c_int; 2] = [0; 2];
        // SAFETY: `fds` is a valid two-element array that `pipe` fills on success.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let [read_fd, write_fd] = fds;
        let configured = (|| {
            set_cloexec(read_fd)?;
            set_cloexec(write_fd)?;
            // SAFETY: `fcntl` only inspects the flags of the owned descriptor.
            let flags = unsafe { libc::fcntl(write_fd, libc::F_GETFL) };
            if flags < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `write_fd` is a valid descriptor opened by `pipe`; the
            // write end is non-blocking so a signal handler never blocks.
            if unsafe { libc::fcntl(write_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })();
        if let Err(error) = configured {
            // SAFETY: both descriptors belong to this function on failure.
            unsafe {
                libc::close(read_fd);
                libc::close(write_fd);
            }
            return Err(error);
        }
        Ok((read_fd, write_fd))
    }

    fn set_cloexec(fd: c_int) -> io::Result<()> {
        // SAFETY: `fd` is an open descriptor and `F_SETFD` writes its descriptor flags.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    fn signal_index(signal: c_int) -> io::Result<usize> {
        usize::try_from(signal)
            .ok()
            .filter(|&index| index > 0 && index < MAX_SIGNAL)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid signal"))
    }

    fn install_handler(signal: c_int) -> io::Result<sigaction> {
        let index = signal_index(signal)?;
        // SAFETY: a null new action queries the current action into `previous`.
        let mut previous: sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: `previous` is a valid output slot and a null action only reads.
        if unsafe { libc::sigaction(signal, std::ptr::null(), &raw mut previous) } != 0 {
            return Err(io::Error::last_os_error());
        }
        PREVIOUS_HANDLERS[index].store(previous.sa_sigaction, Ordering::Release);
        PREVIOUS_FLAGS[index].store(previous.sa_flags, Ordering::Release);

        // SAFETY: `sigaction` with all-zero bytes is an empty action, which is
        // immediately initialized below.
        let mut action: sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = our_handler();
        action.sa_flags = libc::SA_RESTART | libc::SA_SIGINFO;
        // SAFETY: `action.sa_mask` is owned by the local action and is zeroed.
        if unsafe { libc::sigemptyset(&raw mut action.sa_mask) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `signal` is valid and `action` has been fully initialized.
        if unsafe { libc::sigaction(signal, &raw const action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(previous)
    }

    extern "C" fn handle_signal(signal: c_int, info: *mut siginfo_t, context: *mut c_void) {
        let saved_errno = errno::errno();
        let fd = WRITE_FD.load(Ordering::Acquire);
        if fd >= 0 {
            loop {
                // SAFETY: `write(2)` is async-signal-safe, `fd` is our non-blocking
                // pipe write end, and `signal` is a live local for the call.
                let written = unsafe {
                    libc::write(fd, (&raw const signal).cast::<c_void>(), size_of::<c_int>())
                };
                if written >= 0 && written.unsigned_abs() == size_of::<c_int>() {
                    break;
                }
                if written < 0 && errno::errno().0 == libc::EINTR {
                    continue;
                }
                break;
            }
        }
        if let Ok(index) = usize::try_from(signal)
            && index < MAX_SIGNAL
        {
            let previous = PREVIOUS_HANDLERS[index].load(Ordering::Acquire);
            if previous != 0 && previous != libc::SIG_DFL && previous != libc::SIG_IGN {
                let flags = PREVIOUS_FLAGS[index].load(Ordering::Acquire);
                if flags & libc::SA_SIGINFO != 0 {
                    type PreviousAction = extern "C" fn(c_int, *mut siginfo_t, *mut c_void);
                    // SAFETY: `previous` was captured from a sigaction installed
                    // with `SA_SIGINFO`, so it has this C signature.
                    let previous: PreviousAction =
                        unsafe { std::mem::transmute::<usize, PreviousAction>(previous) };
                    previous(signal, info, context);
                } else {
                    type PreviousHandler = extern "C" fn(c_int);
                    // SAFETY: `previous` was captured from a sigaction without
                    // `SA_SIGINFO`, so it has this C signature.
                    let previous: PreviousHandler =
                        unsafe { std::mem::transmute::<usize, PreviousHandler>(previous) };
                    previous(signal);
                }
            }
        }
        errno::set_errno(saved_errno);
    }

    fn read_signals(read_fd: c_int) {
        let mut bytes = [0_u8; size_of::<c_int>()];
        loop {
            let mut filled = 0;
            while filled < bytes.len() {
                // SAFETY: `read` writes at most the remaining bytes into the local
                // buffer from our blocking pipe read end.
                let read = unsafe {
                    libc::read(
                        read_fd,
                        bytes.as_mut_ptr().add(filled).cast::<c_void>(),
                        bytes.len() - filled,
                    )
                };
                if read > 0 {
                    filled += usize::try_from(read).unwrap_or(bytes.len() - filled);
                    continue;
                }
                if read == 0 {
                    return;
                }
                if errno::errno().0 == libc::EINTR {
                    continue;
                }
                return;
            }
            let signal = c_int::from_ne_bytes(bytes);
            dispatch(signal);
        }
    }

    fn dispatch(signal: c_int) {
        let hub = lock_hub();
        for token in hub.tokens.values() {
            if token.signal == signal {
                let _ = token.sender.send(signal);
            }
        }
    }
}

#[cfg(windows)]
mod windows {
    use std::collections::HashMap;
    use std::io;
    use std::sync::{LazyLock, Mutex, PoisonError};

    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
    use windows_sys::Win32::Foundation::{FALSE, TRUE};
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, SetConsoleCtrlHandler,
    };
    use windows_sys::core::BOOL;

    // Matches `op_binding_signals` in `thinpack-node-internals` and Node's Windows values.
    const SIGHUP: i32 = 1;
    const SIGINT: i32 = 2;
    const SIGBREAK: i32 = 21;

    struct SignalToken {
        signal: i32,
        sender: UnboundedSender<i32>,
    }

    struct SignalHub {
        installed: bool,
        next_token: u32,
        tokens: HashMap<u32, SignalToken>,
    }

    static HUB: LazyLock<Mutex<SignalHub>> = LazyLock::new(|| {
        Mutex::new(SignalHub {
            installed: false,
            next_token: 0,
            tokens: HashMap::new(),
        })
    });

    fn lock_hub() -> std::sync::MutexGuard<'static, SignalHub> {
        HUB.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn open(signal: i32) -> io::Result<Option<(u32, UnboundedReceiver<i32>)>> {
        if !matches!(signal, SIGHUP | SIGINT | SIGBREAK) {
            return Ok(None);
        }
        let mut hub = lock_hub();
        if !hub.installed {
            // SAFETY: `handle_console_ctrl` has the `PHANDLER_ROUTINE` signature and
            // remains valid for the duration of the process.
            if unsafe { SetConsoleCtrlHandler(Some(handle_console_ctrl), TRUE) } == FALSE {
                return Err(io::Error::last_os_error());
            }
            hub.installed = true;
        }
        let token = hub
            .next_token
            .checked_add(1)
            .expect("signal token space exhausted");
        hub.next_token = token;
        let (sender, receiver) = unbounded_channel();
        hub.tokens.insert(token, SignalToken { signal, sender });
        Ok(Some((token, receiver)))
    }

    pub(super) fn close(token: u32) {
        lock_hub().tokens.remove(&token);
    }

    const fn map_ctrl_event(ctrl_type: u32) -> Option<i32> {
        match ctrl_type {
            CTRL_C_EVENT => Some(SIGINT),
            CTRL_BREAK_EVENT => Some(SIGBREAK),
            CTRL_CLOSE_EVENT => Some(SIGHUP),
            _ => None,
        }
    }

    // Adapted from Node.js / libuv console control handling: return `FALSE`
    // when no watcher is active so Windows runs its default termination path.
    unsafe extern "system" fn handle_console_ctrl(ctrl_type: u32) -> BOOL {
        let Some(signal) = map_ctrl_event(ctrl_type) else {
            return FALSE;
        };
        if dispatch(signal) { TRUE } else { FALSE }
    }

    fn dispatch(signal: i32) -> bool {
        let hub = lock_hub();
        let mut handled = false;
        for token in hub.tokens.values() {
            if token.signal == signal && token.sender.send(signal).is_ok() {
                handled = true;
            }
        }
        handled
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn maps_console_events_and_dispatches_to_active_watchers() {
            assert_eq!(map_ctrl_event(CTRL_C_EVENT), Some(SIGINT));
            assert_eq!(map_ctrl_event(CTRL_BREAK_EVENT), Some(SIGBREAK));
            assert_eq!(map_ctrl_event(CTRL_CLOSE_EVENT), Some(SIGHUP));
            assert_eq!(map_ctrl_event(99), None);

            assert!(!dispatch(SIGINT));

            let (token, mut receiver) = {
                let mut hub = lock_hub();
                let token = hub.next_token.checked_add(1).expect("token space");
                hub.next_token = token;
                let (sender, receiver) = unbounded_channel();
                hub.tokens.insert(
                    token,
                    SignalToken {
                        signal: SIGINT,
                        sender,
                    },
                );
                (token, receiver)
            };

            assert!(!dispatch(SIGBREAK));
            assert!(dispatch(SIGINT));
            assert_eq!(receiver.try_recv(), Ok(SIGINT));

            close(token);
            assert!(!dispatch(SIGINT));

            let (dropped_token, dropped_receiver) = {
                let mut hub = lock_hub();
                let token = hub.next_token.checked_add(1).expect("token space");
                hub.next_token = token;
                let (sender, receiver) = unbounded_channel();
                hub.tokens.insert(
                    token,
                    SignalToken {
                        signal: SIGHUP,
                        sender,
                    },
                );
                (token, receiver)
            };
            drop(dropped_receiver);
            assert!(!dispatch(SIGHUP));
            close(dropped_token);
        }
    }
}
