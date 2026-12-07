// `op2(async(lazy))` only accepts an `async fn`, so ops whose body has nothing to await
// still have to be async.
#![expect(
    clippy::unused_async,
    clippy::unused_async_trait_impl,
    reason = "`op2(async(lazy))` rejects a non-async op fn"
)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
#[cfg(unix)]
use std::mem::size_of;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use deno_core::{OpDecl, OpState, op2};
use deno_error::JsErrorBox;
#[cfg(unix)]
use tokio::io::unix::AsyncFd;
#[cfg(windows)]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};

const EBADF: i32 = 9;

pub(crate) const OPS: &[OpDecl] = &[
    op_net_listen(),
    op_net_listen_unix(),
    op_net_listen_fd(),
    op_net_accept(),
    op_net_close_listener(),
    op_net_listen_info(),
    op_net_connect(),
    op_net_connect_unix(),
    op_net_from_fd(),
    op_net_cancel_read(),
    op_net_cancel_connect(),
    op_net_read(),
    op_net_write(),
    op_net_shutdown(),
    op_net_close(),
    op_net_info(),
    op_net_set_no_delay(),
    op_net_set_keep_alive(),
];

enum Transport {
    Tcp(TcpStream),
    #[cfg(unix)]
    Stream(UnixStream),
    #[cfg(unix)]
    Pipe(AsyncFd<OwnedFd>),
    #[cfg(windows)]
    Pipe(PipeTransport),
}

/// Named-pipe half of Node's path-based `net` on Windows; libuv uses named
/// pipes for `net.connect(path)` and `server.listen(path)` there.
///
/// Reads and writes are split so the connection's read pump does not hold a
/// lock the write side needs. A single mutex around the pipe deadlocks as soon
/// as both directions are used.
#[cfg(windows)]
struct PipeTransport {
    read: tokio::sync::Mutex<Box<dyn AsyncRead + Unpin + Send>>,
    write: tokio::sync::Mutex<Box<dyn AsyncWrite + Unpin + Send>>,
}

#[cfg(windows)]
fn pipe_transport<T>(pipe: T) -> PipeTransport
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read, write) = tokio::io::split(pipe);
    PipeTransport {
        read: tokio::sync::Mutex::new(Box::new(read)),
        write: tokio::sync::Mutex::new(Box::new(write)),
    }
}
macro_rules! read_ready {
    ($stream:expr, $buffer:expr) => {{
        loop {
            $stream.readable().await?;
            match $stream.try_read($buffer) {
                Ok(read) => break Ok(read),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => break Err(error),
            }
        }
    }};
}

