use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use bytes::Bytes;
use h2::Reason;
use h2::server::Connection as ServerConnection;
use thinpack_node_net::TakenStream;
use thinpack_ops::{JsErrorBox, OpState, op2};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::events::{ListenerInfo, SessionEvent, SessionInfo, request_entries};

use super::stream::read_body;
use super::transport::{H2_PREFACE, H2Transport};
use super::{
    Http2State, Outbound, SessionCommand, Stream, http2_error, insert_session, invalid, io_error,
    new_session, next_stream_id, session_of,
};

enum ListenerKind {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
}

impl ListenerKind {
    async fn accept(&self) -> io::Result<TakenStream> {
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
}

fn stream_info(stream: &TakenStream) -> SessionInfo {
    match stream {
        TakenStream::Tcp(tcp) => SessionInfo {
            local: tcp
                .local_addr()
                .map_or_default(|address| address.to_string()),
            remote: tcp
                .peer_addr()
                .map_or_default(|address| address.to_string()),
        },
        #[cfg(unix)]
        TakenStream::Unix(unix) => SessionInfo {
            local: unix
                .local_addr()
                .ok()
                .and_then(|address| address.as_pathname().map(|path| path.display().to_string()))
                .unwrap_or_default(),
            remote: unix
                .peer_addr()
                .ok()
                .and_then(|address| address.as_pathname().map(|path| path.display().to_string()))
                .unwrap_or_default(),
        },
    }
}

pub(super) struct Listener {
    kind: ListenerKind,
    acceptor: Mutex<Option<Arc<thinpack_node_tls::ServerAcceptor>>>,
    notify: Arc<tokio::sync::Notify>,
    path: Option<String>,
}

impl Listener {
    fn cleanup(&self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.cleanup();
    }
}

static LISTENERS: thinpack_core::IdCounter = thinpack_core::IdCounter::new();

const ALPN_H2: &str = "h2";

#[rustfmt::skip]
const BAD_PREFACE_REPLY: [u8; 26] = [
    0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x08, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02,
];

fn register_listener(
    state: &Http2State,
    kind: ListenerKind,
    local: String,
    acceptor: Option<thinpack_node_tls::ServerAcceptor>,
    path: Option<String>,
) -> ListenerInfo {
    let id = LISTENERS.next();
    state.listeners().insert(
        id,
        Arc::new(Listener {
            kind,
            acceptor: Mutex::new(acceptor.map(Arc::new)),
            notify: Arc::new(tokio::sync::Notify::new()),
            path,
        }),
    );
    ListenerInfo { id, local }
}

#[op2(async(lazy), fast)]
#[serde]
pub(super) async fn op_http2_listen(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
) -> Result<ListenerInfo, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let listener = TcpListener::bind((host.as_str(), port))
        .await
        .map_err(io_error)?;
    let local = listener.local_addr().map_err(io_error)?.to_string();
    Ok(register_listener(
        &state,
        ListenerKind::Tcp(listener),
        local,
        None,
        None,
    ))
}

#[op2(async(lazy), fast)]
#[serde]
pub(super) async fn op_http2_listen_secure(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
    #[string] cert_pem: String,
    #[string] key_pem: String,
    #[string] ca_pem: String,
    request_cert: bool,
) -> Result<ListenerInfo, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let acceptor = thinpack_node_tls::ServerAcceptor::new(
        &cert_pem,
        &key_pem,
        &ca_pem,
        request_cert,
        ALPN_H2,
    )?;
    let listener = TcpListener::bind((host.as_str(), port))
        .await
        .map_err(io_error)?;
    let local = listener.local_addr().map_err(io_error)?.to_string();
    Ok(register_listener(
        &state,
        ListenerKind::Tcp(listener),
        local,
        Some(acceptor),
        None,
    ))
}

#[cfg(unix)]
#[op2(fast)]
#[serde]
pub(super) fn op_http2_listen_unix(
    state: &OpState,
    #[string] path: &str,
) -> Result<ListenerInfo, JsErrorBox> {
    let state = state.borrow::<Arc<Http2State>>();
    let listener = tokio::net::UnixListener::bind(path).map_err(io_error)?;
    Ok(register_listener(
        state,
        ListenerKind::Unix(listener),
        path.to_owned(),
        None,
        Some(path.to_owned()),
    ))
}

