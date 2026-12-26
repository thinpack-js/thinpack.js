//! The IPC channel shared by `node:child_process` and `node:cluster`.
//!
//! Node builds both on the same primitive: a pipe (a socketpair on unix, a named pipe on
//! Windows) whose messages are either newline-delimited JSON or, in `'advanced'` mode,
//! four-byte big-endian length-prefixed serialized frames, as in Node's
//! `lib/internal/child_process/serialization.js`. The shared layer owns that pipe and its
//! table, keyed by a channel id that is independent of the spawned-process table entry:
//! one process can be a channel child and the parent of other channel children at the same
//! time, and the two sides must not share an id namespace.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::rc::Rc;
use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;
use thinpack_ops::{OpDecl, OpState, op2};

use crate::{ChildError, Spawned};

const CHANNEL_CHUNK: usize = 4096;
/// Bound synchronous IPC flushing on `process.exit()` so a busy peer receives
/// large queued messages while an unreading peer cannot hang exit forever.
const EXIT_FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

static ENTRIES: thinpack_core::IdCounter = thinpack_core::IdCounter::new();

/// A spawned child and the parent end of its IPC channel.
#[derive(Debug)]
pub struct SpawnedChannel {
    pub spawned: Spawned,
    /// The channel id the parent-side ops address.
    pub channel: u32,
    /// The parent end's descriptor on unix; `-1` where the channel has no descriptor.
    pub fd: i32,
}

fn io_error(error: io::Error) -> ChildError {
    // Node surfaces a broken channel as EPIPE/ECONNRESET with `syscall: 'write'`; keep the
    // symbolic code so the shared JavaScript layer can report the same shape.
    let code = match error.kind() {
        io::ErrorKind::BrokenPipe => "EPIPE",
        io::ErrorKind::ConnectionReset => "ECONNRESET",
        io::ErrorKind::NotConnected => "ENOTCONN",
        _ => "EIO",
    };
    ChildError::io(code, error)
}

type ChannelTable<T> = RefCell<FxHashMap<u32, Rc<T>>>;

fn channel_of<T>(channels: &ChannelTable<T>, id: u32) -> Result<Rc<T>, ChildError> {
    channels
        .borrow()
        .get(&id)
        .map(Rc::clone)
        .ok_or_else(|| ChildError::new("EPIPE", "IPC channel is closed"))
}

fn advance_parts(head: &mut &[u8], tail: &mut &[u8], written: usize) {
    if written >= head.len() {
        let tail_consumed = written - head.len();
        *head = &[];
        *tail = &tail[tail_consumed..];
    } else {
        *head = &head[written..];
    }
}

/// Validates the `NODE_CHANNEL_SERIALIZATION_MODE` value exactly as Node's IPC bootstrap
/// consumes it.
fn serialization_mode(mode: &str) -> Result<&'static str, ChildError> {
    match mode {
        "json" => Ok("json"),
        "advanced" => Ok("advanced"),
        other => Err(ChildError::new(
            "ERR_INVALID_ARG_VALUE",
            format!("options.serialization must be 'json' or 'advanced', got {other:?}"),
        )),
    }
}

#[derive(Default)]
struct FrameBuffer {
    bytes: Vec<u8>,
    start: usize,
    scanned: usize,
}

impl FrameBuffer {
    fn take_json(&mut self) -> Option<Result<String, ChildError>> {
        if let Some(length) = memchr::memchr(b'\n', &self.bytes[self.scanned..]) {
            let index = self.scanned + length;
            let frame = std::str::from_utf8(&self.bytes[self.start..index])
                .map(str::to_owned)
                .map_err(|_| ChildError::new("EINVAL", "the channel frame is not UTF-8"));
            self.advance(index + 1);
            Some(frame)
        } else {
            self.scanned = self.bytes.len();
            None
        }
    }

    /// Reads one Node `'advanced'` IPC frame: a big-endian uint32 payload length followed by
    /// the serialized bytes (`lib/internal/child_process/serialization.js`).
    fn take_advanced(&mut self) -> Option<Result<Vec<u8>, ChildError>> {
        let available = &self.bytes[self.start..];
        if available.len() < 4 {
            return None;
        }
        let length = u32::from_be_bytes([available[0], available[1], available[2], available[3]]);
        let Ok(length) = usize::try_from(length) else {
            return Some(Err(ChildError::new(
                "E2BIG",
                "the IPC frame length does not fit in memory",
            )));
        };
        let Some(total) = length.checked_add(4) else {
            return Some(Err(ChildError::new(
                "E2BIG",
                "the IPC frame length does not fit in memory",
            )));
        };
        if available.len() < total {
            return None;
        }
        let frame = available[4..total].to_vec();
        self.advance(self.start + total);
        Some(Ok(frame))
    }

    fn advance(&mut self, start: usize) {
        self.start = start;
        self.scanned = start;
        if self.start >= self.bytes.len() - self.start {
            let remaining = self.bytes.len() - self.start;
            self.bytes.copy_within(self.start.., 0);
            self.bytes.truncate(remaining);
            self.start = 0;
            self.scanned = 0;
        }
    }

    const fn is_empty(&self) -> bool {
        self.start == self.bytes.len()
    }
}