macro_rules! write_ready {
    ($stream:expr, $data:expr) => {{
        let mut offset = 0;
        while offset < $data.len() {
            $stream.writable().await?;
            match $stream.try_write(&$data[offset..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(written) => offset += written,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }};
}

impl Transport {
    const fn kind(&self) -> &'static str {
        match self {
            Self::Tcp(_) => "tcp",
            #[cfg(unix)]
            Self::Stream(_) | Self::Pipe(_) => "stream",
            #[cfg(windows)]
            Self::Pipe(_) => "stream",
        }
    }

    async fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tcp(stream) => read_ready!(stream, buffer),
            #[cfg(unix)]
            Self::Stream(stream) => read_ready!(stream, buffer),
            #[cfg(unix)]
            Self::Pipe(fd) => pipe_read(fd, buffer).await,
            #[cfg(windows)]
            Self::Pipe(pipe) => pipe.read.lock().await.read(buffer).await,
        }
    }

    async fn write_all(&self, data: &[u8]) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => write_ready!(stream, data),
            #[cfg(unix)]
            Self::Stream(stream) => write_ready!(stream, data),
            #[cfg(unix)]
            Self::Pipe(fd) => pipe_write(fd, data).await,
            #[cfg(windows)]
            Self::Pipe(pipe) => pipe.write.lock().await.write_all(data).await,
        }
    }
    fn addresses(&self) -> (String, String) {
        match self {
            Self::Tcp(stream) => (
                stream
                    .local_addr()
                    .map(|address| address.to_string())
                    .unwrap_or_default(),
                stream
                    .peer_addr()
                    .map(|address| address.to_string())
                    .unwrap_or_default(),
            ),
            #[cfg(unix)]
            Self::Stream(stream) => (
                path_name(stream.local_addr()),
                path_name(stream.peer_addr()),
            ),
            #[cfg(unix)]
            Self::Pipe(_) => (String::new(), String::new()),
            #[cfg(windows)]
            Self::Pipe(_) => (String::new(), String::new()),
        }
    }
    fn shutdown(&self, how: i32) -> io::Result<()> {
        use std::net::Shutdown;

        use socket2::SockRef;

        let shutdown = match how {
            0 => Shutdown::Read,
            1 => Shutdown::Write,
            _ => Shutdown::Both,
        };
        match self {
            Self::Tcp(stream) => SockRef::from(stream).shutdown(shutdown),
            #[cfg(unix)]
            Self::Stream(stream) => SockRef::from(stream).shutdown(shutdown),
            #[cfg(unix)]
            Self::Pipe(fd) => {
                // SAFETY: the descriptor stays open for the call because `self` owns it.
                if unsafe { libc::shutdown(fd.as_raw_fd(), how) } == 0 {
                    return Ok(());
                }
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ENOTSOCK) {
                    Ok(())
                } else {
                    Err(error)
                }
            }
            #[cfg(windows)]
            Self::Pipe(_) => Ok(()),
        }
    }
    fn set_no_delay(&self, no_delay: bool) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_nodelay(no_delay),
            #[cfg(unix)]
            Self::Stream(_) | Self::Pipe(_) => Ok(()),
            #[cfg(windows)]
            Self::Pipe(_) => Ok(()),
        }
    }
    fn set_keep_alive(&self, enable: bool, delay_seconds: u32) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => {
                use socket2::{SockRef, TcpKeepalive};
                use std::time::Duration;

                let socket = SockRef::from(stream);
                socket.set_keepalive(enable)?;
                if enable {
                    socket.set_tcp_keepalive(
                        &TcpKeepalive::new()
                            .with_time(Duration::from_secs(u64::from(delay_seconds))),
                    )?;
                }
                Ok(())
            }
            #[cfg(unix)]
            Self::Stream(_) | Self::Pipe(_) => Ok(()),
            #[cfg(windows)]
            Self::Pipe(_) => Ok(()),
        }
    }
}

#[cfg(unix)]
async fn pipe_read(fd: &AsyncFd<OwnedFd>, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        let mut ready = fd.readable().await?;
        if let Ok(result) = ready.try_io(|inner| {
            // SAFETY: `buffer` is a live writable slice of `buffer.len()` bytes and
            // `inner.as_raw_fd()` is the descriptor this guard reported readable.
            let read =
                unsafe { libc::read(inner.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            if read < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(read.cast_unsigned())
            }
        }) {
            return result;
        }
    }
}

#[cfg(unix)]
async fn pipe_write(fd: &AsyncFd<OwnedFd>, data: &[u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < data.len() {
        let mut ready = fd.writable().await?;
        match ready.try_io(|inner| {
            // SAFETY: `data[offset..]` is a live readable slice of `data.len() - offset`
            // bytes and `inner.as_raw_fd()` is the descriptor this guard reported writable.
            let written = unsafe {
                libc::write(
                    inner.as_raw_fd(),
                    data[offset..].as_ptr().cast(),
                    data.len() - offset,
                )
            };
            if written < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(written.cast_unsigned())
            }
        }) {
            Ok(Ok(0)) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(Ok(written)) => offset += written,
            Ok(Err(error)) => return Err(error),
            Err(_) => {}
        }
    }
    Ok(())
}

#[cfg(unix)]
fn path_name(address: io::Result<tokio::net::unix::SocketAddr>) -> String {
    address
        .ok()
        .and_then(|address| address.as_pathname().map(|path| path.display().to_string()))
        .unwrap_or_default()
}

fn option_error(error: io::Error) -> JsErrorBox {
    if error.kind() == io::ErrorKind::Unsupported {
        JsErrorBox::new("Error", format!("ENOTSUP\0{error}"))
    } else {
        io_error(error)
    }
}

