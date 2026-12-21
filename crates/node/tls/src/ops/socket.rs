use std::cell::RefCell;
use std::io;
use std::rc::Rc;
use std::sync::Arc;

use rustls::ServerConfig;
use rustls::pki_types::ServerName;
use thinpack_node_net::TakenStream;
use thinpack_ops::{JsErrorBox, OpState, op2};
use tokio::io::{AsyncReadExt, AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_rustls::{TlsAcceptor, TlsConnector};

use super::certificate::{self, CertificateInfo};
use super::config::{client_config, server_config};
use super::{CancelFlag, TlsState, TlsStream, handshake_error, io_error, tls_error};

pub(super) struct ConnectionRead {
    pub(super) reader: ReadHalf<TlsStream<TakenStream>>,
    buffer: Vec<u8>,
}

pub(super) struct Connection {
    pub(super) read: tokio::sync::Mutex<ConnectionRead>,
    pub(super) write: tokio::sync::Mutex<WriteHalf<TlsStream<TakenStream>>>,
    read_cancel: CancelFlag,
    close_cancel: CancelFlag,
    alpn: String,
    authorized: bool,
    reused: bool,
    negotiated: String,
    peer_certs: Vec<Vec<u8>>,
}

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

    fn local_address(&self) -> io::Result<String> {
        match self {
            Self::Tcp(listener) => listener.local_addr().map(|address| address.to_string()),
            #[cfg(unix)]
            Self::Unix(listener) => listener.local_addr().map(|address| {
                address
                    .as_pathname()
                    .map_or_else(String::new, |path| path.display().to_string())
            }),
        }
    }
}

pub(super) struct TlsListen {
    listener: ListenerKind,
    config: RefCell<Arc<ServerConfig>>,
    cancel: CancelFlag,
    path: Option<String>,
}

impl TlsListen {
    fn cleanup(&self) {
        if let Some(path) = &self.path {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for TlsListen {
    fn drop(&mut self) {
        self.cleanup();
    }
}

fn connection_snapshot(tls: &TlsStream<TakenStream>) -> (Vec<Vec<u8>>, bool, String) {
    let common: &rustls::CommonState = match tls {
        TlsStream::Client(stream) => stream.get_ref().1,
        TlsStream::Server(stream) => stream.get_ref().1,
    };
    let peer = common
        .peer_certificates()
        .map_or_else(Vec::new, |certificates| {
            certificates
                .iter()
                .map(|certificate| certificate.as_ref().to_vec())
                .collect()
        });
    let reused = matches!(
        common.handshake_kind(),
        Some(rustls::HandshakeKind::Resumed)
    );
    let negotiated = super::negotiated_info(common);
    (peer, reused, negotiated)
}

fn insert_connection(
    state: &TlsState,
    tls: TlsStream<TakenStream>,
    alpn: String,
    authorized: bool,
) -> u32 {
    let (peer_certs, reused, negotiated) = connection_snapshot(&tls);
    let (read, write) = tokio::io::split(tls);
    let id = state.next_connection_id();
    state.connections.borrow_mut().insert(
        id,
        Rc::new(Connection {
            read: tokio::sync::Mutex::new(ConnectionRead {
                reader: read,
                buffer: Vec::new(),
            }),
            write: tokio::sync::Mutex::new(write),
            read_cancel: CancelFlag::new(),
            close_cancel: CancelFlag::new(),
            alpn,
            authorized,
            reused,
            negotiated,
            peer_certs,
        }),
    );
    id
}

fn connection_of(state: &TlsState, id: u32) -> Result<Rc<Connection>, JsErrorBox> {
    state
        .connections
        .borrow()
        .get(&id)
        .map(Rc::clone)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))
}

#[op2(fast)]
pub(super) fn op_tls_cancel_connect(state: &OpState, attempt: u32) {
    let state = state.borrow::<Rc<TlsState>>();
    if let Some(sender) = state.connect_cancels.borrow_mut().remove(&attempt) {
        let _ = sender.send(());
    }
}

#[op2(fast)]
pub(super) fn op_tls_cancel_read(state: &OpState, id: u32) {
    let state = state.borrow::<Rc<TlsState>>();
    if let Some(connection) = state.connections.borrow().get(&id) {
        connection.read_cancel.cancel();
    }
}

#[op2(async(lazy), fast, required(10))]
#[expect(
    clippy::too_many_arguments,
    reason = "the op ABI passes tls.connect's option bag positionally"
)]
pub(super) async fn op_tls_connect(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
    #[string] servername: String,
    #[string] ca_pem: String,
    #[string] cert_pem: String,
    #[string] key_pem: String,
    #[string] alpn: String,
    reject_unauthorized: bool,
    verify_hostname: bool,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<TlsState>>());
    let (sender, cancelled) = oneshot::channel();
    state.connect_cancels.borrow_mut().insert(attempt, sender);
    let result = tokio::select! {
        result = connect_tls(
            &state,
            host,
            port,
            servername,
            ca_pem,
            cert_pem,
            key_pem,
            alpn,
            reject_unauthorized,
            verify_hostname,
        ) => result,
        _ = cancelled => Err(tls_error("ECANCELED", "connect aborted")),
    };
    state.connect_cancels.borrow_mut().remove(&attempt);
    result
}

