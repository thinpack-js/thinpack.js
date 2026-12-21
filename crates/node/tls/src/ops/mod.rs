mod certificate;
mod config;
mod socket;
mod stream;

use std::cell::{Cell, RefCell};
use std::fmt;
use std::io::{self, IoSlice};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use rustc_hash::FxHashMap;
use thinpack_core::uv::io_error_to_uv;
use thinpack_node_net::TakenStream;
use thinpack_ops::{JsErrorBox, OpDecl, OpState};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, oneshot};
use tokio_rustls::TlsAcceptor;

use socket::{Connection, TlsListen};
use stream::StreamConnection;

pub(crate) const OPS: &[OpDecl] = &[
    socket::op_tls_connect(),
    socket::op_tls_connect_unix(),
    socket::op_tls_connect_over(),
    socket::op_tls_cancel_connect(),
    socket::op_tls_cancel_read(),
    socket::op_tls_read(),
    socket::op_tls_write(),
    socket::op_tls_shutdown(),
    socket::op_tls_close(),
    socket::op_tls_info(),
    socket::op_tls_parse_certificate(),
    socket::op_tls_canonicalize_ipv4_address(),
    socket::op_tls_listen(),
    socket::op_tls_listen_unix(),
    socket::op_tls_accept(),
    socket::op_tls_set_secure_context(),
    socket::op_tls_listener_close(),
    stream::op_tls_stream_client(),
    stream::op_tls_stream_server(),
    stream::op_tls_stream_feed(),
    stream::op_tls_stream_eof(),
    stream::op_tls_stream_write(),
    stream::op_tls_stream_read(),
    stream::op_tls_stream_output(),
    stream::op_tls_stream_shutdown(),
    stream::op_tls_stream_info(),
    stream::op_tls_stream_peer_certificates(),
    stream::op_tls_stream_close(),
    socket::op_tls_peer_certificates(),
    socket::op_tls_ca_certificates(),
];

/// Concrete TLS stream over a taken native socket (client or server).
#[derive(Debug)]
pub enum TlsStream<S = TakenStream> {
    Client(tokio_rustls::client::TlsStream<S>),
    Server(tokio_rustls::server::TlsStream<S>),
}

