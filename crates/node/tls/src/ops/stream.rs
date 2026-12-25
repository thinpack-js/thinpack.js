use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::rc::Rc;

use rustls::pki_types::ServerName;
use thinpack_ops::{JsErrorBox, OpState, op2};

use super::certificate::{self, CertificateInfo};
use super::config::{client_config, server_config};
use super::{TlsState, handshake_error, io_error, negotiated_info, rustls_failure, tls_error};

/// How the peer's TLS read side ended. A `close_notify` is a clean half-close;
/// a transport EOF without one is reported separately instead of being
/// presented as an orderly shutdown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PeerClose {
    Open,
    Clean,
    Unclean,
}

enum StreamTls {
    Client(Box<rustls::ClientConnection>),
    Server(Box<rustls::ServerConnection>),
}

impl StreamTls {
    fn read_tls(&mut self, input: &mut &[u8]) -> io::Result<usize> {
        match self {
            Self::Client(connection) => connection.read_tls(input),
            Self::Server(connection) => connection.read_tls(input),
        }
    }

    fn process_new_packets(&mut self) -> Result<rustls::IoState, rustls::Error> {
        match self {
            Self::Client(connection) => connection.process_new_packets(),
            Self::Server(connection) => connection.process_new_packets(),
        }
    }

    fn reader(&mut self) -> rustls::Reader<'_> {
        match self {
            Self::Client(connection) => connection.reader(),
            Self::Server(connection) => connection.reader(),
        }
    }

    fn writer(&mut self) -> rustls::Writer<'_> {
        match self {
            Self::Client(connection) => connection.writer(),
            Self::Server(connection) => connection.writer(),
        }
    }

    fn write_tls(&mut self, output: &mut Vec<u8>) -> io::Result<usize> {
        match self {
            Self::Client(connection) => connection.write_tls(output),
            Self::Server(connection) => connection.write_tls(output),
        }
    }

    fn send_close_notify(&mut self) {
        match self {
            Self::Client(connection) => connection.send_close_notify(),
            Self::Server(connection) => connection.send_close_notify(),
        }
    }

    fn common(&self) -> &rustls::CommonState {
        match self {
            Self::Client(connection) => connection,
            Self::Server(connection) => connection,
        }
    }

    const fn is_server(&self) -> bool {
        matches!(self, Self::Server(_))
    }
}

/// A TLS session whose ciphertext is moved by JavaScript over any byte
/// `Duplex`. Rust owns the protocol state; JS owns the transport and its write
/// completions, so a TLS write callback fires only after the encrypted bytes
/// have been accepted by the underlying stream.
pub(super) struct StreamConnection {
    tls: StreamTls,
    plaintext: VecDeque<Vec<u8>>,
    authorized: bool,
    peer_close: PeerClose,
    eof: bool,
    local_closed: bool,
}

/// Moves rustls' newly decrypted application data directly into owned chunks
/// queued for `op_tls_stream_read`, avoiding an intermediate stack copy + ring
/// buffer copy. A raw EOF is recorded separately from a peer `close_notify` so
/// the caller can report the difference instead of treating both as a clean close.
fn stream_plaintext(stream: &mut StreamConnection, available: usize) -> Result<(), JsErrorBox> {
    let mut remaining = available;
    loop {
        if remaining == 0 {
            // Only probe when EOF arrived without close_notify to surface UnexpectedEof.
            if !stream.eof || stream.peer_close == PeerClose::Clean {
                break;
            }
            let mut probe = [0u8; 1];
            match stream.tls.reader().read(&mut probe) {
                Ok(0) => break,
                Ok(read) => stream.plaintext.push_back(probe[..read].to_vec()),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    if stream.peer_close != PeerClose::Clean {
                        stream.peer_close = PeerClose::Unclean;
                    }
                    break;
                }
                Err(error) => return Err(io_error(error)),
            }
            continue;
        }
        let chunk_size = remaining.min(65_536);
        let mut buffer = vec![0u8; chunk_size];
        match stream.tls.reader().read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                buffer.truncate(read);
                stream.plaintext.push_back(buffer);
                remaining = remaining.saturating_sub(read);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                if stream.peer_close != PeerClose::Clean {
                    stream.peer_close = PeerClose::Unclean;
                }
                break;
            }
            Err(error) => return Err(io_error(error)),
        }
    }
    Ok(())
}