#[cfg(not(unix))]
#[op2(fast)]
#[serde]
pub(super) fn op_http2_listen_unix(
    _state: &OpState,
    #[string] _path: &str,
) -> Result<ListenerInfo, JsErrorBox> {
    Err(JsErrorBox::coded(
        "ERR_NOT_IMPLEMENTED",
        "HTTP/2 over a Unix domain socket is only supported on Unix platforms",
    ))
}

#[cfg(unix)]
#[op2(fast)]
#[serde]
pub(super) fn op_http2_listen_secure_unix(
    state: &OpState,
    #[string] path: &str,
    #[string] cert_pem: &str,
    #[string] key_pem: &str,
    #[string] ca_pem: &str,
    request_cert: bool,
) -> Result<ListenerInfo, JsErrorBox> {
    let state = state.borrow::<Arc<Http2State>>();
    let acceptor =
        thinpack_node_tls::ServerAcceptor::new(cert_pem, key_pem, ca_pem, request_cert, ALPN_H2)?;
    let listener = tokio::net::UnixListener::bind(path).map_err(io_error)?;
    Ok(register_listener(
        state,
        ListenerKind::Unix(listener),
        path.to_owned(),
        Some(acceptor),
        Some(path.to_owned()),
    ))
}

#[cfg(not(unix))]
#[op2(fast)]
#[serde]
pub(super) fn op_http2_listen_secure_unix(
    _state: &OpState,
    #[string] _path: &str,
    #[string] _cert_pem: &str,
    #[string] _key_pem: &str,
    #[string] _ca_pem: &str,
    _request_cert: bool,
) -> Result<ListenerInfo, JsErrorBox> {
    Err(JsErrorBox::coded(
        "ERR_NOT_IMPLEMENTED",
        "HTTP/2 over a Unix domain socket is only supported on Unix platforms",
    ))
}

#[op2(fast)]
pub(super) fn op_http2_listener_close(state: &OpState, listener_id: u32) {
    let state = state.borrow::<Arc<Http2State>>();
    let listener = state.listeners().remove(&listener_id);
    if let Some(listener) = listener {
        listener.cleanup();
        listener.notify.notify_waiters();
    }
}

#[op2(fast)]
pub(super) fn op_http2_set_secure_context(
    state: &OpState,
    listener_id: u32,
    #[string] cert_pem: &str,
    #[string] key_pem: &str,
    #[string] ca_pem: &str,
    request_cert: bool,
) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Arc<Http2State>>();
    let acceptor =
        thinpack_node_tls::ServerAcceptor::new(cert_pem, key_pem, ca_pem, request_cert, ALPN_H2)?;
    let listener = state
        .listeners()
        .get(&listener_id)
        .cloned()
        .ok_or_else(|| JsErrorBox::coded("EBADF", "listener closed"))?;
    let mut acceptor_slot = listener.acceptor.lock().expect("http2 listener acceptor");
    if acceptor_slot.is_none() {
        return Err(invalid("setSecureContext on a plaintext h2c listener"));
    }
    *acceptor_slot = Some(Arc::new(acceptor));
    Ok(())
}

#[op2(async(lazy), fast)]
pub(super) async fn op_http2_accept_session(
    state: Rc<RefCell<OpState>>,
    listener_id: u32,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let listener = state
        .listeners()
        .get(&listener_id)
        .cloned()
        .ok_or_else(|| JsErrorBox::coded("EBADF", "listener closed"))?;
    let accepted = tokio::select! {
        accepted = listener.kind.accept() => accepted,
        () = listener.notify.notified() => {
            return Err(JsErrorBox::coded("ECANCELED", "listener closed"))
        }
    };
    let mut stream = accepted.map_err(io_error)?;
    let info = stream_info(&stream);
    let acceptor = listener
        .acceptor
        .lock()
        .expect("http2 listener acceptor")
        .clone();
    if let Some(acceptor) = acceptor {
        let tls = acceptor.accept(stream).await?;
        accept_session(&state, tls, info).await
    } else {
        if let TakenStream::Tcp(tcp) = &mut stream
            && reject_bad_preface(tcp).await?
        {
            return Err(invalid("Received bad client magic byte string"));
        }
        accept_session(&state, stream, info).await
    }
}