/// Ordered per-channel write backlog used when a synchronous non-blocking
/// `try_write` hits `WouldBlock` (e.g. a message larger than the OS socket
/// send buffer). All ops execute on the isolate thread, so `RefCell<WriteQueue>`
/// lets `send()`, async `flush`, and synchronous `process.exit()` flush share
/// one strict FIFO byte stream without contending across threads.
#[derive(Default)]
struct WriteQueue {
    chunks: VecDeque<(u32, Vec<u8>)>,
    offset: usize,
    next_ticket: u32,
    flushed_ticket: u32,
    error: Option<ChildError>,
}

impl WriteQueue {
    fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    const fn is_flushed(&self, target: u32) -> bool {
        self.flushed_ticket.wrapping_sub(target).cast_signed() >= 0
    }

    fn push(&mut self, bytes: Vec<u8>) -> u32 {
        let mut ticket = self.next_ticket.wrapping_add(1);
        if ticket == 0 {
            ticket = 1;
        }
        self.next_ticket = ticket;
        self.chunks.push_back((ticket, bytes));
        ticket
    }

    fn fail(&mut self, error: ChildError) {
        self.chunks.clear();
        self.offset = 0;
        if self.error.is_none() {
            self.error = Some(error);
        }
    }
}

#[cfg(unix)]
mod unix {
    //! The unix half: a stream socketpair, one end inherited by the child across `exec`
    //! and the other read and written by the parent-side ops.
    #![expect(
        clippy::unused_async,
        reason = "`op2(async(lazy))` rejects a non-async op fn"
    )]

    use std::cell::RefCell;
    use std::io;
    use std::mem::size_of;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::rc::Rc;
    use std::time::Instant;

    use thinpack_ops::{OpState, op2};
    use tokio::net::UnixStream;

    use super::{
        CHANNEL_CHUNK, ChannelTable, ENTRIES, FrameBuffer, SpawnedChannel, WriteQueue,
        advance_parts, io_error, serialization_mode,
    };
    use crate::{ChildError, InheritedFd, Spawn, Spawned, Stdio};

    pub(super) struct ChannelEntry {
        stream: UnixStream,
        read: tokio::sync::Mutex<FrameBuffer>,
        write_lock: tokio::sync::Mutex<()>,
        write_queue: RefCell<WriteQueue>,
    }

    impl ChannelEntry {
        pub(super) const fn write_queue(&self) -> &RefCell<WriteQueue> {
            &self.write_queue
        }

        pub(super) const fn write_lock(&self) -> &tokio::sync::Mutex<()> {
            &self.write_lock
        }

        /// Non-blocking OS write directly onto the descriptor, bypassing Tokio's
        /// cached readiness flag so the very first `process.send()` writes to the
        /// kernel buffer immediately even before the reactor has polled once.
        pub(super) fn try_write_direct(&self, head: &[u8], tail: &[u8]) -> io::Result<usize> {
            let iov = [
                libc::iovec {
                    iov_base: head.as_ptr().cast_mut().cast(),
                    iov_len: head.len(),
                },
                libc::iovec {
                    iov_base: tail.as_ptr().cast_mut().cast(),
                    iov_len: tail.len(),
                },
            ];
            let (ptr, iovcnt) = if head.is_empty() {
                (&raw const iov[1], 1)
            } else if tail.is_empty() {
                (&raw const iov[0], 1)
            } else {
                (iov.as_ptr(), 2)
            };
            // SAFETY: `writev(2)` only reads from `iov`, and `self.stream` owns the non-blocking fd.
            let count = unsafe { libc::writev(self.stream.as_raw_fd(), ptr, iovcnt) };
            if count >= 0 {
                Ok(count.unsigned_abs())
            } else {
                Err(io::Error::last_os_error())
            }
        }

        /// Tokio-tracked non-blocking write paired with [`Self::wait_writable`].
        pub(super) fn try_write_tokio(&self, bytes: &[u8]) -> io::Result<usize> {
            self.stream.try_write(bytes)
        }

        pub(super) async fn wait_writable(&self) -> io::Result<()> {
            self.stream.writable().await
        }

        pub(super) fn write_parts_blocking(
            &self,
            mut head: &[u8],
            mut tail: &[u8],
            deadline: Option<Instant>,
        ) -> Result<(), ChildError> {
            let fd = self.stream.as_raw_fd();
            while !head.is_empty() || !tail.is_empty() {
                let iov = [
                    libc::iovec {
                        iov_base: head.as_ptr().cast_mut().cast(),
                        iov_len: head.len(),
                    },
                    libc::iovec {
                        iov_base: tail.as_ptr().cast_mut().cast(),
                        iov_len: tail.len(),
                    },
                ];
                let (ptr, iovcnt) = if head.is_empty() {
                    (&raw const iov[1], 1)
                } else if tail.is_empty() {
                    (&raw const iov[0], 1)
                } else {
                    (iov.as_ptr(), 2)
                };
                // SAFETY: `writev(2)` only reads from the slices described by `iov`, and
                // `fd` is owned by `self.stream`.
                let count = unsafe { libc::writev(fd, ptr, iovcnt) };
                if count > 0 {
                    advance_parts(&mut head, &mut tail, count.unsigned_abs());
                    continue;
                }
                if count == 0 {
                    return Err(ChildError::new("EPIPE", "channel closed"));
                }
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::WouldBlock {
                    let timeout_ms = match deadline {
                        None => -1,
                        Some(end) => {
                            let remaining = end.saturating_duration_since(Instant::now());
                            if remaining.is_zero() {
                                return Err(ChildError::new(
                                    "ETIMEDOUT",
                                    "timed out flushing IPC channel on exit",
                                ));
                            }
                            i32::try_from(remaining.as_millis().max(1)).unwrap_or(i32::MAX)
                        }
                    };
                    let mut descriptor = libc::pollfd {
                        fd,
                        events: libc::POLLOUT,
                        revents: 0,
                    };
                    // SAFETY: `poll` reads and writes only the single `pollfd` supplied here.
                    let ready = unsafe { libc::poll(&raw mut descriptor, 1, timeout_ms) };
                    if ready == 0 {
                        return Err(ChildError::new(
                            "ETIMEDOUT",
                            "timed out flushing IPC channel on exit",
                        ));
                    }
                    if ready == -1 {
                        let poll_error = io::Error::last_os_error();
                        if poll_error.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        return Err(io_error(poll_error));
                    }
                    continue;
                }
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(io_error(error));
            }
            Ok(())
        }

        pub(super) fn shutdown_write(&self) {
            // SAFETY: `shutdown(SHUT_WR)` only signals write-side EOF on the descriptor
            // owned by `self.stream`, leaving already-buffered bytes intact for the peer.
            unsafe { libc::shutdown(self.stream.as_raw_fd(), libc::SHUT_WR) };
        }
    }

    #[derive(Default)]
    pub(crate) struct Channels(ChannelTable<ChannelEntry>);

    impl Drop for Channels {
        fn drop(&mut self) {
            for entry in self.0.get_mut().values() {
                close(entry);
            }
        }
    }

    pub(super) fn channel_table(state: &OpState) -> &ChannelTable<ChannelEntry> {
        &state.borrow::<Rc<Channels>>().0
    }

    fn insert(state: &OpState, stream: UnixStream) -> u32 {
        let id = ENTRIES.next();
        channel_table(state)
            .borrow_mut()
            .insert(id, Rc::new(new_entry(stream)));
        id
    }

    fn new_entry(stream: UnixStream) -> ChannelEntry {
        ChannelEntry {
            stream,
            read: tokio::sync::Mutex::new(FrameBuffer::default()),
            write_lock: tokio::sync::Mutex::new(()),
            write_queue: RefCell::new(WriteQueue::default()),
        }
    }

    #[cfg(test)]
    pub(super) fn test_entry(stream: UnixStream) -> ChannelEntry {
        new_entry(stream)
    }

    /// Spawns a child with `target` connected to a new channel.
    ///
    /// # Errors
    ///
    /// Returns the spawn failure, an unknown serialization mode, or the socketpair failure
    /// when one cannot be created.
    pub fn spawn_with_channel(
        state: &OpState,
        request: Spawn,
        stdio: &Stdio,
        target: i32,
        serialization: &str,
    ) -> Result<SpawnedChannel, ChildError> {
        let serialization = serialization_mode(serialization)?;
        let (parent, child_end) = std::os::unix::net::UnixStream::pair().map_err(io_error)?;
        parent.set_nonblocking(true).map_err(io_error)?;
        let source = child_end.as_raw_fd();
        let parent_fd = parent.as_raw_fd();

        let request = request
            .with_env("NODE_CHANNEL_FD", target)
            .with_env("NODE_CHANNEL_SERIALIZATION_MODE", serialization);
        let inherited = InheritedFd { source, target };
        let spawned: Spawned = crate::spawn(state, &request, stdio, Some(inherited))?;
        drop(child_end);

        let stream = UnixStream::from_std(parent).map_err(io_error)?;
        Ok(SpawnedChannel {
            spawned,
            channel: insert(state, stream),
            fd: parent_fd,
        })
    }

    /// Takes ownership of a channel descriptor inherited from a parent.
    ///
    /// # Errors
    ///
    /// Returns the descriptor validation failure from `fcntl` or `getsockopt`.
    fn adopt(state: &OpState, fd: i32) -> Result<u32, ChildError> {
        // SAFETY: `fcntl(F_GETFD)` only inspects the descriptor.
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } == -1 {
            return Err(io_error(io::Error::last_os_error()));
        }
        let mut socket_type: libc::c_int = 0;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "`size_of::<libc::c_int>()` is 4 on every supported platform"
        )]
        let mut length = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `getsockopt` writes at most `length` bytes into `socket_type`, and both
        // pointers stay valid for the call.
        let got = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_TYPE,
                (&raw mut socket_type).cast(),
                &raw mut length,
            )
        };
        if got == -1 {
            return Err(io_error(io::Error::last_os_error()));
        }
        if socket_type != libc::SOCK_STREAM {
            return Err(ChildError::new(
                "ENOTSOCK",
                "the channel descriptor is not a stream socket",
            ));
        }

        // SAFETY: the descriptor is open and is a stream socket, and ownership moves into the
        // `UnixStream` from here on.
        let stream = unsafe { std::os::unix::net::UnixStream::from_raw_fd(fd) };
        stream.set_nonblocking(true).map_err(io_error)?;
        Ok(insert(
            state,
            UnixStream::from_std(stream).map_err(io_error)?,
        ))
    }

    async fn read_loop<T>(
        entry: &ChannelEntry,
        take: fn(&mut FrameBuffer) -> Option<Result<T, ChildError>>,
    ) -> Result<Option<T>, ChildError> {
        let mut pending = entry.read.lock().await;
        loop {
            if let Some(frame) = take(&mut pending) {
                return frame.map(Some);
            }
            entry.stream.readable().await.map_err(io_error)?;
            pending.bytes.reserve(CHANNEL_CHUNK);
            match entry.stream.try_read_buf(&mut pending.bytes) {
                Ok(0) => {
                    if pending.is_empty() {
                        return Ok(None);
                    }
                    return Err(io_error(io::ErrorKind::UnexpectedEof.into()));
                }
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(io_error(error)),
            }
        }
    }

    pub(super) async fn read_frame(entry: &ChannelEntry) -> Result<String, ChildError> {
        Ok(read_loop(entry, FrameBuffer::take_json)
            .await?
            .unwrap_or_default())
    }

    pub(super) async fn read_advanced_frame(entry: &ChannelEntry) -> Result<Vec<u8>, ChildError> {
        Ok(read_loop(entry, FrameBuffer::take_advanced)
            .await?
            .unwrap_or_default())
    }

    #[op2(async(lazy))]
    pub(super) async fn op_child_channel_accept(
        _channel: u32,
        _child: u32,
    ) -> Result<(), ChildError> {
        Ok(())
    }

    #[op2]
    pub(super) fn op_child_channel_adopt(state: &OpState, fd: i32) -> Result<u32, ChildError> {
        adopt(state, fd)
    }

    pub(super) fn close(entry: &ChannelEntry) {
        // SAFETY: `shutdown` only reads the descriptor owned by `entry.stream`; it wakes a
        // pending read so the JS pump observes the close immediately.
        unsafe { libc::shutdown(entry.stream.as_raw_fd(), libc::SHUT_RDWR) };
    }
}