struct Connection {
    stream: Arc<Transport>,
    read_buffer: Arc<tokio::sync::Mutex<Vec<u8>>>,
    local: String,
    remote: String,
}

#[derive(Default)]
pub(crate) struct NetState {
    connections: Mutex<HashMap<u32, Connection>>,
    listeners: Mutex<HashMap<u32, Arc<Listener>>>,
    read_cancelled: Mutex<HashSet<u32>>,
    #[cfg(windows)]
    shutdown_reads: Mutex<HashSet<u32>>,
    connect_cancels: thinpack_core::CancelTable,
    read_cancels: thinpack_core::CancelTable,
    accept_cancels: thinpack_core::CancelTable,
}

impl NetState {
    fn connections(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Connection>> {
        self.connections.lock().expect("connection table")
    }

    fn listeners(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<Listener>>> {
        self.listeners.lock().expect("listener table")
    }

    fn read_cancelled(&self) -> std::sync::MutexGuard<'_, HashSet<u32>> {
        self.read_cancelled.lock().expect("net read cancelled")
    }
}

#[cfg(windows)]
impl NetState {
    fn take_pipe_eof(&self, id: u32) -> bool {
        self.shutdown_reads
            .lock()
            .expect("net shutdown reads")
            .remove(&id)
    }
}

#[cfg(unix)]
impl Drop for NetState {
    fn drop(&mut self) {
        for listener in self.listeners.get_mut().expect("listener table").values() {
            if let Listener::Unix {
                path: Some(path), ..
            } = listener.as_ref()
            {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

static CONNECTIONS: thinpack_core::IdCounter = thinpack_core::IdCounter::new();
static LISTENERS: thinpack_core::IdCounter = thinpack_core::IdCounter::new();

fn insert_connection(state: &NetState, stream: Transport) -> u32 {
    let (local, remote) = stream.addresses();
    let id = CONNECTIONS.next();
    state.connections().insert(
        id,
        Connection {
            stream: Arc::new(stream),
            read_buffer: Arc::new(tokio::sync::Mutex::new(Vec::new())),
            local,
            remote,
        },
    );
    id
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "`io::Error` is a `map_err` sink: taking a reference would only force a closure at every call site"
)]
fn io_error(error: io::Error) -> JsErrorBox {
    let errno = deno_core::uv_compat::io_error_to_uv(&error);
    JsErrorBox::new("Error", errno.to_string())
}

fn cancelled(detail: &str) -> JsErrorBox {
    JsErrorBox::new("Error", format!("ECANCELED\0{detail}"))
}

fn bad_connection() -> JsErrorBox {
    JsErrorBox::new("Error", format!("-{EBADF}"))
}

#[op2(fast)]
fn op_net_cancel_connect(state: &OpState, attempt: u32) {
    let state = state.borrow::<Arc<NetState>>();
    let _ = state.connect_cancels.cancel(attempt);
}

async fn with_connect_cancel<F>(
    state: &NetState,
    attempt: u32,
    connect: F,
) -> Result<u32, JsErrorBox>
where
    F: Future<Output = Result<u32, JsErrorBox>>,
{
    let cancelled_signal = state.connect_cancels.register(attempt);
    let result = tokio::select! {
        result = connect => result,
        _ = cancelled_signal => Err(cancelled("connect aborted")),
    };
    state.connect_cancels.remove(attempt);
    result
}

#[op2(async(lazy), fast)]
async fn op_net_connect(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    with_connect_cancel(&state, attempt, connect_tcp(&state, host, port)).await
}

async fn connect_tcp(state: &NetState, host: String, port: u16) -> Result<u32, JsErrorBox> {
    let stream = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(io_error)?;
    let _ = stream.set_nodelay(true);
    Ok(insert_connection(state, Transport::Tcp(stream)))
}

#[cfg(unix)]
#[op2(async(lazy), fast)]
async fn op_net_connect_unix(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    with_connect_cancel(&state, attempt, connect_unix(&state, path)).await
}

#[cfg(unix)]
async fn connect_unix(state: &NetState, path: String) -> Result<u32, JsErrorBox> {
    let stream = UnixStream::connect(&path).await.map_err(io_error)?;
    Ok(insert_connection(state, Transport::Stream(stream)))
}

#[cfg(windows)]
#[op2(async(lazy), fast)]
async fn op_net_connect_unix(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    with_connect_cancel(&state, attempt, connect_pipe(&state, path)).await
}

#[cfg(windows)]
async fn connect_pipe(state: &NetState, path: String) -> Result<u32, JsErrorBox> {
    let client = ClientOptions::new().open(&path).map_err(io_error)?;
    Ok(insert_connection(
        state,
        Transport::Pipe(pipe_transport(client)),
    ))
}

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
    let mut socket_type: libc::c_int = 0;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "`size_of::<libc::c_int>()` is 4 on every supported platform"
    )]
    let mut length = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `socket_type` and `length` are live and of the size `length` describes;
    // `getsockopt` reports a bad descriptor through its return value.
    let got = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_TYPE,
            (&raw mut socket_type).cast(),
            &raw mut length,
        )
    };
    if got != 0 {
        return FdKind::Unknown;
    }
    match (socket_type, socket_family(fd)) {
        (libc::SOCK_STREAM, libc::AF_INET | libc::AF_INET6) => FdKind::Tcp,
        (libc::SOCK_STREAM, libc::AF_UNIX) => FdKind::Stream,
        (libc::SOCK_DGRAM, libc::AF_INET | libc::AF_INET6) => FdKind::Udp,
        _ => FdKind::Unknown,
    }
}

