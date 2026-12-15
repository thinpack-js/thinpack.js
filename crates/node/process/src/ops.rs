use thinpack_ops::{JsErrorBox, OpDecl, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_process_argv(),
    op_process_env(),
    op_process_cwd(),
    op_process_chdir(),
    op_process_info(),
    op_process_exit(),
    op_process_kill(),
    op_process_umask(),
    op_process_ids(),
    op_process_memory(),
    op_process_cpu_usage(),
    op_process_resource_usage(),
    op_process_tty_size(),
    op_process_set_raw_mode(),
];

#[op2]
#[string]
pub(crate) fn op_process_argv() -> String {
    let mut arguments = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned());
    let executable = arguments.next().unwrap_or_default();
    let rest: Vec<String> = arguments.collect();

    let argv: Vec<String> = if matches!(rest.first().map(String::as_str), Some("-e" | "--eval")) {
        std::iter::once(executable)
            .chain(rest.into_iter().skip(2))
            .collect()
    } else {
        std::iter::once(executable).chain(rest).collect()
    };
    argv.join("\0")
}

#[op2]
#[string]
pub(crate) fn op_process_env() -> String {
    let mut entries: Vec<String> = std::env::vars_os()
        .map(|(key, value)| format!("{}={}", key.to_string_lossy(), value.to_string_lossy()))
        .collect();
    entries.sort();
    entries.join("\0")
}

#[op2]
#[string]
pub(crate) fn op_process_cwd() -> String {
    std::env::current_dir().map_or_default(|directory| directory.display().to_string())
}

#[op2(nofast)]
pub(crate) fn op_process_chdir(#[string] path: &str) -> Result<(), JsErrorBox> {
    std::env::set_current_dir(path).map_err(|error| {
        let errno = error.raw_os_error().map_or(5, |errno| -errno);
        JsErrorBox::new("Error", errno.to_string())
    })
}

#[op2]
#[string]
pub(crate) fn op_process_info() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    // Node's names differ from `std::env::consts::OS` for two targets.
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    };
    format!("{platform}\0{arch}\0{}", std::process::id())
}

#[op2(fast)]
pub(crate) fn op_process_exit(code: i32) {
    // Node restores the terminal from its exit path; the local terminal registry
    // owns the saved mode.
    tty::reset_mode();
    std::process::exit(code);
}

#[cfg(unix)]
fn kill(pid: i32, signal: i32) -> Result<(), JsErrorBox> {
    // SAFETY: `kill(2)` takes plain integers and reports a bad pid or signal through its
    // return value instead of being undefined behaviour.
    if unsafe { libc::kill(pid, signal) } == -1 {
        let error = std::io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(libc::EINVAL);
        return Err(JsErrorBox::new("Error", format!("-{errno}\0{error}")));
    }
    Ok(())
}

#[cfg(windows)]
fn kill(pid: i32, signal: i32) -> Result<(), JsErrorBox> {
    win32::kill(pid, signal)
}

#[op2(fast)]
pub(crate) fn op_process_kill(pid: i32, signal: i32) -> Result<(), JsErrorBox> {
    kill(pid, signal)
}

#[cfg(unix)]
#[cfg(target_vendor = "apple")]
#[expect(
    clippy::cast_possible_truncation,
    reason = "macOS mode_t is u16; umask only reads the low permission bits"
)]
const fn umask_mode(mask: i32) -> libc::mode_t {
    mask.cast_unsigned() as libc::mode_t
}

#[cfg(unix)]
#[cfg(not(target_vendor = "apple"))]
const fn umask_mode(mask: i32) -> libc::mode_t {
    mask.cast_unsigned()
}

#[cfg(unix)]
#[cfg(target_vendor = "apple")]
fn umask_value(mode: libc::mode_t) -> i32 {
    i32::from(mode)
}

#[cfg(unix)]
#[cfg(not(target_vendor = "apple"))]
const fn umask_value(mode: libc::mode_t) -> i32 {
    mode.cast_signed()
}