async fn accept_session<S>(
    state: &Arc<Http2State>,
    transport: S,
    info: SessionInfo,
) -> Result<u32, JsErrorBox>
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (events, incoming) = mpsc::unbounded_channel();
    let (transport, inject) = H2Transport::server(transport, events.clone());
    let mut connection = h2::server::handshake(transport)
        .await
        .map_err(http2_error)?;
    let ping = connection.ping_pong();
    let (session, commands) = new_session(None, Some(info), ping, events.clone(), incoming, inject);
    let session_id = insert_session(state, session);
    let driver = tokio::spawn(accept_requests(
        connection,
        Arc::downgrade(state),
        session_id,
        events,
        commands,
    ));
    *session_of(state, session_id)?
        .driver
        .lock()
        .expect("http2 driver") = Some(driver);
    Ok(session_id)
}

async fn reject_bad_preface(tcp: &mut TcpStream) -> Result<bool, JsErrorBox> {
    let mut prefix = [0u8; 8];
    let count = tcp.peek(&mut prefix).await.map_err(io_error)?;
    if count == 0 || H2_PREFACE.starts_with(&prefix[..count]) {
        return Ok(false);
    }
    tcp.write_all(&BAD_PREFACE_REPLY).await.map_err(io_error)?;
    tcp.shutdown().await.map_err(io_error)?;
    let mut drain = [0u8; 1024];
    let _ = tokio::time::timeout(Duration::from_secs(1), async {
        while let Ok(count) = tcp.read(&mut drain).await {
            if count == 0 {
                break;
            }
        }
    })
    .await;
    Ok(true)
}

async fn accept_requests<S>(
    mut connection: ServerConnection<S, Bytes>,
    state: Weak<Http2State>,
    session_id: u32,
    events: mpsc::UnboundedSender<SessionEvent>,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) where
    S: AsyncRead + AsyncWrite + Send + Unpin,
{
    let mut commands_open = true;
    loop {
        let accepted = tokio::select! {
            accepted = connection.accept() => accepted,
            command = commands.recv(), if commands_open => {
                match command {
                    Some(SessionCommand::GoAway(reason)) if reason == Reason::NO_ERROR => {
                        connection.graceful_shutdown();
                    }
                    Some(SessionCommand::GoAway(reason)) => connection.abrupt_shutdown(reason),
                    None => commands_open = false,
                }
                continue;
            }
        };
        let Some(accepted) = accepted else { break };
        let (request, respond) = match accepted {
            Ok(pair) => pair,
            Err(error) => {
                if !error.is_go_away() {
                    let _ = events.send(SessionEvent::Failure(error.to_string()));
                }
                break;
            }
        };
        let stream_id = next_stream_id();
        let (stream_events, incoming) = mpsc::unbounded_channel();
        let stream = Arc::new(Stream {
            session: session_id,
            events: stream_events.clone(),
            incoming: tokio::sync::Mutex::new(incoming),
            outbound: tokio::sync::Mutex::new(Some(Outbound::Pending(respond))),
        });
        {
            let Some(state) = state.upgrade() else { break };
            let sessions = state.sessions();
            let Some(session) = sessions.get(&session_id) else {
                break;
            };
            session
                .streams
                .lock()
                .expect("http2 session streams")
                .insert(stream_id, Arc::clone(&stream));
            state.streams().insert(stream_id, stream);
        }
        let event = SessionEvent::Stream {
            id: stream_id,
            headers: request_entries(&request),
        };
        if events.send(event).is_err() {
            break;
        }
        tokio::spawn(read_body(request.into_body(), stream_events));
    }
    let _ = events.send(SessionEvent::Close);
}
