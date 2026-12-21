//! Shared Unix descriptor classification and non-blocking setup for the
//! Node `net` and `dgram` fd-adoption paths.
//!
//! Mirrors libuv's `uv_guess_handle` / `uv__nonblock` behavior: classify what a
//! native descriptor refers to before adopting it, and switch it to
//! non-blocking I/O for Tokio.

use std::io;
use std::os::fd::{BorrowedFd, RawFd};

use socket2::{SockRef, Type};

/// Descriptor kind returned by [`fd_kind`].
#[derive(Clone, Copy, Debug)]
pub enum FdKind {
    Tcp,
    Stream,
    Pipe,
    Tty,
    File,
    Udp,
    Unknown,
}

impl FdKind {
    /// The name Node exposes for `guessHandleType` / `ERR_INVALID_FD_TYPE`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Tcp => "TCP",
            Self::Stream | Self::Pipe => "PIPE",
            Self::Tty => "TTY",
            Self::File => "FILE",
            Self::Udp => "UDP",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// Classifies a descriptor the way `uv_guess_handle` does.
#[must_use]
pub fn fd_kind(fd: RawFd) -> FdKind {
    // SAFETY: `isatty` only inspects the descriptor and reports a bad one through its
    // return value.
    if unsafe { libc::isatty(fd) } == 1 {
        return FdKind::Tty;
    }
    // SAFETY: `libc::stat` is a plain C struct of integers, so an all-zero bit pattern
    // is a valid value.
    let mut status: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `status` is a live `stat` the kernel writes into; `fstat` reports an
    // unusable descriptor through its return value instead of writing.
    if unsafe { libc::fstat(fd, &raw mut status) } != 0 {
        return FdKind::Unknown;
    }
    match status.st_mode & libc::S_IFMT {
        libc::S_IFREG => return FdKind::File,
        libc::S_IFIFO => return FdKind::Pipe,
        libc::S_IFSOCK => {}
        _ => return FdKind::Unknown,
    }
    // SAFETY: `fstat` succeeded above and reported `S_IFSOCK`, so `fd` is a valid open
    // socket descriptor for the duration of this borrow.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let socket = SockRef::from(&borrowed);
    let Ok(socket_type) = socket.r#type() else {
        return FdKind::Unknown;
    };
    let Ok(address) = socket.local_addr() else {
        return FdKind::Unknown;
    };
    if socket_type == Type::STREAM {
        if address.is_ipv4() || address.is_ipv6() {
            FdKind::Tcp
        } else if address.is_unix() {
            FdKind::Stream
        } else {
            FdKind::Unknown
        }
    } else if socket_type == Type::DGRAM && (address.is_ipv4() || address.is_ipv6()) {
        FdKind::Udp
    } else {
        FdKind::Unknown
    }
}

/// Makes an already-open descriptor non-blocking for Tokio's reactor.
///
/// # Errors
///
/// Returns the OS error when reading or updating the descriptor flags fails.
pub fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: `F_GETFL` only reads descriptor flags and reports a bad descriptor through
    // its return value.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    if flags & libc::O_NONBLOCK != 0 {
        return Ok(());
    }
    // SAFETY: `O_NONBLOCK` is a flag bit valid for `F_SETFL`, and the call reports a bad
    // descriptor through its return value.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