impl<S> AsyncRead for TlsStream<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Client(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Server(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl<S> AsyncWrite for TlsStream<S>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Client(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Server(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Client(stream) => Pin::new(stream).poll_flush(cx),
            Self::Server(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Client(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Server(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Client(stream) => Pin::new(stream).poll_write_vectored(cx, bufs),
            Self::Server(stream) => Pin::new(stream).poll_write_vectored(cx, bufs),
        }
    }

    fn is_write_vectored(&self) -> bool {
        match self {
            Self::Client(stream) => stream.is_write_vectored(),
            Self::Server(stream) => stream.is_write_vectored(),
        }
    }
}

/// Single-threaded cancellation flag paired with a `Notify` waiter.
struct CancelFlag {
    cancelled: Cell<bool>,
    notify: Notify,
}

impl CancelFlag {
    const fn new() -> Self {
        Self {
            cancelled: Cell::new(false),
            notify: Notify::const_new(),
        }
    }

    fn cancel(&self) {
        self.cancelled.set(true);
        self.notify.notify_waiters();
    }

    const fn is_cancelled(&self) -> bool {
        self.cancelled.get()
    }

    const fn take_cancelled(&self) -> bool {
        self.cancelled.replace(false)
    }

    fn clear(&self) {
        self.cancelled.set(false);
    }

    fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.notify.notified()
    }
}

/// Map a rustls cipher suite to the OpenSSL and IANA names Node reports.
///
/// Adapted from Deno `ext/node/ops/tls_wrap.rs::cipher_suite_to_names` and
/// `TLSWrap::get_protocol`.
const fn cipher_suite_to_names(suite: rustls::CipherSuite) -> (&'static str, &'static str) {
    use rustls::CipherSuite as CS;
    match suite {
        CS::TLS13_AES_128_GCM_SHA256 => ("TLS_AES_128_GCM_SHA256", "TLS_AES_128_GCM_SHA256"),
        CS::TLS13_AES_256_GCM_SHA384 => ("TLS_AES_256_GCM_SHA384", "TLS_AES_256_GCM_SHA384"),
        CS::TLS13_CHACHA20_POLY1305_SHA256 => (
            "TLS_CHACHA20_POLY1305_SHA256",
            "TLS_CHACHA20_POLY1305_SHA256",
        ),
        CS::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 => (
            "ECDHE-RSA-AES128-GCM-SHA256",
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
        ),
        CS::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384 => (
            "ECDHE-RSA-AES256-GCM-SHA384",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
        ),
        CS::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 => (
            "ECDHE-RSA-CHACHA20-POLY1305",
            "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
        ),
        CS::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 => (
            "ECDHE-ECDSA-AES128-GCM-SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
        ),
        CS::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384 => (
            "ECDHE-ECDSA-AES256-GCM-SHA384",
            "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
        ),
        CS::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => (
            "ECDHE-ECDSA-CHACHA20-POLY1305",
            "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
        ),
        _ => ("unknown", "unknown"),
    }
}

pub(super) fn protocol_name(common: &rustls::CommonState) -> &'static str {
    match common.protocol_version() {
        Some(rustls::ProtocolVersion::TLSv1_2) => "TLSv1.2",
        Some(rustls::ProtocolVersion::TLSv1_3) => "TLSv1.3",
        _ => "unknown",
    }
}

/// Negotiated protocol/cipher fields appended to the info ops:
/// `protocol\0name\0standardName\0version`.
pub(super) fn negotiated_info(common: &rustls::CommonState) -> String {
    let protocol = protocol_name(common);
    let (name, standard_name) = common
        .negotiated_cipher_suite()
        .map_or(("", ""), |suite| cipher_suite_to_names(suite.suite()));
    format!("{protocol}\0{name}\0{standard_name}\0{protocol}")
}

pub(crate) struct TlsState {
    next_connection_id: Cell<u32>,
    next_stream_id: Cell<u32>,
    next_listener_id: Cell<u32>,
    connections: RefCell<FxHashMap<u32, Rc<Connection>>>,
    streams: RefCell<FxHashMap<u32, StreamConnection>>,
    listeners: RefCell<FxHashMap<u32, Rc<TlsListen>>>,
    connect_cancels: RefCell<FxHashMap<u32, oneshot::Sender<()>>>,
}

impl Default for TlsState {
    fn default() -> Self {
        Self {
            next_connection_id: Cell::new(1),
            next_stream_id: Cell::new(1),
            next_listener_id: Cell::new(1),
            connections: RefCell::new(FxHashMap::default()),
            streams: RefCell::new(FxHashMap::default()),
            listeners: RefCell::new(FxHashMap::default()),
            connect_cancels: RefCell::new(FxHashMap::default()),
        }
    }
}

impl TlsState {
    fn next_connection_id(&self) -> u32 {
        let id = self.next_connection_id.get();
        self.next_connection_id.set(id + 1);
        id
    }

    fn next_stream_id(&self) -> u32 {
        let id = self.next_stream_id.get();
        self.next_stream_id.set(id + 1);
        id
    }

    fn next_listener_id(&self) -> u32 {
        let id = self.next_listener_id.get();
        self.next_listener_id.set(id + 1);
        id
    }

    fn listener(&self, id: u32) -> Result<Rc<TlsListen>, JsErrorBox> {
        self.listeners
            .borrow()
            .get(&id)
            .map(Rc::clone)
            .ok_or_else(|| tls_error("EBADF", "listener closed"))
    }
}

fn tls_error(code: &str, detail: impl fmt::Display) -> JsErrorBox {
    JsErrorBox::coded(code, detail)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "`io::Error` is a `map_err` sink: taking a reference would only force a closure at every call site"
)]
fn io_error(error: io::Error) -> JsErrorBox {
    JsErrorBox::coded(io_error_to_uv(&error), &error)
}

const fn rustls_error_code(error: &rustls::Error) -> &'static str {
    match error {
        rustls::Error::InvalidCertificate(certificate) => match certificate {
            rustls::CertificateError::NotValidForName
            | rustls::CertificateError::NotValidForNameContext { .. } => {
                "ERR_TLS_CERT_ALTNAME_INVALID"
            }
            rustls::CertificateError::UnknownIssuer => "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
            rustls::CertificateError::Expired | rustls::CertificateError::ExpiredContext { .. } => {
                "CERT_HAS_EXPIRED"
            }
            rustls::CertificateError::NotValidYet
            | rustls::CertificateError::NotValidYetContext { .. } => "CERT_NOT_YET_VALID",
            rustls::CertificateError::Revoked => "CERT_REVOKED",
            _ => "ERR_TLS_HANDSHAKE_FAILURE",
        },
        _ => "ERR_TLS_HANDSHAKE_FAILURE",
    }
}