#[expect(
    clippy::too_many_arguments,
    reason = "the op ABI passes tls.connect's option bag positionally"
)]
async fn connect_tls(
    state: &TlsState,
    host: String,
    port: u16,
    servername: String,
    ca_pem: String,
    cert_pem: String,
    key_pem: String,
    alpn: String,
    reject_unauthorized: bool,
    verify_hostname: bool,
) -> Result<u32, JsErrorBox> {
    let tcp = TcpStream::connect((host.as_str(), port))
        .await
        .map_err(io_error)?;
    let _ = tcp.set_nodelay(true);
    start_tls(
        state,
        TakenStream::Tcp(tcp),
        servername,
        ca_pem,
        cert_pem,
        key_pem,
        alpn,
        reject_unauthorized,
        verify_hostname,
    )
    .await
}

#[cfg(unix)]
#[op2(async(lazy), fast, required(9))]
#[expect(
    clippy::too_many_arguments,
    reason = "the op ABI passes tls.connect's Unix option bag positionally"
)]
pub(super) async fn op_tls_connect_unix(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    #[string] servername: String,
    #[string] ca_pem: String,
    #[string] cert_pem: String,
    #[string] key_pem: String,
    #[string] alpn: String,
    reject_unauthorized: bool,
    verify_hostname: bool,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<TlsState>>());
    let (sender, cancelled) = oneshot::channel();
    state.connect_cancels.borrow_mut().insert(attempt, sender);
    let result = tokio::select! {
        result = async {
            let stream = tokio::net::UnixStream::connect(&path).await.map_err(io_error)?;
            start_tls(
                &state,
                TakenStream::Unix(stream),
                servername,
                ca_pem,
                cert_pem,
                key_pem,
                alpn,
                reject_unauthorized,
                verify_hostname,
            ).await
        } => result,
        _ = cancelled => Err(tls_error("ECANCELED", "connect aborted")),
    };
    state.connect_cancels.borrow_mut().remove(&attempt);
    result
}

#[cfg(not(unix))]
#[op2(async(lazy), fast, required(9))]
#[expect(
    clippy::too_many_arguments,
    reason = "the op ABI passes tls.connect's Unix option bag positionally"
)]
pub(super) async fn op_tls_connect_unix(
    _state: Rc<RefCell<OpState>>,
    #[string] _path: String,
    #[string] _servername: String,
    #[string] _ca_pem: String,
    #[string] _cert_pem: String,
    #[string] _key_pem: String,
    #[string] _alpn: String,
    _reject_unauthorized: bool,
    _verify_hostname: bool,
    _attempt: u32,
) -> Result<u32, JsErrorBox> {
    Err(JsErrorBox::coded(
        "ERR_NOT_IMPLEMENTED",
        "TLS over a Unix domain socket is only supported on Unix platforms",
    ))
}

