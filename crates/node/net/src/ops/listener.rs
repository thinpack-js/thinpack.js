use std::cell::RefCell;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::rc::Rc;

use socket2::SockRef;
use thinpack_ops::{JsErrorBox, OpState, op2};
#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::net::{TcpListener, TcpSocket};

use super::connection::{insert_connection, insert_tcp_connection};
use super::transport::Transport;
#[cfg(windows)]
use super::transport::pipe_transport;
use super::{CancelFlag, NetState, bad_connection, cancelled, io_error};

pub(super) struct Listener {
    inner: ListenerInner,
    cancel: CancelFlag,
}

pub(super) enum ListenerInner {
    Tcp {
        listener: TcpListener,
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
    pub(super) const fn new(inner: ListenerInner) -> Self {
        Self {
            inner,
            cancel: CancelFlag::new(),
        }
    }

    fn local(&self) -> &str {
        match &self.inner {
            ListenerInner::Tcp { local, .. } => local,
            #[cfg(unix)]
            ListenerInner::Unix { local, .. } => local,
            #[cfg(windows)]
            ListenerInner::Pipe { name, .. } => name,
        }
    }

    const fn kind(&self) -> &'static str {
        match &self.inner {
            ListenerInner::Tcp { .. } => "tcp",
            #[cfg(unix)]
            ListenerInner::Unix { .. } => "unix",
            #[cfg(windows)]
            ListenerInner::Pipe { .. } => "unix",
        }
    }

    #[cfg(unix)]
    pub(super) fn cleanup_unix_socket(&self) {
        if let ListenerInner::Unix {
            path: Some(path), ..
        } = &self.inner
        {
            let _ = std::fs::remove_file(path);
        }
    }

    async fn accept(&self, state: &NetState) -> Result<u32, JsErrorBox> {
        match &self.inner {
            ListenerInner::Tcp { listener, .. } => {
                let (stream, peer) = listener.accept().await.map_err(io_error)?;
                let _ = stream.set_nodelay(true);
                Ok(insert_tcp_connection(state, stream, peer))
            }
            #[cfg(unix)]
            ListenerInner::Unix { listener, .. } => {
                let (stream, _) = listener.accept().await.map_err(io_error)?;
                Ok(insert_connection(state, Transport::Stream(stream)))
            }
            #[cfg(windows)]
            ListenerInner::Pipe { server, name } => {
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

#[op2(async(lazy))]
pub(super) async fn op_net_listen(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
    reuse_port: bool,
    ipv6_only: bool,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
    let listener = bind(&host, port, reuse_port, ipv6_only)
        .await
        .map_err(io_error)?;
    let local = listener
        .local_addr()
        .map_or_default(|address| address.to_string());
    let id = state.next_listener_id();
    state.listeners.borrow_mut().insert(
        id,
        Rc::new(Listener::new(ListenerInner::Tcp { listener, local })),
    );
    Ok(id)
}

/// Binds a listening socket the way Node's `net.Server` does. An empty host
/// selects the unspecified address: try dual-stack `::` first, then fall back
/// to `0.0.0.0` when IPv6 is unavailable.
async fn bind(host: &str, port: u16, reuse_port: bool, ipv6_only: bool) -> io::Result<TcpListener> {
    if host.is_empty() {
        let v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), port);
        return match bind_addr(v6, reuse_port, ipv6_only) {
            Ok(listener) => Ok(listener),
            // Only fall back to IPv4 when IPv6 itself is unavailable; never mask
            // an address conflict or permission error by binding 0.0.0.0 instead.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
                ) =>
            {
                Err(error)
            }
            Err(_) => {
                let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), port);
                bind_addr(v4, reuse_port, false)
            }
        };
    }

    let mut last_error = None;
    for address in tokio::net::lookup_host((host, port)).await? {
        match bind_addr(address, reuse_port, ipv6_only) {
            Ok(listener) => return Ok(listener),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "could not resolve to any address",
        )
    }))
}

fn bind_addr(address: SocketAddr, reuse_port: bool, ipv6_only: bool) -> io::Result<TcpListener> {
    let socket = if address.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    if address.is_ipv6() {
        // Node leaves IPv6 listeners dual-stack unless `ipv6Only` is true,
        // including on platforms where IPV6_V6ONLY defaults to enabled.
        SockRef::from(&socket).set_only_v6(ipv6_only)?;
    }
    #[cfg(not(windows))]
    socket.set_reuseaddr(true)?;
    if reuse_port {
        #[cfg(unix)]
        socket.set_reuseport(true)?;
    }
    socket.bind(address)?;
    socket.listen(511)
}

#[cfg(unix)]
#[op2]
pub(super) fn op_net_listen_unix(state: &OpState, #[string] path: &str) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    let listener = tokio::net::UnixListener::bind(path).map_err(io_error)?;
    let id = state.next_listener_id();
    state.listeners.borrow_mut().insert(
        id,
        Rc::new(Listener::new(ListenerInner::Unix {
            listener,
            local: path.to_owned(),
            path: Some(path.to_owned()),
        })),
    );
    Ok(id)
}

#[cfg(windows)]
#[op2]
pub(super) fn op_net_listen_unix(state: &OpState, #[string] path: &str) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<NetState>>();
    let server = ServerOptions::new().create(path).map_err(io_error)?;
    let id = state.next_listener_id();
    state.listeners.borrow_mut().insert(
        id,
        Rc::new(Listener::new(ListenerInner::Pipe {
            server: tokio::sync::Mutex::new(server),
            name: path.to_owned(),
        })),
    );
    Ok(id)
}

#[op2(async(lazy))]
pub(super) async fn op_net_accept(state: Rc<RefCell<OpState>>, id: u32) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
    let listener = state
        .listeners
        .borrow()
        .get(&id)
        .map(Rc::clone)
        .ok_or_else(bad_connection)?;
    listener
        .cancel
        .race(listener.accept(&state))
        .await
        .ok_or_else(|| cancelled("accept aborted"))?
}

#[op2]
pub(super) fn op_net_close_listener(state: &OpState, id: u32) {
    let state = state.borrow::<Rc<NetState>>();
    let Some(listener) = state.listeners.borrow_mut().remove(&id) else {
        return;
    };
    listener.cancel.cancel();
    #[cfg(unix)]
    listener.cleanup_unix_socket();
}

#[op2]
#[string]
pub(super) fn op_net_listen_info(state: &OpState, id: u32) -> String {
    let state = state.borrow::<Rc<NetState>>();
    state
        .listeners
        .borrow()
        .get(&id)
        .map_or_else(String::new, |listener| {
            format!("{}\0{}", listener.kind(), listener.local())
        })
}