#[cfg(windows)]
mod windows {
    //! Windows has no socketpair, so a channel is a loopback TCP connection: the parent
    //! listens on an ephemeral port, passes the port in the child's environment and accepts
    //! the connection when the parent-side read loop starts.

    use std::cell::RefCell;
    use std::io::{self, Write as _};
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use rustc_hash::FxHashMap;
    use thinpack_ops::{OpState, op2};
    use tokio::sync::Mutex as AsyncMutex;

    use super::{
        CHANNEL_CHUNK, ChannelTable, ENTRIES, FrameBuffer, SpawnedChannel, WriteQueue,
        advance_parts, io_error, serialization_mode,
    };
    use crate::{ChildError, Spawn, Stdio};

    const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

    pub(super) struct ChannelEntry {
        stream: tokio::net::TcpStream,
        read: AsyncMutex<FrameBuffer>,
        write_lock: AsyncMutex<()>,
        write_queue: RefCell<WriteQueue>,
        blocking: std::net::TcpStream,
    }

    impl ChannelEntry {
        pub(super) const fn write_queue(&self) -> &RefCell<WriteQueue> {
            &self.write_queue
        }

        pub(super) const fn write_lock(&self) -> &AsyncMutex<()> {
            &self.write_lock
        }

        /// Non-blocking OS write directly onto the socket, bypassing Tokio's
        /// cached readiness flag so `process.send()` hits the kernel TCP send
        /// buffer synchronously even before the reactor has polled once.
        pub(super) fn try_write_direct(&self, head: &[u8], tail: &[u8]) -> io::Result<usize> {
            let mut stream = &self.blocking;
            if head.is_empty() {
                stream.write(tail)
            } else if tail.is_empty() {
                stream.write(head)
            } else {
                let slices = [io::IoSlice::new(head), io::IoSlice::new(tail)];
                stream.write_vectored(&slices)
            }
        }