#[cfg(unix)]
fn umask(mask: i32) -> i32 {
    // SAFETY: `umask` only reads and replaces the process umask; every bit pattern is valid.
    let previous = unsafe { libc::umask(0) };
    if mask >= 0 {
        // SAFETY: `umask` only reads and replaces the process umask; every bit pattern is valid.
        unsafe { libc::umask(umask_mode(mask)) };
    } else {
        // SAFETY: `umask` only reads and replaces the process umask; every bit pattern is valid.
        unsafe { libc::umask(previous) };
    }
    umask_value(previous)
}

#[cfg(windows)]
fn umask(mask: i32) -> i32 {
    // The Windows CRT keeps the same file mode mask.
    unsafe extern "C" {
        fn _umask(mask: std::ffi::c_int) -> std::ffi::c_int;
    }
    // SAFETY: `_umask` sets the process mask and returns the previous value.
    unsafe {
        if mask >= 0 {
            _umask(mask)
        } else {
            let previous = _umask(0);
            _umask(previous);
            previous
        }
    }
}

#[op2(fast)]
pub(crate) fn op_process_umask(#[smi] mask: i32) -> i32 {
    umask(mask)
}

#[cfg(unix)]
fn ids() -> String {
    format!(
        "{}\0{}\0{}\0{}",
        // SAFETY: `getuid` takes no arguments and cannot fail.
        unsafe { libc::getuid() },
        // SAFETY: `getgid` takes no arguments and cannot fail.
        unsafe { libc::getgid() },
        // SAFETY: `geteuid` takes no arguments and cannot fail.
        unsafe { libc::geteuid() },
        // SAFETY: `getegid` takes no arguments and cannot fail.
        unsafe { libc::getegid() }
    )
}

#[cfg(windows)]
fn ids() -> String {
    // Node does not expose uid/gid on Windows; the fields stay empty.
    format!("{}\0{}\0{}\0{}", 0, 0, 0, 0)
}

#[op2]
#[string]
pub(crate) fn op_process_ids() -> String {
    ids()
}

#[cfg(target_os = "linux")]
fn memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let rss_kib = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|value| value.split_whitespace().next())
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    format!("{}\0\0\0\0\0", rss_kib * 1024)
}

#[cfg(all(unix, not(target_os = "linux")))]
#[cfg(target_vendor = "apple")]
#[expect(
    deprecated,
    reason = "libc points at the `mach2` crate for `mach_task_self`; the port is the \
              process-wide constant behind the C macro, so one call does not justify the dependency"
)]
fn memory() -> String {
    // No `/proc` here; `task_info` on the current task reports the real current
    // resident size.
    // SAFETY: `mach_task_basic_info_data_t` is a plain-data struct for which
    // all-zero is a valid value.
    let mut info: libc::mach_task_basic_info_data_t = unsafe { std::mem::zeroed() };
    let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
    // SAFETY: `task_info` writes `mach_task_basic_info` into the zeroed buffer,
    // bounded by `count`; `mach_task_self` is always a valid port.
    let current_rss = unsafe {
        libc::task_info(
            libc::mach_task_self(),
            libc::MACH_TASK_BASIC_INFO,
            (&raw mut info).cast(),
            &raw mut count,
        )
    } == libc::KERN_SUCCESS;
    if current_rss {
        // The struct is only 4-byte aligned, so the 8-byte field is copied out
        // instead of referenced; `format!` would borrow it (E0793).
        let resident_size = info.resident_size;
        format!("{resident_size}\0\0\0\0\0")
    } else {
        // `task_info` on the current task cannot realistically fail; if it ever
        // does, fall back to `ru_maxrss` (bytes on macOS) — a high-water mark
        // rather than a fake zero.
        format!("{}\0\0\0\0\0", rusage().map_or(0, |usage| usage.ru_maxrss))
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
#[cfg(not(target_vendor = "apple"))]
fn memory() -> String {
    // No `/proc` and no lightweight current-RSS call here; `ru_maxrss` (KiB) is a
    // high-water approximation of the resident size, not a fake zero.
    let rss = rusage().map_or(0, |usage| usage.ru_maxrss * 1024);
    format!("{rss}\0\0\0\0\0")
}

#[cfg(windows)]
fn memory() -> String {
    win32::memory()
}

#[op2]
#[string]
pub(crate) fn op_process_memory() -> String {
    memory()
}

#[cfg(unix)]
fn rusage() -> Result<libc::rusage, JsErrorBox> {
    // SAFETY: `rusage` is a plain-data struct for which all-zero is a valid value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `getrusage` writes into the `rusage` supplied through the pointer.
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &raw mut usage) } != 0 {
        let errno = std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(libc::EIO);
        return Err(JsErrorBox::new("Error", format!("-{errno}")));
    }
    Ok(usage)
}