#[op2(async(lazy), fast, required(9))]
#[expect(
    clippy::too_many_arguments,
    reason = "TLS connect options are passed positionally"
)]
pub(super) async fn op_tls_connect_over(
    state: Rc<RefCell<OpState>>,
    tcp_id: u32,
    #[string] servername: String,
    #[string] ca_pem: String,
    #[string] cert_pem: String,
    #[string] key_pem: String,
    #[string] alpn: String,
    reject_unauthorized: bool,
    verify_hostname: bool,
    attempt: u32,
) -> Result<u32, JsErrorBox> {
    let tls_state = Rc::clone(state.borrow().borrow::<Rc<TlsState>>());
    let stream =
        thinpack_node_net::take_transport(&state.borrow(), tcp_id).map_err(
            |error| match error {
                thinpack_node_net::TakeStreamError::NotFound => {
                    tls_error("EBADF", "unknown connection")
                }
                thinpack_node_net::TakeStreamError::Busy => {
                    tls_error("EBUSY", "connection is busy")
                }
                thinpack_node_net::TakeStreamError::NotTcp => {
                    tls_error("ERR_NOT_IMPLEMENTED", "TLS over a named pipe or descriptor")
                }
            },
        )?;
    let state = tls_state;
    let (sender, cancelled) = oneshot::channel();
    state.connect_cancels.borrow_mut().insert(attempt, sender);
    let result = tokio::select! {
        result = start_tls(
            &state,
            stream,
            servername,
            ca_pem,
            cert_pem,
            key_pem,
            alpn,
            reject_unauthorized,
            verify_hostname,
        ) => result,
        _ = cancelled => Err(tls_error("ECANCELED", "connect aborted")),
    };
    state.connect_cancels.borrow_mut().remove(&attempt);
    result
}

#[expect(
    clippy::too_many_arguments,
    reason = "TLS connect options are passed positionally"
)]
async fn start_tls(
    state: &TlsState,
    stream: TakenStream,
    servername: String,
    ca_pem: String,
    cert_pem: String,
    key_pem: String,
    alpn: String,
    reject_unauthorized: bool,
    verify_hostname: bool,
) -> Result<u32, JsErrorBox> {
    let config = client_config(
        &ca_pem,
        &cert_pem,
        &key_pem,
        &alpn,
        reject_unauthorized,
        verify_hostname,
    )?;
    let connector = TlsConnector::from(config);

    let dns_name = ServerName::try_from(servername.as_str())
        .map_err(|error| tls_error("ERR_TLS_INVALID_SERVERNAME", error))?
        .to_owned();
    let tls = connector
        .connect(dns_name, stream)
        .await
        .map_err(handshake_error)?;

    let negotiated = tls
        .get_ref()
        .1
        .alpn_protocol()
        .map_or_default(|protocol| String::from_utf8_lossy(protocol).into_owned());
    Ok(insert_connection(
        state,
        TlsStream::Client(tls),
        negotiated,
        reject_unauthorized,
    ))
}

#[op2(async(lazy), fast)]
#[buffer]
pub(super) async fn op_tls_read(
    state: Rc<RefCell<OpState>>,
    id: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<TlsState>>());
    let connection = connection_of(&state, id)?;
    if connection.read_cancel.take_cancelled() {
        return Err(tls_error("ECANCELED", "read aborted"));
    }
    let mut read = connection.read.lock().await;
    let ConnectionRead { reader, buffer } = &mut *read;
    if buffer.is_empty() {
        buffer.resize(65536, 0);
    }
    if connection.read_cancel.take_cancelled() {
        return Err(tls_error("ECANCELED", "read aborted"));
    }
    let notified = connection.read_cancel.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if connection.read_cancel.take_cancelled() {
        return Err(tls_error("ECANCELED", "read aborted"));
    }
    let result = tokio::select! {
        biased;
        () = &mut notified => {
            connection.read_cancel.clear();
            None
        }
        result = reader.read(buffer) => Some(result),
    };
    let count = match result.ok_or_else(|| tls_error("ECANCELED", "read aborted"))? {
        Ok(count) => count,
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => 0,
        Err(error) => return Err(io_error(error)),
    };
    Ok(buffer[..count].to_vec())
}