        /// Tokio-tracked non-blocking write paired with [`Self::wait_writable`].
        pub(super) fn try_write_tokio(&self, bytes: &[u8]) -> io::Result<usize> {
            self.stream.try_write(bytes)
        }

        pub(super) async fn wait_writable(&self) -> io::Result<()> {
            self.stream.writable().await
        }

        pub(super) fn write_parts_blocking(
            &self,
            mut head: &[u8],
            mut tail: &[u8],
            deadline: Option<Instant>,
        ) -> Result<(), ChildError> {
            // During process exit (`deadline.is_some()`), Tokio will not resume, so
            // switching the handle to blocking mode with a write timeout safely flushes
            // any remaining backlog before `ExitProcess`. At startup (`deadline.is_none()`),
            // keep the socket non-blocking so the Tokio reactor stays intact.
            if let Some(end) = deadline {
                let _ = self.blocking.set_nonblocking(false);
                while !head.is_empty() || !tail.is_empty() {
                    let remaining = end.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(ChildError::new(
                            "ETIMEDOUT",
                            "timed out flushing IPC channel on exit",
                        ));
                    }
                    let _ = self.blocking.set_write_timeout(Some(remaining));
                    match self.try_write_direct(head, tail) {
                        Ok(0) => return Err(io_error(io::ErrorKind::BrokenPipe.into())),
                        Ok(count) => advance_parts(&mut head, &mut tail, count),
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                        Err(error) => return Err(io_error(error)),
                    }
                }
                return Ok(());
            }

