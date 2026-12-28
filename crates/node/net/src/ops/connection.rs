use std::cell::{Cell, RefCell};
use std::future::Future;
use std::io::{self, IoSlice};
use std::net::SocketAddr;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};
#[cfg(windows)]
use std::time::Duration;

#[cfg(windows)]
use thinpack_core::uv::{UV_ENOENT, UV_ENOTSOCK};
use thinpack_ops::{JsErrorBox, OpState, op2};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::ClientOptions;
use tokio::sync::oneshot;

use super::transport::Transport;
#[cfg(windows)]
use super::transport::pipe_transport;
use super::{CancelFlag, NetState, bad_connection, cancelled, io_error, option_error};

const INITIAL_READ_HINT: usize = 16_384;
const MIN_READ_HINT: usize = 8_192;
const MAX_READ_HINT: usize = 65_536;

pub(super) struct Connection {
    stream: Transport,
    read_hint: Cell<usize>,
    read_cancel: CancelFlag,
    local: String,
    remote: String,
}

pub(super) fn insert_connection(state: &NetState, stream: Transport) -> u32 {
    let (local, remote) = stream.addresses();
    insert_connection_with_addresses(state, stream, local, remote)
}

pub(super) fn insert_tcp_connection(state: &NetState, stream: TcpStream, peer: SocketAddr) -> u32 {
    let local = stream
        .local_addr()
        .map_or_default(|address| address.to_string());
    let remote = peer.to_string();
    insert_connection_with_addresses(state, Transport::Tcp(stream), local, remote)
}

fn insert_connection_with_addresses(
    state: &NetState,
    stream: Transport,
    local: String,
    remote: String,
) -> u32 {
    let id = state.next_connection_id();
    state.connections.borrow_mut().insert(
        id,
        Rc::new(Connection {
            stream,
            read_hint: Cell::new(INITIAL_READ_HINT),
            read_cancel: CancelFlag::new(),
            local,
            remote,
        }),
    );
    id
}

fn connection_of(state: &NetState, id: u32) -> Result<Rc<Connection>, JsErrorBox> {
    state
        .connections
        .borrow()
        .get(&id)
        .map(Rc::clone)
        .ok_or_else(bad_connection)
}

#[op2]
pub(super) fn op_net_cancel_connect(state: &OpState, attempt: u32) {
    let state = state.borrow::<Rc<NetState>>();
    if let Some(sender) = state.connect_cancels.borrow_mut().remove(&attempt) {
        let _ = sender.send(());
    }
}

async fn with_connect_cancel<F>(
    state: &NetState,
    attempt: u32,
    connect: F,
) -> Result<u32, JsErrorBox>
where
    F: Future<Output = Result<u32, JsErrorBox>>,
{
    let (sender, cancelled_signal) = oneshot::channel();
    state.connect_cancels.borrow_mut().insert(attempt, sender);
    let result = tokio::select! {
        result = connect => result,
        _ = cancelled_signal => Err(cancelled("connect aborted")),
    };
    state.connect_cancels.borrow_mut().remove(&attempt);
    result
}