/// Converts a `timeval` to microseconds.
///
/// `tv_usec` is `suseconds_t`, which is `i64` on Linux and `i32` on Apple platforms.
#[cfg(unix)]
const fn micros(time: libc::timeval) -> i64 {
    #[cfg(target_vendor = "apple")]
    let usec = time.tv_usec as i64;
    #[cfg(not(target_vendor = "apple"))]
    let usec = time.tv_usec;
    time.tv_sec * 1_000_000 + usec
}

#[cfg(unix)]
fn cpu_usage() -> Result<String, JsErrorBox> {
    let usage = rusage()?;
    Ok(format!(
        "{}\0{}",
        micros(usage.ru_utime),
        micros(usage.ru_stime)
    ))
}

#[cfg(windows)]
fn cpu_usage() -> Result<String, JsErrorBox> {
    win32::cpu_usage()
}

#[cfg(unix)]
fn resource_usage() -> Result<String, JsErrorBox> {
    let usage = rusage()?;
    Ok(format!(
        "{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}\0{}",
        micros(usage.ru_utime),
        micros(usage.ru_stime),
        usage.ru_maxrss,
        usage.ru_ixrss,
        usage.ru_idrss,
        usage.ru_isrss,
        usage.ru_minflt,
        usage.ru_majflt,
        usage.ru_nswap,
        usage.ru_inblock,
        usage.ru_oublock,
        usage.ru_msgsnd,
        usage.ru_msgrcv,
        usage.ru_nsignals,
        usage.ru_nvcsw,
        usage.ru_nivcsw,
    ))
}

#[cfg(windows)]
fn resource_usage() -> Result<String, JsErrorBox> {
    win32::resource_usage()
}

#[op2]
#[string]
pub(crate) fn op_process_cpu_usage() -> Result<String, JsErrorBox> {
    cpu_usage()
}

#[op2]
#[string]
pub(crate) fn op_process_resource_usage() -> Result<String, JsErrorBox> {
    resource_usage()
}

/// The process's terminals, initialized on first use.
///
/// The registry owns the saved terminal state so raw mode, the window size and
/// reset on the exit path all agree. Its entries live for the process lifetime,
/// like Node's stdio `TTYWrap`s; reset restores the terminal instead of closing
/// a handle.
mod tty {
    use std::ffi::c_int;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Mode {
        Normal,
        Raw,
        RawVt,
        Io,
    }

    #[cfg(unix)]
    mod unix {
        use std::collections::HashMap;
        use std::ffi::c_int;
        use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

        use super::Mode;

        const UV_EINVAL: c_int = -libc::EINVAL;

        struct Terminal {
            mode: Mode,
            original: Option<libc::termios>,
        }

        struct Registry {
            terminals: HashMap<c_int, Terminal>,
            reset: Option<(c_int, libc::termios)>,
        }

