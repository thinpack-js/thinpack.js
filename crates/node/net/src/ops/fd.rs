#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::os::fd::{BorrowedFd, FromRawFd, OwnedFd, RawFd};
#[cfg(unix)]
use std::rc::Rc;

#[cfg(unix)]
use socket2::{SockRef, Type};
#[cfg(unix)]
use thinpack_ops::OpState;
use thinpack_ops::{JsErrorBox, op2};
#[cfg(unix)]
use tokio::io::unix::AsyncFd;
#[cfg(unix)]
use tokio::net::{TcpStream, UnixStream};

#[cfg(unix)]
use super::connection::insert_connection;
#[cfg(unix)]
use super::listener::{Listener, ListenerInner};
#[cfg(unix)]
use super::transport::{Transport, path_name};
#[cfg(unix)]
use super::{NetState, io_error};

#[cfg(unix)]
#[derive(Clone, Copy)]
enum FdKind {
    Tcp,
    Stream,
    Pipe,
    Tty,
    File,
    Udp,
    Unknown,
}

#[cfg(unix)]
impl FdKind {
    const fn name(self) -> &'static str {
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

#[cfg(unix)]
fn fd_kind(fd: RawFd) -> FdKind {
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

#[cfg(unix)]
fn set_nonblocking(fd: RawFd) -> io::Result<()> {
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

#[cfg(unix)]
fn invalid_fd_type(kind: FdKind) -> JsErrorBox {
    JsErrorBox::coded("ERR_INVALID_FD_TYPE", kind.name())
}

#[cfg(unix)]
#[op2(fast)]
pub(super) fn op_net_from_fd(state: &OpState, fd: i32) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    let stream = match fd_kind(fd) {
        FdKind::Tcp => {
            set_nonblocking(fd).map_err(io_error)?;
            // SAFETY: `fd` was just verified to be a TCP socket; `from_raw_fd` takes over
            // ownership of the descriptor so it is closed exactly once.
            let stream = unsafe { std::net::TcpStream::from_raw_fd(fd) };
            Transport::Tcp(TcpStream::from_std(stream).map_err(io_error)?)
        }
        FdKind::Stream => {
            set_nonblocking(fd).map_err(io_error)?;
            // SAFETY: `fd` was just verified to be a Unix socket; `from_raw_fd` takes over
            // ownership of the descriptor so it is closed exactly once.
            let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
            Transport::Stream(UnixStream::from_std(stream).map_err(io_error)?)
        }
        FdKind::Pipe => {
            set_nonblocking(fd).map_err(io_error)?;
            // SAFETY: `fd` was just verified to be a pipe; `from_raw_fd` takes over
            // ownership of the descriptor so it is closed exactly once.
            let fd = unsafe { OwnedFd::from_raw_fd(fd) };
            // SAFETY: `register` requires a non-blocking descriptor that stays open and
            // keeps its identity for the lifetime of the `AsyncFd`, which the `OwnedFd`
            // guarantees after the `set_nonblocking` above.
            Transport::Pipe(
                unsafe { AsyncFd::register(fd) }.map_err(|error| io_error(error.into()))?,
            )
        }
        kind => return Err(invalid_fd_type(kind)),
    };
    Ok(insert_connection(state, stream))
}

#[cfg(windows)]
#[op2(fast)]
pub(super) fn op_net_from_fd(_fd: i32) -> Result<u32, JsErrorBox> {
    Err(JsErrorBox::coded(
        "ENOTSUP",
        "socket handles are not supported on Windows yet",
    ))
}

#[cfg(unix)]
#[op2(fast)]
pub(super) fn op_net_listen_fd(state: &OpState, fd: i32) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    let kind = fd_kind(fd);
    if !matches!(kind, FdKind::Tcp | FdKind::Stream) {
        return Err(invalid_fd_type(kind));
    }
    set_nonblocking(fd).map_err(io_error)?;
    // SAFETY: `fd` was verified above to be a TCP or Unix socket, which is what
    // `listen(2)` requires; it reports a failure through its return value.
    if unsafe { libc::listen(fd, 511) } != 0 {
        return Err(io_error(io::Error::last_os_error()));
    }
    let inner = if matches!(kind, FdKind::Tcp) {
        // SAFETY: `fd` is a listening TCP socket; `from_raw_fd` takes over ownership of
        // the descriptor so it is closed exactly once.
        let listener = unsafe { std::net::TcpListener::from_raw_fd(fd) };
        let local = listener
            .local_addr()
            .map_or_default(|address| address.to_string());
        ListenerInner::Tcp {
            listener: tokio::net::TcpListener::from_std(listener).map_err(io_error)?,
            local,
        }
    } else {
        // SAFETY: `fd` is a listening Unix socket; `from_raw_fd` takes over ownership of
        // the descriptor so it is closed exactly once.
        let std_listener = unsafe { std::os::unix::net::UnixListener::from_raw_fd(fd) };
        let listener = tokio::net::UnixListener::from_std(std_listener).map_err(io_error)?;
        let local = path_name(listener.local_addr());
        ListenerInner::Unix {
            listener,
            local,
            path: None,
        }
    };
    let id = state.next_listener_id();
    state
        .listeners
        .borrow_mut()
        .insert(id, Rc::new(Listener::new(inner)));
    Ok(id)
}

#[cfg(windows)]
#[op2(fast)]
pub(super) fn op_net_listen_fd(_fd: i32) -> Result<u32, JsErrorBox> {
    Err(JsErrorBox::coded(
        "ENOTSUP",
        "socket handles are not supported on Windows yet",
    ))
}