#[cfg(unix)]
fn socket_family(fd: RawFd) -> libc::c_int {
    // SAFETY: `libc::sockaddr_storage` is a plain C struct of integers, so an all-zero
    // bit pattern is a valid value.
    let mut address: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "`sockaddr_storage` is 128 bytes on every supported platform"
    )]
    let mut length = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
    // SAFETY: `address` is a live `sockaddr_storage`, which is large enough for any
    // socket address the kernel fills in, and `length` describes its size exactly.
    let got = unsafe { libc::getsockname(fd, (&raw mut address).cast(), &raw mut length) };
    if got == 0 {
        libc::c_int::from(address.ss_family)
    } else {
        -1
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
#[op2(fast)]
fn op_net_from_fd(state: &OpState, fd: i32) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Arc<NetState>>();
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

#[cfg(unix)]
fn invalid_fd_type(kind: FdKind) -> JsErrorBox {
    JsErrorBox::new("Error", format!("ERR_INVALID_FD_TYPE\0{}", kind.name()))
}

#[cfg(windows)]
#[op2(fast)]
fn op_net_from_fd(_fd: i32) -> Result<u32, JsErrorBox> {
    Err(JsErrorBox::new(
        "Error",
        "ENOTSUP\0socket handles are not supported on Windows yet",
    ))
}

#[op2(fast)]
fn op_net_cancel_read(state: &OpState, id: u32) {
    let state = state.borrow::<Arc<NetState>>();
    state.read_cancelled().insert(id);
    let _ = state.read_cancels.cancel(id);
}

#[op2(async(lazy), fast)]
#[buffer]
async fn op_net_read(state: Rc<RefCell<OpState>>, id: u32) -> Result<Box<[u8]>, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    let (stream, read_buffer) = {
        let connections = state.connections();
        let Some(connection) = connections.get(&id) else {
            #[cfg(windows)]
            if state.take_pipe_eof(id) {
                return Ok(Box::new([]));
            }
            return Err(bad_connection());
        };
        (
            Arc::clone(&connection.stream),
            Arc::clone(&connection.read_buffer),
        )
    };
    let mut buffer = read_buffer.lock().await;
    buffer.resize(65536, 0);
    if state.read_cancelled().remove(&id) {
        return Err(cancelled("read aborted"));
    }
    let cancelled_signal = state.read_cancels.register(id);
    let outcome = tokio::select! {
        result = stream.read(&mut buffer) => Some(result),
        _ = cancelled_signal => None,
    };
    state.read_cancels.remove(id);
    state.read_cancelled().remove(&id);
    let read = match outcome {
        Some(result) => result.map_err(io_error)?,
        None => {
            // A Windows pipe shutdown cancels the pending read; report EOF so
            // the JS pump sees `end` rather than an error.
            #[cfg(windows)]
            if state.take_pipe_eof(id) {
                return Ok(Box::new([]));
            }
            return Err(cancelled("read aborted"));
        }
    };
    Ok(buffer[..read].into())
}

