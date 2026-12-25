use std::io;
#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};

#[cfg(unix)]
use tokio::io::unix::AsyncFd;
#[cfg(windows)]
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::net::{TcpListener, TcpStream};

use super::connection::TakenStream;

/// Accepted TCP or Unix domain socket listener shared by TLS and HTTP/2.
#[derive(Debug)]
pub enum ListenerKind {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
}

impl ListenerKind {
    /// Accepts the next inbound socket, disabling Nagle's algorithm on TCP.
    ///
    /// # Errors
    ///
    /// Returns any I/O error reported by the underlying listener.
    pub async fn accept(&self) -> io::Result<TakenStream> {
        match self {
            Self::Tcp(listener) => {
                let (stream, _) = listener.accept().await?;
                let _ = stream.set_nodelay(true);
                Ok(TakenStream::Tcp(stream))
            }
            #[cfg(unix)]
            Self::Unix(listener) => {
                let (stream, _) = listener.accept().await?;
                Ok(TakenStream::Unix(stream))
            }
        }
    }

    /// Returns the formatted local address or Unix socket path.
    ///
    /// # Errors
    ///
    /// Returns any I/O error reported by `local_addr`.
    pub fn local_address(&self) -> io::Result<String> {
        match self {
            Self::Tcp(listener) => listener.local_addr().map(|address| address.to_string()),
            #[cfg(unix)]
            Self::Unix(listener) => listener
                .local_addr()
                .map(|address| unix_socket_path(&address)),
        }
    }
}

/// Returns `(local, remote)` formatted addresses for a taken stream.
#[must_use]
pub fn stream_info(stream: &TakenStream) -> (String, String) {
    match stream {
        TakenStream::Tcp(stream) => tcp_addresses(stream),
        #[cfg(unix)]
        TakenStream::Unix(stream) => unix_addresses(stream),
    }
}

fn tcp_addresses(stream: &TcpStream) -> (String, String) {
    (
        stream
            .local_addr()
            .map_or_default(|address| address.to_string()),
        stream
            .peer_addr()
            .map_or_default(|address| address.to_string()),
    )
}

#[cfg(unix)]
fn unix_addresses(stream: &UnixStream) -> (String, String) {
    (
        path_name(stream.local_addr()),
        path_name(stream.peer_addr()),
    )
}

pub(super) enum Transport {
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
pub(super) struct PipeTransport {
    read: tokio::sync::Mutex<Box<dyn AsyncRead + Unpin + Send>>,
    write: tokio::sync::Mutex<Box<dyn AsyncWrite + Unpin + Send>>,
}

#[cfg(windows)]
pub(super) fn pipe_transport<T>(pipe: T) -> PipeTransport
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (read, write) = tokio::io::split(pipe);
    PipeTransport {
        read: tokio::sync::Mutex::new(Box::new(read)),
        write: tokio::sync::Mutex::new(Box::new(write)),
    }
}

macro_rules! read_vec_ready {
    ($stream:expr, $capacity:expr) => {{
        let mut buffer = Vec::with_capacity($capacity);
        let first = loop {
            match $stream.try_read_buf(&mut buffer) {
                Ok(0) => break Some(Ok(Vec::new())),
                Ok(_) => break Some(Ok(buffer)),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    drop(buffer);
                    break None;
                }
                Err(error) => break Some(Err(error)),
            }
        };
        if let Some(result) = first {
            result
        } else {
            loop {
                $stream.readable().await?;
                let mut buffer = Vec::with_capacity($capacity);
                match $stream.try_read_buf(&mut buffer) {
                    Ok(0) => break Ok(Vec::new()),
                    Ok(_) => break Ok(buffer),
                    Err(error)
                        if error.kind() == io::ErrorKind::Interrupted
                            || error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => break Err(error),
                }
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
    pub(super) const fn kind(&self) -> &'static str {
        match self {
            Self::Tcp(_) => "tcp",
            #[cfg(unix)]
            Self::Stream(_) | Self::Pipe(_) => "stream",
            #[cfg(windows)]
            Self::Pipe(_) => "stream",
        }
    }

    pub(super) async fn read_vec(&self, capacity: usize) -> io::Result<Vec<u8>> {
        match self {
            Self::Tcp(stream) => read_vec_ready!(stream, capacity),
            #[cfg(unix)]
            Self::Stream(stream) => read_vec_ready!(stream, capacity),
            #[cfg(unix)]
            Self::Pipe(fd) => pipe_read_vec(fd, capacity).await,
            #[cfg(windows)]
            Self::Pipe(pipe) => {
                let mut buffer = Vec::with_capacity(capacity);
                let read = pipe.read.lock().await.read_buf(&mut buffer).await?;
                if read == 0 {
                    Ok(Vec::new())
                } else {
                    Ok(buffer)
                }
            }
        }
    }

    pub(super) async fn write_all(&self, data: &[u8]) -> io::Result<()> {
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

    pub(super) fn addresses(&self) -> (String, String) {
        match self {
            Self::Tcp(stream) => tcp_addresses(stream),
            #[cfg(unix)]
            Self::Stream(stream) => unix_addresses(stream),
            #[cfg(unix)]
            Self::Pipe(_) => (String::new(), String::new()),
            #[cfg(windows)]
            Self::Pipe(_) => (String::new(), String::new()),
        }
    }

    pub(super) fn shutdown(&self, how: i32) -> io::Result<()> {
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

    pub(super) fn set_no_delay(&self, no_delay: bool) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => stream.set_nodelay(no_delay),
            #[cfg(unix)]
            Self::Stream(_) | Self::Pipe(_) => Ok(()),
            #[cfg(windows)]
            Self::Pipe(_) => Ok(()),
        }
    }

    pub(super) fn set_keep_alive(&self, enable: bool, delay_seconds: u32) -> io::Result<()> {
        match self {
            Self::Tcp(stream) => {
                use std::time::Duration;

                use socket2::{SockRef, TcpKeepalive};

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
async fn pipe_read_vec(fd: &AsyncFd<OwnedFd>, capacity: usize) -> io::Result<Vec<u8>> {
    loop {
        let mut ready = fd.readable().await?;
        let mut buffer = Vec::with_capacity(capacity);
        if let Ok(result) = ready.try_io(|inner| {
            let spare = buffer.spare_capacity_mut();
            // SAFETY: `spare` points to `spare.len()` writable bytes inside `buffer`,
            // `inner.as_raw_fd()` is the descriptor this guard reported readable, and
            // `set_len` only exposes the exact count returned by `libc::read`.
            let read =
                unsafe { libc::read(inner.as_raw_fd(), spare.as_mut_ptr().cast(), spare.len()) };
            if read < 0 {
                Err(io::Error::last_os_error())
            } else {
                let count = read.cast_unsigned();
                // SAFETY: `libc::read` initialized `count <= spare.len()` bytes.
                unsafe { buffer.set_len(count) };
                Ok(count)
            }
        }) {
            match result {
                Ok(0) => return Ok(Vec::new()),
                Ok(_) => return Ok(buffer),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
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
fn unix_socket_path(address: &tokio::net::unix::SocketAddr) -> String {
    address
        .as_pathname()
        .map_or_else(String::new, |path| path.display().to_string())
}

#[cfg(unix)]
pub(super) fn path_name(address: io::Result<tokio::net::unix::SocketAddr>) -> String {
    address
        .ok()
        .as_ref()
        .map_or_else(String::new, unix_socket_path)
}