            while !head.is_empty() || !tail.is_empty() {
                match self.try_write_direct(head, tail) {
                    Ok(0) => return Err(io_error(io::ErrorKind::BrokenPipe.into())),
                    Ok(count) => advance_parts(&mut head, &mut tail, count),
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    Err(error) => return Err(io_error(error)),
                }
            }
            Ok(())
        }

        pub(super) fn shutdown_write(&self) {
            // Send a clean TCP FIN before `std::process::exit` so Winsock does not
            // reset the loopback connection and drop buffered frames.
            let _ = self.blocking.shutdown(std::net::Shutdown::Write);
        }
    }

    struct Listener {
        listener: tokio::net::TcpListener,
        child: u32,
    }

    #[derive(Default)]
    pub(crate) struct Channels {
        channels: ChannelTable<ChannelEntry>,
        listeners: RefCell<FxHashMap<u32, Listener>>,
    }

    impl Drop for Channels {
        fn drop(&mut self) {
            for entry in self.channels.get_mut().values() {
                close(entry);
            }
        }
    }

    pub(super) fn channel_table(state: &OpState) -> &ChannelTable<ChannelEntry> {
        &state.borrow::<Rc<Channels>>().channels
    }

    fn channel_entry(stream: std::net::TcpStream) -> Result<Rc<ChannelEntry>, ChildError> {
        let _ = stream.set_nodelay(true);
        stream.set_nonblocking(true).map_err(io_error)?;
        let blocking = stream.try_clone().map_err(io_error)?;
        let stream = tokio::net::TcpStream::from_std(stream).map_err(io_error)?;
        Ok(Rc::new(ChannelEntry {
            stream,
            read: AsyncMutex::new(FrameBuffer::default()),
            write_lock: AsyncMutex::new(()),
            write_queue: RefCell::new(WriteQueue::default()),
            blocking,
        }))
    }

    fn insert(state: &OpState, stream: std::net::TcpStream) -> Result<u32, ChildError> {
        let id = ENTRIES.next();
        channel_table(state)
            .borrow_mut()
            .insert(id, channel_entry(stream)?);
        Ok(id)
    }

    /// Spawns a child that connects back to a new loopback channel.
    ///
    /// # Errors
    ///
    /// Returns the listener or spawn failure, or an unknown serialization mode.
    pub fn spawn_with_channel(
        state: &OpState,
        request: Spawn,
        stdio: &Stdio,
        _target: i32,
        serialization: &str,
    ) -> Result<SpawnedChannel, ChildError> {
        let serialization = serialization_mode(serialization)?;
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(io_error)?;
        listener.set_nonblocking(true).map_err(io_error)?;
        let port = listener.local_addr().map_err(io_error)?.port();
        let listener = tokio::net::TcpListener::from_std(listener).map_err(io_error)?;
        let channel = ENTRIES.next();

        let request = request
            .with_env("NODE_CHANNEL_PORT", port)
            .with_env("NODE_CHANNEL_SERIALIZATION_MODE", serialization);
        let spawned = crate::spawn(state, &request, stdio, None)?;
        state
            .borrow::<Rc<Channels>>()
            .listeners
            .borrow_mut()
            .insert(
                channel,
                Listener {
                    listener,
                    child: spawned.id,
                },
            );
        Ok(SpawnedChannel {
            spawned,
            channel,
            fd: -1,
        })
    }

    /// Accepts the child's loopback connection.
    ///
    /// # Errors
    ///
    /// Returns the accept failure, or `ETIMEDOUT` after killing a child that never connected.
    async fn accept(
        channels: &Channels,
        children: &crate::table::ChildTable,
        channel: u32,
    ) -> Result<(), ChildError> {
        let Some(Listener {
            listener,
            child: recorded,
        }) = channels.listeners.borrow_mut().remove(&channel)
        else {
            return Err(ChildError::new(
                "EINVAL",
                "the channel handshake already ran",
            ));
        };
        let accepted = tokio::time::timeout(HANDSHAKE_TIMEOUT, listener.accept()).await;
        let (stream, _) = match accepted {
            Ok(Ok(pair)) => pair,
            Ok(Err(error)) => return Err(io_error(error)),
            Err(_) => {
                let _ = crate::table::kill_in_table(children, recorded, 9);
                return Err(ChildError::new(
                    "ETIMEDOUT",
                    "the IPC child did not connect",
                ));
            }
        };
        channels.channels.borrow_mut().insert(
            channel,
            channel_entry(stream.into_std().map_err(io_error)?)?,
        );
        Ok(())
    }

    /// Connects to the parent's loopback listener.
    ///
    /// # Errors
    ///
    /// Returns the connection failure.
    fn adopt_port(state: &OpState, port: u16) -> Result<u32, ChildError> {
        let stream = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(io_error)?;
        insert(state, stream)
    }

    async fn read_loop<T>(
        entry: &ChannelEntry,
        take: fn(&mut FrameBuffer) -> Option<Result<T, ChildError>>,
    ) -> Result<Option<T>, ChildError> {
        let mut pending = entry.read.lock().await;
        loop {
            if let Some(frame) = take(&mut pending) {
                return frame.map(Some);
            }
            entry.stream.readable().await.map_err(io_error)?;
            pending.bytes.reserve(CHANNEL_CHUNK);
            match entry.stream.try_read_buf(&mut pending.bytes) {
                Ok(0) => {
                    if pending.is_empty() {
                        return Ok(None);
                    }
                    return Err(io_error(io::ErrorKind::UnexpectedEof.into()));
                }
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(error) => return Err(io_error(error)),
            }
        }
    }

    pub(super) async fn read_frame(entry: &ChannelEntry) -> Result<String, ChildError> {
        Ok(read_loop(entry, FrameBuffer::take_json)
            .await?
            .unwrap_or_default())
    }

    pub(super) async fn read_advanced_frame(entry: &ChannelEntry) -> Result<Vec<u8>, ChildError> {
        Ok(read_loop(entry, FrameBuffer::take_advanced)
            .await?
            .unwrap_or_default())
    }

    #[op2(async(lazy))]
    pub(super) async fn op_child_channel_accept(
        state: Rc<RefCell<OpState>>,
        channel: u32,
        _child: u32,
    ) -> Result<(), ChildError> {
        let (channels, children) = {
            let state = state.borrow();
            (
                Rc::clone(state.borrow::<Rc<Channels>>()),
                Rc::clone(crate::table::children(&state)),
            )
        };
        accept(&channels, &children, channel).await
    }

    #[op2]
    pub(super) fn op_child_channel_adopt_port(
        state: &OpState,
        port: u16,
    ) -> Result<u32, ChildError> {
        adopt_port(state, port)
    }

    pub(super) fn close(entry: &ChannelEntry) {
        let _ = entry.blocking.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

pub(crate) use platform::Channels;
pub use platform::spawn_with_channel;

/// Attempts to write `(head, tail)` synchronously into the OS socket buffer.
///
/// Returns `0` when the entire frame reached the kernel buffer immediately (so a
/// subsequent `process.exit()` cannot drop it), or a non-zero ticket when the
/// socket buffer was full or earlier writes were already queued; callers await
/// [`op_child_channel_flush`] for that ticket.
fn try_write_parts(
    entry: &platform::ChannelEntry,
    mut head: &[u8],
    mut tail: &[u8],
) -> Result<u32, ChildError> {
    let mut queue = entry.write_queue().borrow_mut();
    if let Some(error) = queue.error.clone() {
        return Err(error);
    }
    if queue.is_empty() {
        while !head.is_empty() || !tail.is_empty() {
            match entry.try_write_direct(head, tail) {
                Ok(0) => {
                    let error = io_error(io::ErrorKind::BrokenPipe.into());
                    queue.fail(error.clone());
                    return Err(error);
                }
                Ok(count) => advance_parts(&mut head, &mut tail, count),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => {
                    let error = io_error(error);
                    queue.fail(error.clone());
                    return Err(error);
                }
            }
        }
        if head.is_empty() && tail.is_empty() {
            return Ok(0);
        }
    }
    let mut remaining = Vec::with_capacity(head.len() + tail.len());
    remaining.extend_from_slice(head);
    remaining.extend_from_slice(tail);
    Ok(queue.push(remaining))
}

async fn flush_until(entry: &platform::ChannelEntry, target_ticket: u32) -> Result<(), ChildError> {
    let _guard = entry.write_lock().lock().await;
    loop {
        {
            let mut queue = entry.write_queue().borrow_mut();
            if queue.is_flushed(target_ticket) {
                return Ok(());
            }
            if let Some(error) = queue.error.clone() {
                return Err(error);
            }
            while let Some((ticket, bytes)) = queue.chunks.front() {
                let done_ticket = *ticket;
                let total_len = bytes.len();
                let result = entry.try_write_tokio(&bytes[queue.offset..]);
                match result {
                    Ok(0) => {
                        let error = io_error(io::ErrorKind::BrokenPipe.into());
                        queue.fail(error.clone());
                        return Err(error);
                    }
                    Ok(count) => {
                        queue.offset += count;
                        if queue.offset == total_len {
                            queue.chunks.pop_front();
                            queue.offset = 0;
                            queue.flushed_ticket = done_ticket;
                            if queue.is_flushed(target_ticket) {
                                return Ok(());
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) => {
                        let error = io_error(error);
                        queue.fail(error.clone());
                        return Err(error);
                    }
                }
            }
        }
        if let Err(error) = entry.wait_writable().await {
            let error = io_error(error);
            entry.write_queue().borrow_mut().fail(error.clone());
            return Err(error);
        }
    }
}

fn flush_queue_sync(
    entry: &platform::ChannelEntry,
    deadline: Option<Instant>,
) -> Result<(), ChildError> {
    let mut queue = entry.write_queue().borrow_mut();
    while let Some((ticket, bytes)) = queue.chunks.front() {
        let done_ticket = *ticket;
        let result = entry.write_parts_blocking(&bytes[queue.offset..], &[], deadline);
        if let Err(error) = result {
            queue.fail(error.clone());
            return Err(error);
        }
        queue.chunks.pop_front();
        queue.offset = 0;
        queue.flushed_ticket = done_ticket;
    }
    Ok(())
}

pub(crate) const OPS: &[OpDecl] = &[
    platform::op_child_channel_accept(),
    #[cfg(unix)]
    unix::op_child_channel_adopt(),
    #[cfg(windows)]
    windows::op_child_channel_adopt_port(),
    op_child_channel_read(),
    op_child_channel_read_bytes(),
    op_child_channel_try_write(),
    op_child_channel_try_write_bytes(),
    op_child_channel_flush(),
    op_child_channel_flush_all_sync(),
    op_child_channel_write_sync(),
    op_child_channel_close(),
];

#[op2(async(lazy))]
#[string]
async fn op_child_channel_read(state: Rc<RefCell<OpState>>, id: u32) -> Result<String, ChildError> {
    let entry = channel_of(platform::channel_table(&state.borrow()), id)?;
    platform::read_frame(&entry).await
}

#[op2(async(lazy))]
#[buffer]
async fn op_child_channel_read_bytes(
    state: Rc<RefCell<OpState>>,
    id: u32,
) -> Result<Vec<u8>, ChildError> {
    let entry = channel_of(platform::channel_table(&state.borrow()), id)?;
    platform::read_advanced_frame(&entry).await
}

#[op2]
fn op_child_channel_try_write(
    state: &OpState,
    id: u32,
    #[string] frame: &str,
) -> Result<u32, ChildError> {
    let entry = channel_of(platform::channel_table(state), id)?;
    try_write_parts(&entry, frame.as_bytes(), b"\n")
}

#[op2]
fn op_child_channel_try_write_bytes(
    state: &OpState,
    id: u32,
    #[buffer] payload: &[u8],
) -> Result<u32, ChildError> {
    let entry = channel_of(platform::channel_table(state), id)?;
    let length = u32::try_from(payload.len())
        .map_err(|_| ChildError::new("E2BIG", "the IPC message is larger than 4 GiB"))?;
    let header = length.to_be_bytes();
    try_write_parts(&entry, &header, payload)
}

#[op2(async(lazy))]
async fn op_child_channel_flush(
    state: Rc<RefCell<OpState>>,
    id: u32,
    ticket: u32,
) -> Result<(), ChildError> {
    let entry = channel_of(platform::channel_table(&state.borrow()), id)?;
    flush_until(&entry, ticket).await
}

/// Synchronously flushes any queued IPC frames across every open channel and
/// half-closes their write sides right before `process.exit()`.
#[op2]
fn op_child_channel_flush_all_sync(state: &OpState) {
    let entries: Vec<Rc<platform::ChannelEntry>> = platform::channel_table(state)
        .borrow()
        .values()
        .cloned()
        .collect();
    if entries.is_empty() {
        return;
    }
    let deadline = Instant::now() + EXIT_FLUSH_TIMEOUT;
    for entry in entries {
        let _ = flush_queue_sync(&entry, Some(deadline));
        entry.shutdown_write();
    }
}

#[op2]
fn op_child_channel_write_sync(
    state: &OpState,
    id: u32,
    #[string] frame: &str,
) -> Result<(), ChildError> {
    let entry = channel_of(platform::channel_table(state), id)?;
    flush_queue_sync(&entry, None)?;
    entry.write_parts_blocking(frame.as_bytes(), b"\n", None)
}

#[op2]
fn op_child_channel_close(state: &OpState, id: u32) {
    let Some(entry) = platform::channel_table(state).borrow_mut().remove(&id) else {
        return;
    };
    platform::close(&entry);
}

#[cfg(test)]
mod tests {
    use super::{FrameBuffer, WriteQueue};
    use crate::ChildError;

    #[test]
    fn frame_buffer_extracts_multiple_and_split_frames() {
        let mut buf = FrameBuffer::default();
        buf.bytes.extend_from_slice(b"{\"a\":1}\n{\"b\":");
        assert_eq!(
            buf.take_json().expect("first frame").expect("valid utf8"),
            "{\"a\":1}"
        );
        assert!(buf.take_json().is_none());
        assert!(!buf.is_empty());

        buf.bytes.extend_from_slice(b"2}\n");
        assert_eq!(
            buf.take_json().expect("second frame").expect("valid utf8"),
            "{\"b\":2}"
        );
        assert!(buf.is_empty());
        assert_eq!(buf.bytes, b"");
    }

    #[test]
    fn frame_buffer_rejects_invalid_utf8_and_advances() {
        let mut buf = FrameBuffer::default();
        buf.bytes.extend_from_slice(b"\xff\xfe\nok\n");
        assert!(buf.take_json().expect("bad frame").is_err());
        assert_eq!(
            buf.take_json().expect("next frame").expect("valid utf8"),
            "ok"
        );
        assert!(buf.is_empty());
    }

    #[test]
    fn frame_buffer_extracts_length_prefixed_advanced_frames() {
        let mut buf = FrameBuffer::default();
        buf.bytes.extend_from_slice(&[0, 0, 0, 3, 1, 2, 3, 0, 0]);
        assert_eq!(
            buf.take_advanced().expect("first frame").expect("valid"),
            vec![1, 2, 3]
        );
        assert!(buf.take_advanced().is_none());
        assert!(!buf.is_empty());

        buf.bytes.extend_from_slice(&[0, 2, 9, 8]);
        assert_eq!(
            buf.take_advanced().expect("second frame").expect("valid"),
            vec![9, 8]
        );
        assert!(buf.is_empty());
        assert_eq!(buf.bytes, b"");
    }

    #[test]
    fn write_queue_tracks_tickets_wraparound_and_sticky_errors() {
        let mut queue = WriteQueue::default();
        assert!(queue.is_empty());

        let t1 = queue.push(b"first\n".to_vec());
        let t2 = queue.push(b"second\n".to_vec());
        assert_eq!(t1, 1);
        assert_eq!(t2, 2);
        assert!(!queue.is_flushed(t1));
        assert!(!queue.is_flushed(t2));

        queue.flushed_ticket = t1;
        assert!(queue.is_flushed(t1));
        assert!(!queue.is_flushed(t2));

        // Ticket allocation skips 0 on wrap-around while ordering remains valid.
        queue.next_ticket = u32::MAX;
        queue.flushed_ticket = u32::MAX;
        let wrapped = queue.push(b"wrapped\n".to_vec());
        assert_eq!(wrapped, 1);
        assert!(!queue.is_flushed(wrapped));
        queue.flushed_ticket = wrapped;
        assert!(queue.is_flushed(wrapped));

        queue.fail(ChildError::new("EPIPE", "broken"));
        assert!(queue.is_empty());
        assert!(queue.error.is_some());
    }

    #[cfg(unix)]
    #[test]
    fn try_write_parts_writes_synchronously_and_queues_overflow_for_sync_flush() {
        use std::io::Read as _;
        use std::time::{Duration, Instant};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let (writer_std, mut reader_std) =
                std::os::unix::net::UnixStream::pair().expect("socketpair");
            writer_std.set_nonblocking(true).expect("nonblocking");
            let writer = tokio::net::UnixStream::from_std(writer_std).expect("tokio unix stream");
            let entry = super::unix::test_entry(writer);

            // Small frame hits the kernel buffer synchronously with ticket 0.
            let ticket = super::try_write_parts(&entry, b"{\"ok\":true}", b"\n").expect("small");
            assert_eq!(ticket, 0);

            // Large payload overflows the kernel send buffer and queues the tail.
            let big = vec![b'x'; 2 * 1024 * 1024];
            let queued_ticket = super::try_write_parts(&entry, &big, b"\n").expect("large");
            assert_ne!(queued_ticket, 0);
            assert!(!entry.write_queue().borrow().is_empty());

            let reader_thread = std::thread::spawn(move || {
                let mut buf = Vec::new();
                reader_std.read_to_end(&mut buf).expect("read all");
                buf
            });

            // Synchronous exit flush drains the queued tail and half-closes cleanly.
            super::flush_queue_sync(&entry, Some(Instant::now() + Duration::from_secs(5)))
                .expect("flush sync");
            entry.shutdown_write();

            let received = reader_thread.join().expect("reader thread");
            assert_eq!(received.len(), b"{\"ok\":true}\n".len() + big.len() + 1);
            assert!(received.starts_with(b"{\"ok\":true}\n"));
            assert_eq!(received.last(), Some(&b'\n'));
        });
    }

    #[cfg(unix)]
    #[test]
    fn flush_until_drains_queued_frames_asynchronously_in_fifo_order() {
        use std::io::Read as _;

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .expect("tokio runtime");
        rt.block_on(async {
            let (writer_std, mut reader_std) =
                std::os::unix::net::UnixStream::pair().expect("socketpair");
            writer_std.set_nonblocking(true).expect("nonblocking");
            let writer = tokio::net::UnixStream::from_std(writer_std).expect("tokio unix stream");
            let entry = super::unix::test_entry(writer);

            let first = vec![b'A'; 2 * 1024 * 1024];
            let second = b"tail-frame";
            let t1 = super::try_write_parts(&entry, &first, b"\n").expect("first");
            let t2 = super::try_write_parts(&entry, second, b"\n").expect("second");
            assert_ne!(t1, 0);
            assert_ne!(t2, 0);

            let reader_thread = std::thread::spawn(move || {
                let mut buf = Vec::new();
                reader_std.read_to_end(&mut buf).expect("read all");
                buf
            });

            super::flush_until(&entry, t1).await.expect("flush t1");
            super::flush_until(&entry, t2).await.expect("flush t2");
            assert!(entry.write_queue().borrow().is_empty());
            entry.shutdown_write();

            let received = reader_thread.join().expect("reader thread");
            assert_eq!(received.len(), first.len() + 1 + second.len() + 1);
            assert!(received.starts_with(&first));
            assert!(received.ends_with(b"\ntail-frame\n"));
        });
    }
}