#[op2(async(lazy), fast)]
async fn op_net_write(
    state: Rc<RefCell<OpState>>,
    id: u32,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    stream_of(&state, id)?
        .write_all(&data)
        .await
        .map_err(io_error)?;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "op buffers come from V8 typed arrays, whose length stays below `u32::MAX`"
    )]
    let written = data.len() as u32;
    Ok(written)
}

#[op2(async(lazy), fast)]
async fn op_net_shutdown(state: Rc<RefCell<OpState>>, id: u32) -> Result<(), JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    shutdown(&state, id, 1)
}

#[op2(fast)]
fn op_net_close(state: &OpState, id: u32) {
    let state = state.borrow::<Arc<NetState>>();
    state.read_cancelled().remove(&id);
    #[cfg(windows)]
    state.take_pipe_eof(id);
    let Some(connection) = state.connections().remove(&id) else {
        return;
    };
    let _ = connection.stream.shutdown(2);
}

#[op2]
#[string]
fn op_net_info(state: &OpState, id: u32) -> String {
    let state = state.borrow::<Arc<NetState>>();
    state.connections().get(&id).map_or_else(
        || "\0\0".to_owned(),
        |connection| {
            format!(
                "{}\0{}\0{}",
                connection.stream.kind(),
                connection.local,
                connection.remote
            )
        },
    )
}

#[op2(fast)]
fn op_net_set_no_delay(state: &OpState, id: u32, no_delay: bool) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Arc<NetState>>();
    stream_of(state, id)?
        .set_no_delay(no_delay)
        .map_err(option_error)
}

#[op2(fast)]
fn op_net_set_keep_alive(
    state: &OpState,
    id: u32,
    enable: bool,
    delay_seconds: u32,
) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Arc<NetState>>();
    stream_of(state, id)?
        .set_keep_alive(enable, delay_seconds)
        .map_err(option_error)
}

fn shutdown(state: &NetState, id: u32, how: i32) -> Result<(), JsErrorBox> {
    let stream = stream_of(state, id)?;
    #[cfg(windows)]
    if matches!(&*stream, Transport::Pipe(_)) {
        // Named pipes have no half-close. Cancel the pending read (it wakes on
        // state.read_cancels), then drop the table entry so the handle closes and the
        // peer sees EOF. The read op maps this particular cancellation to EOF.
        state
            .shutdown_reads
            .lock()
            .expect("net shutdown reads")
            .insert(id);
        let _ = state.read_cancels.cancel(id);
        state.connections().remove(&id);
        return Ok(());
    }
    stream.shutdown(how).map_err(io_error)
}

#[derive(Debug)]
pub enum TakeStreamError {
    NotFound,
    Busy,
    NotTcp,
    Io(std::io::Error),
}