#[op2(async(lazy), fast)]
pub(super) async fn op_tls_write(
    state: Rc<RefCell<OpState>>,
    id: u32,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<TlsState>>());
    let connection = connection_of(&state, id)?;
    if connection.close_cancel.is_cancelled() {
        return Err(tls_error("EBADF", "connection closed"));
    }
    let mut write = connection.write.lock().await;
    if connection.close_cancel.is_cancelled() {
        return Err(tls_error("EBADF", "connection closed"));
    }
    let notified = connection.close_cancel.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if connection.close_cancel.is_cancelled() {
        return Err(tls_error("EBADF", "connection closed"));
    }
    tokio::select! {
        biased;
        () = &mut notified => return Err(tls_error("EBADF", "connection closed")),
        result = write.write_all(&data) => result.map_err(io_error)?,
    }
    Ok(u32::try_from(data.len()).unwrap_or(u32::MAX))
}

#[op2(async(lazy), fast)]
pub(super) async fn op_tls_shutdown(
    state: Rc<RefCell<OpState>>,
    id: u32,
) -> Result<(), JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<TlsState>>());
    let connection = connection_of(&state, id)?;
    if connection.close_cancel.is_cancelled() {
        return Err(tls_error("EBADF", "connection closed"));
    }
    let mut write = connection.write.lock().await;
    if connection.close_cancel.is_cancelled() {
        return Err(tls_error("EBADF", "connection closed"));
    }
    let notified = connection.close_cancel.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if connection.close_cancel.is_cancelled() {
        return Err(tls_error("EBADF", "connection closed"));
    }
    tokio::select! {
        biased;
        () = &mut notified => Err(tls_error("EBADF", "connection closed")),
        result = write.shutdown() => result.map_err(io_error),
    }
}

#[op2(fast)]
pub(super) fn op_tls_close(state: &OpState, id: u32) {
    let state = state.borrow::<Rc<TlsState>>();
    let Some(connection) = state.connections.borrow_mut().remove(&id) else {
        return;
    };
    connection.read_cancel.cancel();
    connection.close_cancel.cancel();
}

#[op2]
#[string]
pub(super) fn op_tls_info(state: &OpState, id: u32) -> String {
    let state = state.borrow::<Rc<TlsState>>();
    state.connections.borrow().get(&id).map_or_else(
        || "\0\0\0".to_owned(),
        |connection| {
            format!(
                "{}\0{}\0{}\0{}",
                connection.alpn,
                if connection.authorized { "1" } else { "0" },
                if connection.reused { "1" } else { "0" },
                connection.negotiated,
            )
        },
    )
}

#[op2]
#[serde]
pub(super) fn op_tls_peer_certificates(
    state: &OpState,
    id: u32,
) -> Result<Vec<CertificateInfo>, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let connection = state
        .connections
        .borrow()
        .get(&id)
        .cloned()
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    connection
        .peer_certs
        .iter()
        .map(|der| certificate::parse_certificate(der))
        .collect()
}

#[op2]
#[serde]
pub(super) fn op_tls_parse_certificate(
    #[buffer] der: &[u8],
) -> Result<CertificateInfo, JsErrorBox> {
    certificate::parse_certificate(der)
}

// Adapted from Deno `ext/node/ops/tls.rs::op_tls_canonicalize_ipv4_address`.
#[op2]
#[string]
pub(super) fn op_tls_canonicalize_ipv4_address(#[string] hostname: &str) -> Option<String> {
    hostname
        .parse::<std::net::IpAddr>()
        .ok()
        .map(|address| address.to_string())
}

#[op2]
#[serde]
pub(super) fn op_tls_ca_certificates(_state: &OpState, #[string] kind: &str) -> Vec<String> {
    super::config::native_certificates_pem(kind)
}

#[op2(async(lazy), fast)]
#[expect(
    clippy::too_many_arguments,
    reason = "the op ABI passes tls.createServer's option bag positionally"
)]
#[string]
pub(super) async fn op_tls_listen(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
    #[string] cert_pem: String,
    #[string] key_pem: String,
    #[string] ca_pem: String,
    request_cert: bool,
    #[string] alpn: String,
) -> Result<String, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<TlsState>>());
    let config = server_config(&cert_pem, &key_pem, &ca_pem, request_cert, &alpn)?;
    let listener = TcpListener::bind((host.as_str(), port))
        .await
        .map_err(io_error)?;
    let listener = ListenerKind::Tcp(listener);
    let local = listener.local_address().map_err(io_error)?;
    let id = state.next_listener_id();
    state.listeners.borrow_mut().insert(
        id,
        Rc::new(TlsListen {
            listener,
            config: RefCell::new(config),
            cancel: CancelFlag::new(),
            path: None,
        }),
    );
    Ok(format!("{id}\0{local}"))
}