        static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
            Mutex::new(Registry {
                terminals: HashMap::new(),
                reset: None,
            })
        });

        fn lock() -> MutexGuard<'static, Registry> {
            REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn is_tty(fd: c_int) -> bool {
            if fd < 0 {
                return false;
            }
            // SAFETY: `isatty` only inspects the descriptor and reports a bad one
            // through its return value instead of being undefined behaviour.
            unsafe { libc::isatty(fd) == 1 }
        }

        fn get_termios(fd: c_int) -> Result<libc::termios, c_int> {
            // SAFETY: all-zero is a valid `termios` value for `tcgetattr` to overwrite.
            let mut settings: libc::termios = unsafe { std::mem::zeroed() };
            loop {
                // SAFETY: `fd` is a terminal and `settings` is writable memory.
                if unsafe { libc::tcgetattr(fd, &raw mut settings) } == 0 {
                    return Ok(settings);
                }
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EINTR) {
                    return Err(-error.raw_os_error().unwrap_or(libc::EINVAL));
                }
            }
        }

        fn set_termios(fd: c_int, action: c_int, settings: &libc::termios) -> c_int {
            loop {
                // SAFETY: `fd` is a terminal and `settings` is a valid `termios` pointer.
                if unsafe { libc::tcsetattr(fd, action, settings) } == 0 {
                    return 0;
                }
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EINTR) {
                    return -error.raw_os_error().unwrap_or(libc::EINVAL);
                }
            }
        }

        fn apply_mode(settings: &mut libc::termios, mode: Mode) {
            match mode {
                Mode::Normal => {}
                Mode::Raw | Mode::RawVt => {
                    settings.c_iflag &=
                        !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
                    settings.c_oflag |= libc::ONLCR;
                    settings.c_cflag |= libc::CS8;
                    settings.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
                    settings.c_cc[libc::VMIN] = 1;
                    settings.c_cc[libc::VTIME] = 0;
                }
                Mode::Io => {
                    // SAFETY: `cfmakeraw` only updates the initialized `termios` in place.
                    unsafe { libc::cfmakeraw(settings) };
                }
            }
        }

        pub(super) fn size(fd: c_int) -> (c_int, c_int) {
            if !is_tty(fd) {
                return (0, 0);
            }
            // SAFETY: all-zero is a valid `winsize` value for `ioctl` to overwrite.
            let mut size: libc::winsize = unsafe { std::mem::zeroed() };
            loop {
                // SAFETY: `fd` is a terminal and `size` is writable `winsize` memory.
                if unsafe { libc::ioctl(fd, libc::TIOCGWINSZ, &raw mut size) } == 0 {
                    return (i32::from(size.ws_col), i32::from(size.ws_row));
                }
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EINTR) {
                    return (0, 0);
                }
            }
        }

        pub(super) fn set_mode(fd: c_int, mode: Mode) -> c_int {
            if !is_tty(fd) {
                return UV_EINVAL;
            }
            let effective = match mode {
                // On Unix the two raw modes are the same.
                Mode::Raw | Mode::RawVt => Mode::Raw,
                other => other,
            };
            let mut registry = lock();
            let Registry { terminals, reset } = &mut *registry;
            let terminal = terminals.entry(fd).or_insert(Terminal {
                mode: Mode::Normal,
                original: None,
            });
            if terminal.mode == effective {
                return 0;
            }
            if terminal.mode == Mode::Normal && effective != Mode::Normal {
                let original = match get_termios(fd) {
                    Ok(settings) => settings,
                    Err(status) => return status,
                };
                terminal.original = Some(original);
                if reset.is_none() {
                    *reset = Some((fd, original));
                }
            }
            let original = match terminal.original {
                Some(original) => original,
                None => match get_termios(fd) {
                    Ok(settings) => settings,
                    Err(status) => return status,
                },
            };
            let mut settings = original;
            apply_mode(&mut settings, effective);
            let status = set_termios(fd, libc::TCSADRAIN, &settings);
            if status == 0 {
                terminal.mode = effective;
            }
            status
        }

        pub(super) fn reset_mode() -> c_int {
            let mut registry = lock();
            let Some((fd, original)) = registry.reset.take() else {
                return 0;
            };
            drop(registry);
            set_termios(fd, libc::TCSANOW, &original)
        }
    }

    #[cfg(windows)]
    mod windows {
        use std::collections::HashMap;
        use std::ffi::c_int;
        use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

        use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Console::{
            CONSOLE_SCREEN_BUFFER_INFO, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_WINDOW_INPUT,
            GetConsoleMode, GetConsoleScreenBufferInfo, GetNumberOfConsoleInputEvents,
            GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
        };

        use super::Mode;

        const UV_EINVAL: c_int = -4071;
        const UV_ENOTSUP: c_int = -4049;

        struct Terminal {
            mode: Mode,
            saved_mode: u32,
        }

        struct Registry {
            terminals: HashMap<c_int, Terminal>,
            reset: Option<(c_int, u32)>,
        }

        static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
            Mutex::new(Registry {
                terminals: HashMap::new(),
                reset: None,
            })
        });

        fn lock() -> MutexGuard<'static, Registry> {
            REGISTRY.lock().unwrap_or_else(PoisonError::into_inner)
        }

        fn handle(fd: c_int) -> Option<HANDLE> {
            let id = match fd {
                0 => STD_INPUT_HANDLE,
                1 => STD_OUTPUT_HANDLE,
                2 => STD_ERROR_HANDLE,
                _ => return None,
            };
            // SAFETY: `GetStdHandle` only retrieves a standard handle value.
            let handle = unsafe { GetStdHandle(id) };
            (handle != INVALID_HANDLE_VALUE && !handle.is_null()).then_some(handle)
        }

        pub(super) fn size(fd: c_int) -> (c_int, c_int) {
            let Some(handle) = handle(fd) else {
                return (0, 0);
            };
            let mut info = CONSOLE_SCREEN_BUFFER_INFO::default();
            // SAFETY: `handle` is a standard handle and `info` is a writable output buffer.
            if unsafe { GetConsoleScreenBufferInfo(handle, &raw mut info) } == 0 {
                return (0, 0);
            }
            let columns = i32::from(info.dwSize.X);
            let rows = i32::from(info.srWindow.Bottom) - i32::from(info.srWindow.Top) + 1;
            (columns, rows)
        }

        pub(super) fn set_mode(fd: c_int, mode: Mode) -> c_int {
            let Some(handle) = handle(fd) else {
                return UV_EINVAL;
            };
            let mut current = 0_u32;
            // SAFETY: `handle` is a standard handle and `current` is writable memory.
            if unsafe { GetConsoleMode(handle, &raw mut current) } == 0 {
                return UV_EINVAL;
            }
            let mut events = 0_u32;
            // SAFETY: `handle` is a console handle and `events` is writable memory.
            let readable = unsafe { GetNumberOfConsoleInputEvents(handle, &raw mut events) } != 0;
            if !readable {
                return UV_EINVAL;
            }
            if mode == Mode::Io {
                return UV_ENOTSUP;
            }
            let mut registry = lock();
            let Registry { terminals, reset } = &mut *registry;
            let terminal = terminals.entry(fd).or_insert(Terminal {
                mode: Mode::Normal,
                saved_mode: current,
            });
            if terminal.mode == mode {
                return 0;
            }
            let (flags, optional): (u32, u32) = match mode {
                Mode::Normal => (terminal.saved_mode, 0),
                Mode::Raw => (ENABLE_WINDOW_INPUT, 0),
                Mode::RawVt => (ENABLE_WINDOW_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT),
                Mode::Io => return UV_ENOTSUP,
            };
            // SAFETY: `handle` is a console input handle and `flags` is a valid mode bitmask.
            let applied = unsafe {
                if SetConsoleMode(handle, flags | optional) != 0 {
                    true
                } else {
                    optional == 0 || SetConsoleMode(handle, flags) != 0
                }
            };
            if !applied {
                return UV_EINVAL;
            }
            if mode != Mode::Normal && reset.is_none() {
                *reset = Some((fd, terminal.saved_mode));
            }
            terminal.mode = mode;
            0
        }

        pub(super) fn reset_mode() -> c_int {
            let mut registry = lock();
            let Some((fd, mode)) = registry.reset.take() else {
                return 0;
            };
            drop(registry);
            let Some(handle) = handle(fd) else {
                return 0;
            };
            // SAFETY: `handle` is a standard console handle and `mode` was read from it.
            if unsafe { SetConsoleMode(handle, mode) } == 0 {
                UV_EINVAL
            } else {
                0
            }
        }
    }

    #[cfg(unix)]
    use unix as platform;
    #[cfg(windows)]
    use windows as platform;

    pub(super) fn size(fd: c_int) -> (c_int, c_int) {
        platform::size(fd)
    }

    pub(super) fn set_mode(fd: c_int, mode: Mode) -> c_int {
        platform::set_mode(fd, mode)
    }

    pub(super) fn reset_mode() -> c_int {
        platform::reset_mode()
    }
}