/// Takes the TCP stream out of the connection table, so TLS or HTTP/2 can take over
/// the socket.
///
/// # Errors
///
/// Returns [`TakeStreamError::NotFound`] for an unknown id, [`TakeStreamError::Busy`]
/// while another op still holds the connection, [`TakeStreamError::NotTcp`] for a Unix
/// socket or pipe, and [`TakeStreamError::Io`] when the std stream handoff fails.
///
/// # Panics
///
/// Panics if the connection table lock is poisoned.
pub fn take_stream(state: &OpState, id: u32) -> Result<TcpStream, TakeStreamError> {
    let state = state.borrow::<Arc<NetState>>();
    let entry = state
        .connections()
        .remove(&id)
        .ok_or(TakeStreamError::NotFound)?;
    let Connection {
        stream,
        read_buffer,
        local,
        remote,
    } = entry;
    let transport = match Arc::try_unwrap(stream) {
        Ok(transport) => transport,
        Err(stream) => {
            state.connections().insert(
                id,
                Connection {
                    stream,
                    read_buffer,
                    local,
                    remote,
                },
            );
            return Err(TakeStreamError::Busy);
        }
    };
    let stream = match transport {
        Transport::Tcp(stream) => stream,
        // NotTcp is a caller error, not a socket death: put the connection back
        // like the Busy branch so the handle stays owned and usable instead of
        // silently closing the fd under the JS socket that still references it.
        transport => {
            state.connections().insert(
                id,
                Connection {
                    stream: Arc::new(transport),
                    read_buffer,
                    local,
                    remote,
                },
            );
            return Err(TakeStreamError::NotTcp);
        }
    };
    let stream = stream.into_std().map_err(TakeStreamError::Io)?;
    TcpStream::from_std(stream).map_err(TakeStreamError::Io)
}

fn stream_of(state: &NetState, id: u32) -> Result<Arc<Transport>, JsErrorBox> {
    state
        .connections()
        .get(&id)
        .map(|connection| Arc::clone(&connection.stream))
        .ok_or_else(bad_connection)
}

enum Listener {
    Tcp {
        listener: tokio::net::TcpListener,
        local: String,
    },
    #[cfg(unix)]
    Unix {
        listener: tokio::net::UnixListener,
        local: String,
        path: Option<String>,
    },
    #[cfg(windows)]
    Pipe {
        server: tokio::sync::Mutex<NamedPipeServer>,
        name: String,
    },
}

impl Listener {
    fn local(&self) -> &str {
        match self {
            Self::Tcp { local, .. } => local,
            #[cfg(unix)]
            Self::Unix { local, .. } => local,
            #[cfg(windows)]
            Self::Pipe { name, .. } => name,
        }
    }
    const fn kind(&self) -> &'static str {
        match self {
            Self::Tcp { .. } => "tcp",
            #[cfg(unix)]
            Self::Unix { .. } => "unix",
            #[cfg(windows)]
            Self::Pipe { .. } => "unix",
        }
    }

    async fn accept(&self, state: &NetState) -> Result<u32, JsErrorBox> {
        match self {
            Self::Tcp { listener, .. } => {
                let (stream, _) = listener.accept().await.map_err(io_error)?;
                let _ = stream.set_nodelay(true);
                Ok(insert_connection(state, Transport::Tcp(stream)))
            }
            #[cfg(unix)]
            Self::Unix { listener, .. } => {
                let (stream, _) = listener.accept().await.map_err(io_error)?;
                Ok(insert_connection(state, Transport::Stream(stream)))
            }
            #[cfg(windows)]
            Self::Pipe { server, name } => {
                let mut server = server.lock().await;
                server.connect().await.map_err(io_error)?;
                let next = ServerOptions::new().create(name).map_err(io_error)?;
                let connected = std::mem::replace(&mut *server, next);
                Ok(insert_connection(
                    state,
                    Transport::Pipe(pipe_transport(connected)),
                ))
            }
        }
    }
}

#[op2(async(lazy), fast)]
async fn op_net_listen(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
    reuse_port: bool,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    let listener = if reuse_port {
        bind_reuse_port(&host, port).await.map_err(io_error)?
    } else {
        tokio::net::TcpListener::bind((host.as_str(), port))
            .await
            .map_err(io_error)?
    };
    let local = listener
        .local_addr()
        .map(|address| address.to_string())
        .unwrap_or_default();
    let id = LISTENERS.next();
    state
        .listeners()
        .insert(id, Arc::new(Listener::Tcp { listener, local }));
    Ok(id)
}

#[cfg(windows)]
async fn bind_reuse_port(host: &str, port: u16) -> io::Result<tokio::net::TcpListener> {
    // Winsock has no SO_REUSEPORT equivalent; plain bind matches Node's fallback.
    tokio::net::TcpListener::bind((host, port)).await
}