#[cfg(unix)]
#[op2(fast)]
#[string]
pub(super) fn op_tls_listen_unix(
    state: &OpState,
    #[string] path: &str,
    #[string] cert_pem: &str,
    #[string] key_pem: &str,
    #[string] ca_pem: &str,
    request_cert: bool,
    #[string] alpn: &str,
) -> Result<String, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let config = server_config(cert_pem, key_pem, ca_pem, request_cert, alpn)?;
    let listener = tokio::net::UnixListener::bind(path).map_err(io_error)?;
    let id = state.next_listener_id();
    state.listeners.borrow_mut().insert(
        id,
        Rc::new(TlsListen {
            listener: ListenerKind::Unix(listener),
            config: RefCell::new(config),
            cancel: CancelFlag::new(),
            path: Some(path.to_owned()),
        }),
    );
    Ok(format!("{id}\0{path}"))
}

#[cfg(not(unix))]
#[op2(fast)]
#[string]
pub(super) fn op_tls_listen_unix(
    _state: &OpState,
    #[string] _path: &str,
    #[string] _cert_pem: &str,
    #[string] _key_pem: &str,
    #[string] _ca_pem: &str,
    _request_cert: bool,
    #[string] _alpn: &str,
) -> Result<String, JsErrorBox> {
    Err(JsErrorBox::coded(
        "ERR_NOT_IMPLEMENTED",
        "TLS over a Unix domain socket is only supported on Unix platforms",
    ))
}

#[op2(async(lazy), fast)]
pub(super) async fn op_tls_accept(
    state: Rc<RefCell<OpState>>,
    listener_id: u32,
) -> Result<u32, JsErrorBox> {
    let state = Rc::clone(state.borrow().borrow::<Rc<TlsState>>());
    let listener = state.listener(listener_id)?;
    if listener.cancel.is_cancelled() {
        return Err(tls_error("ECANCELED", "listener closed"));
    }
    let notified = listener.cancel.notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    if listener.cancel.is_cancelled() {
        return Err(tls_error("ECANCELED", "listener closed"));
    }

    let accepted = tokio::select! {
        biased;
        () = &mut notified => return Err(tls_error("ECANCELED", "listener closed")),
        result = listener.listener.accept() => result,
    };
    let stream = accepted.map_err(io_error)?;

    let config = Arc::clone(&listener.config.borrow());
    let acceptor = TlsAcceptor::from(config);
    let tls = acceptor.accept(stream).await.map_err(handshake_error)?;

    let negotiated = tls
        .get_ref()
        .1
        .alpn_protocol()
        .map_or_default(|protocol| String::from_utf8_lossy(protocol).into_owned());
    let authorized = tls.get_ref().1.peer_certificates().is_some();
    Ok(insert_connection(
        &state,
        TlsStream::Server(tls),
        negotiated,
        authorized,
    ))
}

#[op2(fast)]
pub(super) fn op_tls_set_secure_context(
    state: &OpState,
    listener_id: u32,
    #[string] cert_pem: &str,
    #[string] key_pem: &str,
    #[string] ca_pem: &str,
    request_cert: bool,
    #[string] alpn: &str,
) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let config = server_config(cert_pem, key_pem, ca_pem, request_cert, alpn)?;
    let listener = state.listener(listener_id)?;
    *listener.config.borrow_mut() = config;
    Ok(())
}

#[op2(fast)]
pub(super) fn op_tls_listener_close(state: &OpState, listener_id: u32) {
    let state = state.borrow::<Rc<TlsState>>();
    let Some(listener) = state.listeners.borrow_mut().remove(&listener_id) else {
        return;
    };
    listener.cleanup();
    listener.cancel.cancel();
}
