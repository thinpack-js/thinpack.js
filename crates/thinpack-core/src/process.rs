use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// Process exit code recorded by JavaScript (`process.exitCode`) for the host
/// runtime to return after unwinding and dropping isolate state.
#[derive(Clone, Copy, Debug, Default)]
pub struct ProcessExitCode(pub Option<i32>);

static EXIT_TEMP_DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Registers a temporary directory to be removed if the process terminates
/// abruptly via `process.exit()`.
pub fn register_exit_temp_dir(path: PathBuf) {
    let mut dirs = EXIT_TEMP_DIRS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    dirs.push(path);
}

/// Unregisters a temporary directory that has already been cleaned up normally.
pub fn unregister_exit_temp_dir(path: &Path) {
    let mut dirs = EXIT_TEMP_DIRS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    dirs.retain(|entry| entry != path);
}

/// Removes all registered temporary directories before an abrupt process exit.
pub fn cleanup_exit_temp_dirs() {
    let dirs = {
        let mut guard = EXIT_TEMP_DIRS
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *guard)
    };
    for dir in dirs {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Runs process-exit cleanup hooks before abrupt termination (`process.exit()`).
pub fn run_exit_hooks() {
    cleanup_exit_temp_dirs();
    crate::trace::flush();
}

/// Sends `signal` to the process (or process group on Unix) identified by `pid`.
///
/// Passing `signal == 0` probes whether the target exists and is reachable
/// without delivering a signal.
///
/// # Errors
///
/// Returns the OS error if the target process does not exist, cannot be
/// signalled, or `signal` is invalid.
#[cfg(unix)]
pub fn kill_process(pid: i32, signal: i32) -> io::Result<()> {
    // SAFETY: `kill(2)` takes plain integers and reports a bad pid or signal
    // through its return value instead of being undefined behaviour.
    if unsafe { libc::kill(pid, signal) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Sends `signal` to the process identified by `pid`.
///
/// Passing `signal == 0` probes whether the target exists and is reachable
/// without terminating it; any non-zero signal terminates the process.
///
/// # Errors
///
/// Returns the OS error if the target process cannot be opened or terminated.
#[cfg(windows)]
pub fn kill_process(pid: i32, signal: i32) -> io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        TerminateProcess,
    };

    let access = if signal == 0 {
        PROCESS_QUERY_LIMITED_INFORMATION
    } else {
        PROCESS_TERMINATE
    };
    // SAFETY: plain Win32 call; the returned handle is closed before returning.
    let process = unsafe { OpenProcess(access, 0, pid.cast_unsigned()) };
    if process.is_null() {
        return Err(io::Error::last_os_error());
    }
    let result = if signal == 0 {
        let mut exit_code: u32 = 0;
        // SAFETY: `process` was opened with `PROCESS_QUERY_LIMITED_INFORMATION`
        // and `exit_code` is a valid writable out pointer.
        if unsafe { GetExitCodeProcess(process, &raw mut exit_code) } == 0 {
            Err(io::Error::last_os_error())
        } else if exit_code == STILL_ACTIVE.cast_unsigned() {
            Ok(())
        } else {
            // Match libuv's `uv_kill(pid, 0)`: a terminated process whose handle
            // is still held open by the parent is no longer alive.
            Err(io::Error::from_raw_os_error(
                ERROR_INVALID_PARAMETER.cast_signed(),
            ))
        }
    // SAFETY: `process` is the handle opened above and is still valid.
    } else if unsafe { TerminateProcess(process, 1) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    };
    // SAFETY: `process` is a valid handle opened by `OpenProcess`.
    unsafe { CloseHandle(process) };
    result
}

/// Returns an unsupported error on platforms without process signals.
///
/// # Errors
///
/// Always returns [`io::ErrorKind::Unsupported`].
#[cfg(not(any(unix, windows)))]
pub fn kill_process(_pid: i32, _signal: i32) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "process signals are unsupported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        cleanup_exit_temp_dirs, kill_process, register_exit_temp_dir, unregister_exit_temp_dir,
    };

    #[test]
    fn probing_current_process_succeeds() {
        let pid = i32::try_from(std::process::id()).expect("current pid fits in i32");
        assert!(kill_process(pid, 0).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn invalid_signal_reports_einval() {
        let pid = i32::try_from(std::process::id()).expect("current pid fits in i32");
        let error = kill_process(pid, -1).expect_err("negative signal must fail");
        assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
    }

    #[test]
    fn exit_temp_dir_registry_cleans_only_registered_dirs() {
        let base = std::env::temp_dir().join(format!(
            "thinpack-core-exit-temp-dirs-{}",
            std::process::id()
        ));
        let keep = base.join("keep");
        let remove = base.join("remove");
        std::fs::create_dir_all(&keep).expect("create keep dir");
        std::fs::create_dir_all(&remove).expect("create remove dir");
        std::fs::write(remove.join("staged"), b"payload").expect("write staged file");

        register_exit_temp_dir(keep.clone());
        register_exit_temp_dir(remove.clone());
        unregister_exit_temp_dir(&keep);

        cleanup_exit_temp_dirs();

        assert!(!remove.exists(), "registered directory should be removed");
        assert!(keep.exists(), "unregistered directory should remain");

        let _ = std::fs::remove_dir_all(&base);
    }
}