#[cfg(unix)]
async fn bind_reuse_port(host: &str, port: u16) -> io::Result<tokio::net::TcpListener> {
    use tokio::net::TcpSocket;

    let mut last_error = None;
    for address in tokio::net::lookup_host((host, port)).await? {
        let socket = if address.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        socket.set_reuseaddr(true)?;
        socket.set_reuseport(true)?;
        match socket.bind(address) {
            Ok(()) => return socket.listen(511),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .unwrap_or_else(|| io::Error::new(io::ErrorKind::AddrNotAvailable, "no address to bind")))
}

#[cfg(unix)]
#[op2(async(lazy), fast)]
async fn op_net_listen_unix(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    let listener = tokio::net::UnixListener::bind(&path).map_err(io_error)?;
    let id = LISTENERS.next();
    state.listeners().insert(
        id,
        Arc::new(Listener::Unix {
            listener,
            local: path.clone(),
            path: Some(path),
        }),
    );
    Ok(id)
}

#[cfg(unix)]
#[op2(fast)]
fn op_net_listen_fd(state: &OpState, fd: i32) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Arc<NetState>>();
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
    let listener = if matches!(kind, FdKind::Tcp) {
        // SAFETY: `fd` is a listening TCP socket; `from_raw_fd` takes over ownership of
        // the descriptor so it is closed exactly once.
        let listener = unsafe { std::net::TcpListener::from_raw_fd(fd) };
        let local = listener
            .local_addr()
            .map(|address| address.to_string())
            .unwrap_or_default();
        Listener::Tcp {
            listener: tokio::net::TcpListener::from_std(listener).map_err(io_error)?,
            local,
        }
    } else {
        // SAFETY: `fd` is a listening Unix socket; `from_raw_fd` takes over ownership of
        // the descriptor so it is closed exactly once.
        let std_listener = unsafe { std::os::unix::net::UnixListener::from_raw_fd(fd) };
        let listener = tokio::net::UnixListener::from_std(std_listener).map_err(io_error)?;
        let local = path_name(listener.local_addr());
        Listener::Unix {
            listener,
            local,
            path: None,
        }
    };
    let id = LISTENERS.next();
    state.listeners().insert(id, Arc::new(listener));
    Ok(id)
}

#[cfg(windows)]
#[op2(async(lazy), fast)]
async fn op_net_listen_unix(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    let server = ServerOptions::new().create(&path).map_err(io_error)?;
    let id = LISTENERS.next();
    state.listeners().insert(
        id,
        Arc::new(Listener::Pipe {
            server: tokio::sync::Mutex::new(server),
            name: path,
        }),
    );
    Ok(id)
}

#[cfg(windows)]
#[op2(fast)]
fn op_net_listen_fd(_fd: i32) -> Result<u32, JsErrorBox> {
    Err(JsErrorBox::new(
        "Error",
        "ENOTSUP\0socket handles are not supported on Windows yet",
    ))
}

#[op2(async(lazy), fast)]
async fn op_net_accept(state: Rc<RefCell<OpState>>, id: u32) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<NetState>>());
    let listener = state
        .listeners()
        .get(&id)
        .map(Arc::clone)
        .ok_or_else(bad_connection)?;
    let cancelled_signal = state.accept_cancels.register(id);
    let result = tokio::select! {
        accepted = listener.accept(&state) => accepted,
        _ = cancelled_signal => return Err(cancelled("accept aborted")),
    };
    state.accept_cancels.remove(id);
    result
}

#[op2(fast)]
fn op_net_close_listener(state: &OpState, id: u32) {
    let state = state.borrow::<Arc<NetState>>();
    let listener = state.listeners().remove(&id);
    let _ = state.accept_cancels.cancel(id);
    #[cfg(unix)]
    if let Some(Listener::Unix {
        path: Some(path), ..
    }) = listener.as_deref()
    {
        let _ = std::fs::remove_file(path);
    }
    #[cfg(windows)]
    let _ = listener;
}

#[op2]
#[string]
fn op_net_listen_info(state: &OpState, id: u32) -> String {
    let state = state.borrow::<Arc<NetState>>();
    state
        .listeners()
        .get(&id)
        .map_or_else(String::new, |listener| {
            format!("{}\0{}", listener.kind(), listener.local())
        })
}
