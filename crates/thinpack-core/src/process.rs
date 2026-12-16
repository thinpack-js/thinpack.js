use std::io;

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
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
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
        Ok(())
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
    use super::kill_process;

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
}