/// Map Node's `setRawMode` argument to the terminal mode it selects.
fn tty_mode(mode: &str) -> tty::Mode {
    match mode {
        "io" => tty::Mode::Io,
        // Node's raw mode asks the Windows console for VT input, so key presses
        // arrive as escape sequences; on Unix the two raw modes are the same.
        "raw" => tty::Mode::RawVt,
        _ => tty::Mode::Normal,
    }
}

#[op2]
#[string]
pub(crate) fn op_process_tty_size(#[smi] fd: i32) -> String {
    let (columns, rows) = tty::size(fd);
    format!("{columns}\0{rows}")
}

#[op2(nofast)]
pub(crate) fn op_process_set_raw_mode(
    #[smi] fd: i32,
    #[string] mode: &str,
) -> Result<(), JsErrorBox> {
    match tty::set_mode(fd, tty_mode(mode)) {
        0 => Ok(()),
        status => Err(JsErrorBox::new("Error", status.to_string())),
    }
}

/// Windows process layer: process times and memory counters through `windows-sys`.
#[cfg(windows)]
mod win32 {
    use std::mem::{MaybeUninit, size_of};

    use thinpack_ops::JsErrorBox;
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_TERMINATE, TerminateProcess,
    };

    fn io_error() -> JsErrorBox {
        let error = std::io::Error::last_os_error();
        let errno = error.raw_os_error().unwrap_or(libc::EINVAL);
        JsErrorBox::new("Error", format!("-{errno}\0{error}"))
    }

    pub(super) fn kill(pid: i32, signal: i32) -> Result<(), JsErrorBox> {
        let access = if signal == 0 {
            PROCESS_QUERY_LIMITED_INFORMATION
        } else {
            PROCESS_TERMINATE
        };
        // SAFETY: plain Win32 call; the returned handle is closed before returning.
        let process = unsafe { OpenProcess(access, 0, pid.cast_unsigned()) };
        if process.is_null() {
            return Err(io_error());
        }
        let result = if signal == 0 {
            Ok(())
        // SAFETY: `process` is the handle opened above and is still valid.
        } else if unsafe { TerminateProcess(process, 1) } == 0 {
            Err(io_error())
        } else {
            Ok(())
        };
        // SAFETY: `process` is a valid handle opened by `OpenProcess`.
        unsafe { CloseHandle(process) };
        result
    }

    fn memory_counters() -> Option<PROCESS_MEMORY_COUNTERS> {
        let mut counters = MaybeUninit::<PROCESS_MEMORY_COUNTERS>::uninit();
        // SAFETY: Win32 call with a correctly sized output buffer.
        let ok = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                counters.as_mut_ptr(),
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        };
        if ok == 0 {
            None
        } else {
            // SAFETY: the call succeeded, so the buffer is initialized.
            Some(unsafe { counters.assume_init() })
        }
    }

    pub(super) fn memory() -> String {
        let rss = memory_counters().map_or(0, |counters| counters.WorkingSetSize);
        format!("{rss}\0\0\0\0\0")
    }

    /// User and kernel CPU time in microseconds, from `GetProcessTimes`.
    fn cpu_times() -> (u64, u64) {
        let mut creation = MaybeUninit::<FILETIME>::zeroed();
        let mut exit = MaybeUninit::<FILETIME>::zeroed();
        let mut kernel = MaybeUninit::<FILETIME>::zeroed();
        let mut user = MaybeUninit::<FILETIME>::zeroed();
        // SAFETY: Win32 call with valid out-pointers.
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                creation.as_mut_ptr(),
                exit.as_mut_ptr(),
                kernel.as_mut_ptr(),
                user.as_mut_ptr(),
            )
        };
        if ok == 0 {
            return (0, 0);
        }
        // SAFETY: the call succeeded, so every out-pointer is initialized.
        let (kernel, user) = unsafe { (kernel.assume_init(), user.assume_init()) };
        let ticks =
            |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
        // FILETIME counts 100 ns intervals; `process.cpuUsage()` reports microseconds.
        (ticks(user) / 10, ticks(kernel) / 10)
    }

    pub(super) fn cpu_usage() -> Result<String, JsErrorBox> {
        let (user, system) = cpu_times();
        Ok(format!("{user}\0{system}"))
    }

    pub(super) fn resource_usage() -> Result<String, JsErrorBox> {
        let (user, system) = cpu_times();
        let counters = memory_counters();
        let max_rss = counters.map_or(0, |counters| counters.PeakWorkingSetSize / 1024);
        let major_faults = counters.map_or(0, |counters| counters.PageFaultCount);
        let mut values = [0u64; 16];
        values[0] = user;
        values[1] = system;
        values[2] = max_rss as u64;
        values[7] = u64::from(major_faults);
        let text: Vec<String> = values.iter().map(u64::to_string).collect();
        Ok(text.join("\0"))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::CStr;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use super::tty::{self, Mode};

    fn open_terminal() -> (OwnedFd, OwnedFd) {
        // SAFETY: `posix_openpt` only reads its flags.
        let master = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
        assert!(master >= 0, "posix_openpt: {}", io::Error::last_os_error());
        // SAFETY: `master` is the descriptor just opened, which nothing else owns.
        let master = unsafe { OwnedFd::from_raw_fd(master) };
        // SAFETY: the master descriptor is valid for both calls.
        let prepared = unsafe {
            libc::grantpt(master.as_raw_fd()) == 0 && libc::unlockpt(master.as_raw_fd()) == 0
        };
        assert!(prepared, "prepare pty: {}", io::Error::last_os_error());
        // SAFETY: `ptsname` returns a pointer to a static buffer owned by libc.
        let path = unsafe { libc::ptsname(master.as_raw_fd()) };
        assert!(!path.is_null(), "ptsname failed");
        // SAFETY: the pointer above is NUL-terminated.
        let path = unsafe { CStr::from_ptr(path) }.to_owned();
        // SAFETY: `path` is NUL-terminated.
        let slave = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_NOCTTY) };
        assert!(slave >= 0, "open pty slave: {}", io::Error::last_os_error());
        // SAFETY: `slave` is the descriptor just opened, which nothing else owns.
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        (master, slave)
    }

    fn termios(fd: i32) -> libc::termios {
        // SAFETY: all-zero is a valid `termios` value for `tcgetattr` to overwrite.
        let mut settings: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is a terminal and `settings` is writable memory.
        assert_eq!(unsafe { libc::tcgetattr(fd, &raw mut settings) }, 0);
        settings
    }

    #[test]
    fn unix_terminal_size_modes_and_reset() {
        let (_master, slave) = open_terminal();
        let fd = slave.as_raw_fd();
        let size = libc::winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `TIOCSWINSZ` only reads `size` and `fd` is a valid terminal.
        assert_eq!(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &size) }, 0);
        assert_eq!(tty::size(fd), (100, 30));
        assert_eq!(tty::size(-1), (0, 0));

        let original = termios(fd);
        assert_ne!(original.c_lflag & libc::ECHO, 0);
        assert_eq!(tty::set_mode(-1, Mode::Raw), -libc::EINVAL);

        assert_eq!(tty::set_mode(fd, Mode::RawVt), 0);
        let raw = termios(fd);
        assert_eq!(raw.c_lflag & libc::ECHO, 0);
        assert_eq!(raw.c_lflag & libc::ICANON, 0);
        assert_eq!(raw.c_cc[libc::VMIN], 1);
        assert_eq!(raw.c_cc[libc::VTIME], 0);
        assert_eq!(tty::set_mode(fd, Mode::RawVt), 0);

        assert_eq!(tty::set_mode(fd, Mode::Normal), 0);
        let normal = termios(fd);
        assert_ne!(normal.c_lflag & libc::ECHO, 0);
        assert_ne!(normal.c_lflag & libc::ICANON, 0);

        assert_eq!(tty::set_mode(fd, Mode::Io), 0);
        assert_eq!(termios(fd).c_lflag & libc::ECHO, 0);
        assert_eq!(tty::reset_mode(), 0);
        let restored = termios(fd);
        assert_ne!(restored.c_lflag & libc::ECHO, 0);
        assert_ne!(restored.c_lflag & libc::ICANON, 0);
        assert_eq!(tty::reset_mode(), 0);
    }
}