#[op2]
#[expect(
    clippy::too_many_arguments,
    reason = "the op ABI passes tls.connect's option bag positionally"
)]
pub(super) fn op_tls_stream_client(
    state: &OpState,
    #[string] servername: &str,
    #[string] ca_pem: &str,
    #[string] cert_pem: &str,
    #[string] key_pem: &str,
    #[string] alpn: &str,
    reject_unauthorized: bool,
    verify_hostname: bool,
) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let config = client_config(
        ca_pem,
        cert_pem,
        key_pem,
        alpn,
        reject_unauthorized,
        verify_hostname,
    )?;
    let name = ServerName::try_from(servername)
        .map_err(|error| tls_error("ERR_TLS_INVALID_SERVERNAME", error))?
        .to_owned();
    let connection = rustls::ClientConnection::new(config, name)
        .map_err(|error| tls_error("ERR_TLS_CONFIG", error))?;
    let stream = StreamConnection {
        tls: StreamTls::Client(Box::new(connection)),
        plaintext: VecDeque::new(),
        authorized: reject_unauthorized,
        peer_close: PeerClose::Open,
        eof: false,
        local_closed: false,
    };
    let id = state.next_stream_id();
    state.streams.borrow_mut().insert(id, stream);
    Ok(id)
}

#[op2]
pub(super) fn op_tls_stream_server(
    state: &OpState,
    #[string] cert_pem: &str,
    #[string] key_pem: &str,
    #[string] ca_pem: &str,
    request_cert: bool,
    #[string] alpn: &str,
) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let config = server_config(cert_pem, key_pem, ca_pem, request_cert, alpn)?;
    let connection = rustls::ServerConnection::new(config)
        .map_err(|error| tls_error("ERR_TLS_CONFIG", error))?;
    let stream = StreamConnection {
        tls: StreamTls::Server(Box::new(connection)),
        plaintext: VecDeque::new(),
        authorized: true,
        peer_close: PeerClose::Open,
        eof: false,
        local_closed: false,
    };
    let id = state.next_stream_id();
    state.streams.borrow_mut().insert(id, stream);
    Ok(id)
}

#[op2]
pub(super) fn op_tls_stream_feed(
    state: &OpState,
    id: u32,
    #[buffer] data: &[u8],
) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let mut streams = state.streams.borrow_mut();
    let stream = streams
        .get_mut(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    let mut input = data;
    while !input.is_empty() {
        let read = stream.tls.read_tls(&mut input).map_err(io_error)?;
        if read == 0 {
            return Err(tls_error("EIO", "TLS input was not consumed"));
        }
        let io_state = stream.tls.process_new_packets().map_err(rustls_failure)?;
        if io_state.peer_has_closed() {
            stream.peer_close = PeerClose::Clean;
        }
        stream_plaintext(stream, io_state.plaintext_bytes_to_read())?;
    }
    Ok(())
}

#[op2]
pub(super) fn op_tls_stream_eof(state: &OpState, id: u32) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let mut streams = state.streams.borrow_mut();
    let stream = streams
        .get_mut(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    if stream.eof {
        return Ok(());
    }
    stream.eof = true;
    let mut empty: &[u8] = &[];
    stream.tls.read_tls(&mut empty).map_err(io_error)?;
    let io_state = stream.tls.process_new_packets().map_err(rustls_failure)?;
    if io_state.peer_has_closed() {
        stream.peer_close = PeerClose::Clean;
    }
    stream_plaintext(stream, io_state.plaintext_bytes_to_read())
}