#[op2(async(lazy))]
pub(super) async fn op_net_connect(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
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
#[op2(async(lazy))]
pub(super) async fn op_net_connect_unix(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
    with_connect_cancel(&state, attempt, connect_unix(&state, path)).await
}

#[cfg(unix)]
async fn connect_unix(state: &NetState, path: String) -> Result<u32, JsErrorBox> {
    let stream = UnixStream::connect(&path).await.map_err(io_error)?;
    Ok(insert_connection(state, Transport::Stream(stream)))
}

#[cfg(windows)]
#[op2(async(lazy))]
pub(super) async fn op_net_connect_unix(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
    with_connect_cancel(&state, attempt, connect_pipe(&state, path)).await
}

#[cfg(windows)]
fn is_windows_pipe_path(path: &str) -> bool {
    let Some(prefix) = path.as_bytes().get(..9) else {
        return false;
    };
    prefix.eq_ignore_ascii_case(br"\\.\pipe\")
        || prefix.eq_ignore_ascii_case(br"\\?\pipe\")
        || prefix.eq_ignore_ascii_case(b"//./pipe/")
        || prefix.eq_ignore_ascii_case(b"//?/pipe/")
}

#[cfg(windows)]
async fn connect_pipe(state: &NetState, path: String) -> Result<u32, JsErrorBox> {
    const ERROR_PIPE_BUSY: i32 = 231;
    const MAX_BUSY_RETRIES: usize = 200;

    if !is_windows_pipe_path(&path) {
        let code = if std::fs::metadata(&path).is_ok() {
            UV_ENOTSOCK
        } else {
            UV_ENOENT
        };
        return Err(JsErrorBox::new("Error", code.to_string()));
    }

    for attempt in 0..=MAX_BUSY_RETRIES {
        match ClientOptions::new().open(&path) {
            Ok(client) => {
                return Ok(insert_connection(
                    state,
                    Transport::Pipe(pipe_transport(client)),
                ));
            }
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempt < MAX_BUSY_RETRIES =>
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            Err(error) => return Err(io_error(error)),
        }
    }
    unreachable!("loop returns on final attempt")
}

#[op2]
pub(super) fn op_net_cancel_read(state: &OpState, id: u32) {
    let state = state.borrow::<Rc<NetState>>();
    if let Some(connection) = state.connections.borrow().get(&id) {
        connection.read_cancel.cancel();
    }
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_net_read(
    state: Rc<RefCell<OpState>>,
    id: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
    let Some(connection) = state.connections.borrow().get(&id).cloned() else {
        #[cfg(windows)]
        if state.take_pipe_eof(id) {
            return Ok(Vec::new());
        }
        return Err(bad_connection());
    };
    let hint = connection.read_hint.get();
    let Some(result) = connection
        .read_cancel
        .race_once(connection.stream.read_vec(hint))
        .await
    else {
        // A Windows pipe shutdown cancels the pending read; report EOF so
        // the JS pump sees `end` rather than an error.
        #[cfg(windows)]
        if state.take_pipe_eof(id) {
            return Ok(Vec::new());
        }
        return Err(cancelled("read aborted"));
    };
    let mut buffer = result.map_err(io_error)?;
    let read = buffer.len();
    if read >= hint {
        connection.read_hint.set(MAX_READ_HINT);
    } else if read > 0 && read <= 2048 {
        connection.read_hint.set(MIN_READ_HINT);
    }
    if read > 256 && buffer.capacity() > read.saturating_mul(4) {
        buffer.shrink_to_fit();
    }
    Ok(buffer)
}

macro_rules! try_write_prefix {
    ($stream:expr, $data:expr) => {{
        let mut offset = 0;
        let limit = $data.len().min(i32::MAX as usize);
        while offset < limit {
            match $stream.try_write(&$data[offset..limit]) {
                Ok(0) => return Err(io_error(io::ErrorKind::WriteZero.into())),
                Ok(written) => offset += written,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(io_error(error)),
            }
        }
        offset
    }};
}

macro_rules! try_write_vectored_prefix {
    ($stream:expr, $slices:expr) => {{
        let mut bufs: &mut [IoSlice<'_>] = $slices;
        let mut total = 0usize;
        IoSlice::advance_slices(&mut bufs, 0);
        while !bufs.is_empty() && total < i32::MAX as usize {
            match $stream.try_write_vectored(bufs) {
                Ok(0) => return Err(io_error(io::ErrorKind::WriteZero.into())),
                Ok(written) => {
                    total += written;
                    IoSlice::advance_slices(&mut bufs, written);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => return Err(io_error(error)),
            }
        }
        total
    }};
}

fn try_write_connection(connection: &Connection, data: &[u8]) -> Result<usize, JsErrorBox> {
    Ok(match &connection.stream {
        Transport::Tcp(stream) => try_write_prefix!(stream, data),
        #[cfg(unix)]
        Transport::Stream(stream) => try_write_prefix!(stream, data),
        Transport::Pipe(_) => 0,
    })
}

fn try_write_vectored_connection(
    connection: &Connection,
    slices: &mut [IoSlice<'_>],
) -> Result<usize, JsErrorBox> {
    Ok(match &connection.stream {
        Transport::Tcp(stream) => try_write_vectored_prefix!(stream, slices),
        #[cfg(unix)]
        Transport::Stream(stream) => try_write_vectored_prefix!(stream, slices),
        Transport::Pipe(_) => 0,
    })
}

#[op2]
pub(super) fn op_net_try_write(
    state: &OpState,
    id: u32,
    #[buffer] data: &[u8],
) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    let connection = connection_of(state, id)?;
    let written = try_write_connection(&connection, data)?;
    Ok(u32::try_from(written).unwrap_or(u32::MAX))
}

#[op2]
pub(super) fn op_net_try_writev(
    state: &OpState,
    id: u32,
    #[buffer] a: &[u8],
    #[buffer] b: &[u8],
    #[buffer] c: Option<&[u8]>,
    #[buffer] d: Option<&[u8]>,
) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    let connection = connection_of(state, id)?;
    let mut slices = [
        IoSlice::new(a),
        IoSlice::new(b),
        IoSlice::new(c.unwrap_or(&[])),
        IoSlice::new(d.unwrap_or(&[])),
    ];
    let count = if d.is_some() {
        4
    } else if c.is_some() {
        3
    } else {
        2
    };
    let written = try_write_vectored_connection(&connection, &mut slices[..count])?;
    Ok(u32::try_from(written).unwrap_or(u32::MAX))
}

#[op2(async)]
pub(super) async fn op_net_write(
    state: Rc<RefCell<OpState>>,
    id: u32,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
    let connection = connection_of(&state, id)?;
    let offset = try_write_connection(&connection, &data)?;
    if offset < data.len() {
        connection
            .stream
            .write_all(&data[offset..])
            .await
            .map_err(io_error)?;
    }
    Ok(u32::try_from(data.len()).unwrap_or(u32::MAX))
}

#[op2]
pub(super) fn op_net_shutdown(state: &OpState, id: u32) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    shutdown(state, id, 1)
}

#[op2]
pub(super) fn op_net_close(state: &OpState, id: u32) {
    let state = state.borrow::<Rc<NetState>>();
    #[cfg(windows)]
    state.take_pipe_eof(id);
    let Some(connection) = state.connections.borrow_mut().remove(&id) else {
        return;
    };
    connection.read_cancel.cancel();
    let _ = connection.stream.shutdown(2);
}

#[op2]
#[string]
pub(super) fn op_net_info(state: &OpState, id: u32) -> String {
    let state = state.borrow::<Rc<NetState>>();
    state.connections.borrow().get(&id).map_or_else(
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

#[op2]
pub(super) fn op_net_set_no_delay(
    state: &OpState,
    id: u32,
    no_delay: bool,
) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    connection_of(state, id)?
        .stream
        .set_no_delay(no_delay)
        .map_err(option_error)
}

#[op2]
pub(super) fn op_net_set_keep_alive(
    state: &OpState,
    id: u32,
    enable: bool,
    delay_seconds: u32,
) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    connection_of(state, id)?
        .stream
        .set_keep_alive(enable, delay_seconds)
        .map_err(option_error)
}

fn shutdown(state: &NetState, id: u32, how: i32) -> Result<(), JsErrorBox> {
    let connection = connection_of(state, id)?;
    #[cfg(windows)]
    if matches!(connection.stream, Transport::Pipe(_)) {
        // Named pipes have no half-close. Cancel the pending read, then drop the table
        // entry so the handle closes and the peer sees EOF. The read op maps this
        // particular cancellation to EOF.
        state.shutdown_reads.borrow_mut().insert(id);
        connection.read_cancel.cancel();
        state.connections.borrow_mut().remove(&id);
        return Ok(());
    }
    connection.stream.shutdown(how).map_err(io_error)
}

/// A native socket taken from the `net` table for TLS or HTTP/2 to drive.
#[derive(Debug)]
pub enum TakenStream {
    Tcp(TcpStream),
    #[cfg(unix)]
    Unix(UnixStream),
}

impl AsyncRead for TakenStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_read(cx, buf),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TakenStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_write(cx, buf),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_flush(cx),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_shutdown(cx),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Tcp(stream) => Pin::new(stream).poll_write_vectored(cx, bufs),
            #[cfg(unix)]
            Self::Unix(stream) => Pin::new(stream).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Tcp(stream) => stream.is_write_vectored(),
            #[cfg(unix)]
            Self::Unix(stream) => stream.is_write_vectored(),
        }
    }
}

#[derive(Debug)]
pub enum TakeStreamError {
    NotFound,
    Busy,
    NotTcp,
}

impl TakeStreamError {
    /// Maps this error to a JS error with the matching code and message for `protocol`.
    #[must_use]
    pub fn into_js_error(self, protocol: &str) -> JsErrorBox {
        match self {
            Self::NotFound => JsErrorBox::coded("EBADF", "unknown connection"),
            Self::Busy => JsErrorBox::coded("EBUSY", "connection is busy"),
            Self::NotTcp => JsErrorBox::coded(
                "ERR_NOT_IMPLEMENTED",
                format!("{protocol} over a named pipe or descriptor"),
            ),
        }
    }
}

/// Takes a native socket out of the connection table, so TLS or HTTP/2 can take over
/// the socket directly without re-registering it on the Tokio reactor.
///
/// # Errors
///
/// Returns [`TakeStreamError::NotFound`] for an unknown id, [`TakeStreamError::Busy`]
/// while another op still holds the connection, and [`TakeStreamError::NotTcp`] for a
/// platform transport that is not a TCP or Unix socket (a named pipe or descriptor).
pub fn take_transport(state: &OpState, id: u32) -> Result<TakenStream, TakeStreamError> {
    let state = state.borrow::<Rc<NetState>>();
    let entry = state
        .connections
        .borrow_mut()
        .remove(&id)
        .ok_or(TakeStreamError::NotFound)?;
    let connection = match Rc::try_unwrap(entry) {
        Ok(connection) => connection,
        Err(entry) => {
            state.connections.borrow_mut().insert(id, entry);
            return Err(TakeStreamError::Busy);
        }
    };
    let Connection {
        stream,
        read_hint,
        read_cancel,
        local,
        remote,
    } = connection;
    match stream {
        Transport::Tcp(tcp) => Ok(TakenStream::Tcp(tcp)),
        #[cfg(unix)]
        Transport::Stream(unix) => Ok(TakenStream::Unix(unix)),
        // NotTcp is a caller error, not a socket death: put the connection back
        // like the Busy branch so the handle stays owned and usable instead of
        // silently closing the fd under the JS socket that still references it.
        stream => {
            state.connections.borrow_mut().insert(
                id,
                Rc::new(Connection {
                    stream,
                    read_hint,
                    read_cancel,
                    local,
                    remote,
                }),
            );
            Err(TakeStreamError::NotTcp)
        }
    }
}