fn rustls_failure(error: rustls::Error) -> JsErrorBox {
    tls_error(rustls_error_code(&error), error)
}

fn handshake_error(error: io::Error) -> JsErrorBox {
    if error.raw_os_error().is_some() {
        return io_error(error);
    }
    error
        .get_ref()
        .and_then(|source| source.downcast_ref::<rustls::Error>())
        .cloned()
        .map_or_else(
            || tls_error("ERR_TLS_HANDSHAKE_FAILURE", error),
            rustls_failure,
        )
}

#[derive(Debug)]
pub enum TakeError {
    NotFound,
    Busy,
}

/// Takes the TLS connection out of the connection table, so HTTP/2 can drive the
/// already negotiated stream directly without extra boxing or split locks.
///
/// # Errors
///
/// Returns [`TakeError::NotFound`] for an unknown id and [`TakeError::Busy`] while
/// another op still holds the connection.
pub fn take_connection(state: &OpState, id: u32) -> Result<TlsStream<TakenStream>, TakeError> {
    let state = state.borrow::<Rc<TlsState>>();
    let entry = state
        .connections
        .borrow_mut()
        .remove(&id)
        .ok_or(TakeError::NotFound)?;
    let connection = match Rc::try_unwrap(entry) {
        Ok(connection) => connection,
        Err(entry) => {
            state.connections.borrow_mut().insert(id, entry);
            return Err(TakeError::Busy);
        }
    };
    let Connection { read, write, .. } = connection;
    Ok(read.into_inner().reader.unsplit(write.into_inner()))
}

pub struct ServerAcceptor {
    acceptor: TlsAcceptor,
}

impl fmt::Debug for ServerAcceptor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `TlsAcceptor` has no `Debug` impl of its own.
        formatter
            .debug_struct("ServerAcceptor")
            .finish_non_exhaustive()
    }
}

impl ServerAcceptor {
    /// Builds an acceptor from the PEM material an HTTP/2 secure server needs.
    ///
    /// # Errors
    ///
    /// Returns an error when the certificate or key PEM cannot be parsed or the
    /// resulting server config is rejected by rustls.
    pub fn new(
        cert_pem: &str,
        key_pem: &str,
        ca_pem: &str,
        request_cert: bool,
        alpn: &str,
    ) -> Result<Self, JsErrorBox> {
        let config = config::server_config(cert_pem, key_pem, ca_pem, request_cert, alpn)?;
        Ok(Self {
            acceptor: TlsAcceptor::from(config),
        })
    }

    /// Runs the server handshake on an accepted native stream.
    ///
    /// # Errors
    ///
    /// Returns the TLS error or IO error that ended the handshake, mapped to the same
    /// `code\0detail` shape the handshake ops report.
    pub async fn accept<S>(&self, stream: S) -> Result<TlsStream<S>, JsErrorBox>
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let tls = self
            .acceptor
            .accept(stream)
            .await
            .map_err(handshake_error)?;
        Ok(TlsStream::Server(tls))
    }
}