#[op2]
pub(super) fn op_tls_stream_write(
    state: &OpState,
    id: u32,
    #[buffer] data: &[u8],
) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let mut streams = state.streams.borrow_mut();
    let stream = streams
        .get_mut(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    let mut input = data;
    while !input.is_empty() {
        let written = stream.tls.writer().write(input).map_err(handshake_error)?;
        if written == 0 {
            return Err(tls_error("ERR_TLS_WRITE", "the TLS send buffer is full"));
        }
        input = &input[written..];
    }
    Ok(())
}

#[op2]
#[buffer]
pub(super) fn op_tls_stream_read(state: &OpState, id: u32) -> Result<Vec<u8>, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let mut streams = state.streams.borrow_mut();
    let stream = streams
        .get_mut(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    if let Some(chunk) = stream.plaintext.pop_front() {
        return Ok(chunk);
    }
    if stream.peer_close == PeerClose::Unclean {
        stream.peer_close = PeerClose::Open;
        return Err(tls_error(
            "ERR_SSL_UNEXPECTED_EOF",
            "peer closed the TLS connection without close_notify",
        ));
    }
    Ok(Vec::new())
}

#[op2]
#[buffer]
pub(super) fn op_tls_stream_output(state: &OpState, id: u32) -> Result<Vec<u8>, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let mut streams = state.streams.borrow_mut();
    let stream = streams
        .get_mut(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    if !stream.tls.common().wants_write() {
        return Ok(Vec::new());
    }
    let mut output = Vec::with_capacity(16_384);
    let count = stream.tls.write_tls(&mut output).map_err(io_error)?;
    output.truncate(count);
    if count > 256 && output.capacity() > count.saturating_mul(4) {
        output.shrink_to_fit();
    }
    Ok(output)
}

#[op2]
pub(super) fn op_tls_stream_shutdown(state: &OpState, id: u32) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let mut streams = state.streams.borrow_mut();
    let stream = streams
        .get_mut(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    if !stream.local_closed {
        stream.tls.send_close_notify();
        stream.local_closed = true;
    }
    Ok(())
}

#[op2]
#[string]
pub(super) fn op_tls_stream_info(state: &OpState, id: u32) -> String {
    let state = state.borrow::<Rc<TlsState>>();
    state.streams.borrow().get(&id).map_or_else(
        || "\0\0\0\0\0".to_owned(),
        |stream| {
            let common = stream.tls.common();
            let alpn = common.alpn_protocol().map_or_else(String::new, |protocol| {
                String::from_utf8_lossy(protocol).into_owned()
            });
            let handshaking = common.is_handshaking();
            let authorized = if stream.tls.is_server() {
                common.peer_certificates().is_some()
            } else {
                stream.authorized
            };
            let reused = matches!(
                common.handshake_kind(),
                Some(rustls::HandshakeKind::Resumed)
            );
            let negotiated = negotiated_info(common);
            format!(
                "{alpn}\0{}\0{}\0{}\0{}\0{}",
                if !handshaking && authorized { "1" } else { "0" },
                if handshaking { "1" } else { "0" },
                if stream.peer_close == PeerClose::Clean {
                    "1"
                } else {
                    "0"
                },
                if reused { "1" } else { "0" },
                negotiated,
            )
        },
    )
}

#[op2]
#[serde]
pub(super) fn op_tls_stream_peer_certificates(
    state: &OpState,
    id: u32,
) -> Result<Vec<CertificateInfo>, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let streams = state.streams.borrow();
    let stream = streams
        .get(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    stream.tls.common().peer_certificates().map_or_else(
        || Ok(Vec::new()),
        |certificates| {
            certificates
                .iter()
                .map(|certificate| certificate::parse_certificate(certificate.as_ref()))
                .collect()
        },
    )
}

#[op2]
pub(super) fn op_tls_stream_close(state: &OpState, id: u32) {
    let state = state.borrow::<Rc<TlsState>>();
    let _ = state.streams.borrow_mut().remove(&id);
}
