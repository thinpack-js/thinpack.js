//! The process's terminals, initialized on first use.
//!
//! The registry owns the saved terminal state so raw mode, the window size and
//! reset on the exit path all agree. Its entries live for the process lifetime,
//! like Node's stdio `TTYWrap`s; reset restores the terminal instead of closing
//! a handle.

use std::ffi::c_int;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Normal,
    #[cfg(unix)]
    Raw,
    RawVt,
    Io,
}

#[cfg(unix)]
mod unix {
    use std::collections::HashMap;
    use std::ffi::c_int;
    use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

    use thinpack_core::uv::{UV_EINVAL, io_error_to_uv};

    use super::Mode;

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
        if !(0..thinpack_core::FIRST_VIRTUAL_FD).contains(&fd) {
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
                return Err(io_error_to_uv(&error));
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
                return io_error_to_uv(&error);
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

    use thinpack_core::uv::{UV_EINVAL, UV_ENOTSUP};
    use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Console::{
        CONSOLE_SCREEN_BUFFER_INFO, ENABLE_VIRTUAL_TERMINAL_INPUT, ENABLE_WINDOW_INPUT,
        GetConsoleMode, GetConsoleScreenBufferInfo, GetNumberOfConsoleInputEvents, GetStdHandle,
        STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleMode,
    };

    use super::Mode;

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

#[cfg(all(test, unix))]
mod tests {
    use std::ffi::CStr;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    use super::{Mode, reset_mode, set_mode, size};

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
        let winsize = libc::winsize {
            ws_row: 30,
            ws_col: 100,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: `TIOCSWINSZ` only reads `winsize` and `fd` is a valid terminal.
        assert_eq!(unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &winsize) }, 0);
        assert_eq!(size(fd), (100, 30));
        assert_eq!(size(-1), (0, 0));

        let original = termios(fd);
        assert_ne!(original.c_lflag & libc::ECHO, 0);
        assert_eq!(set_mode(-1, Mode::Raw), -libc::EINVAL);

        assert_eq!(set_mode(fd, Mode::RawVt), 0);
        let raw = termios(fd);
        assert_eq!(raw.c_lflag & libc::ECHO, 0);
        assert_eq!(raw.c_lflag & libc::ICANON, 0);
        assert_eq!(raw.c_cc[libc::VMIN], 1);
        assert_eq!(raw.c_cc[libc::VTIME], 0);
        assert_eq!(set_mode(fd, Mode::RawVt), 0);

        assert_eq!(set_mode(fd, Mode::Normal), 0);
        let normal = termios(fd);
        assert_ne!(normal.c_lflag & libc::ECHO, 0);
        assert_ne!(normal.c_lflag & libc::ICANON, 0);

        assert_eq!(set_mode(fd, Mode::Io), 0);
        assert_eq!(termios(fd).c_lflag & libc::ECHO, 0);
        assert_eq!(reset_mode(), 0);
        let restored = termios(fd);
        assert_ne!(restored.c_lflag & libc::ECHO, 0);
        assert_ne!(restored.c_lflag & libc::ICANON, 0);
        assert_eq!(reset_mode(), 0);
    }

    #[test]
    fn virtual_fd_is_not_a_tty() {
        let fd = thinpack_core::FIRST_VIRTUAL_FD;
        assert_eq!(size(fd), (0, 0));
        assert_eq!(set_mode(fd, Mode::Raw), -libc::EINVAL);
    }
}
