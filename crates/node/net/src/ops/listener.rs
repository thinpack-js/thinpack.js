use std::cell::RefCell;
use std::io;
use std::rc::Rc;

use thinpack_ops::{JsErrorBox, OpState, op2};
#[cfg(windows)]
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

use super::connection::insert_connection;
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
                let (stream, _) = listener.accept().await.map_err(io_error)?;
                let _ = stream.set_nodelay(true);
                Ok(insert_connection(state, Transport::Tcp(stream)))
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

#[op2(async(lazy), fast)]
pub(super) async fn op_net_listen(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
    reuse_port: bool,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
    let listener = if reuse_port {
        bind_reuse_port(&host, port).await.map_err(io_error)?
    } else {
        tokio::net::TcpListener::bind((host.as_str(), port))
            .await
            .map_err(io_error)?
    };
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
#[op2(fast)]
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
#[op2(fast)]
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

#[op2(async(lazy), fast)]
pub(super) async fn op_net_accept(state: Rc<RefCell<OpState>>, id: u32) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<NetState>>());
    let listener = state
        .listeners
        .borrow()
        .get(&id)
        .map(Rc::clone)
        .ok_or_else(bad_connection)?;
    if listener.cancel.is_cancelled() {
        return Err(cancelled("accept aborted"));
    }
    let notified = listener.cancel.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if listener.cancel.is_cancelled() {
        return Err(cancelled("accept aborted"));
    }
    tokio::select! {
        biased;
        () = &mut notified => Err(cancelled("accept aborted")),
        accepted = listener.accept(&state) => accepted,
    }
}

#[op2(fast)]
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
