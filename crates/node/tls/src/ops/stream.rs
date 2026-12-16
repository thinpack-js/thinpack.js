use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::rc::Rc;

use rustls::pki_types::ServerName;
use thinpack_ops::{JsErrorBox, OpState, op2};

use super::config::client_config;
use super::{TlsState, handshake_error, io_error, rustls_failure, tls_error};

/// How the peer's TLS read side ended. A `close_notify` is a clean half-close;
/// a transport EOF without one is reported separately instead of being
/// presented as an orderly shutdown.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PeerClose {
    Open,
    Clean,
    Unclean,
}

/// A client TLS session whose ciphertext is moved by JavaScript over any byte
/// `Duplex`. Rust owns the protocol state; JS owns the transport and its write
/// completions, so a TLS write callback fires only after the encrypted bytes
/// have been accepted by the underlying stream.
pub(super) struct StreamConnection {
    connection: rustls::ClientConnection,
    plaintext: VecDeque<u8>,
    authorized: bool,
    peer_close: PeerClose,
    eof: bool,
    local_closed: bool,
}

/// Moves rustls' newly decrypted application data into the read queue. A raw
/// EOF is recorded separately from a peer `close_notify` so the caller can
/// report the difference instead of treating both as a clean close. rustls only
/// buffers 16 KiB of received plaintext, so this runs after every feed even
/// when JavaScript has paused its readable side; the queue is not a fixed-size
/// ingress buffer.
fn stream_plaintext(stream: &mut StreamConnection) -> Result<(), JsErrorBox> {
    let mut buffer = [0u8; 16384];
    loop {
        match stream.connection.reader().read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => stream.plaintext.extend(&buffer[..read]),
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

#[op2(fast)]
pub(super) fn op_tls_stream_client(
    state: &OpState,
    #[string] servername: &str,
    #[string] ca_pem: &str,
    #[string] cert_pem: &str,
    #[string] key_pem: &str,
    #[string] alpn: &str,
    reject_unauthorized: bool,
) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let config = client_config(ca_pem, cert_pem, key_pem, alpn, reject_unauthorized)?;
    let name = ServerName::try_from(servername)
        .map_err(|error| tls_error("ERR_TLS_INVALID_SERVERNAME", error))?
        .to_owned();
    let connection = rustls::ClientConnection::new(config, name)
        .map_err(|error| tls_error("ERR_TLS_CONFIG", error))?;
    let stream = StreamConnection {
        connection,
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

#[op2(fast)]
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
        let read = stream.connection.read_tls(&mut input).map_err(io_error)?;
        if read == 0 {
            return Err(tls_error("EIO", "TLS input was not consumed"));
        }
        let io_state = stream
            .connection
            .process_new_packets()
            .map_err(rustls_failure)?;
        if io_state.peer_has_closed() {
            stream.peer_close = PeerClose::Clean;
        }
        stream_plaintext(stream)?;
    }
    Ok(())
}

#[op2(fast)]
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
    stream.connection.read_tls(&mut empty).map_err(io_error)?;
    let io_state = stream
        .connection
        .process_new_packets()
        .map_err(rustls_failure)?;
    if io_state.peer_has_closed() {
        stream.peer_close = PeerClose::Clean;
    }
    stream_plaintext(stream)
}

#[op2(fast)]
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
        let written = stream
            .connection
            .writer()
            .write(input)
            .map_err(handshake_error)?;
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
    if stream.plaintext.is_empty() {
        if stream.peer_close == PeerClose::Unclean {
            stream.peer_close = PeerClose::Open;
            return Err(tls_error(
                "ERR_SSL_UNEXPECTED_EOF",
                "peer closed the TLS connection without close_notify",
            ));
        }
        return Ok(Vec::new());
    }
    let count = stream.plaintext.len().min(65536);
    Ok(stream.plaintext.drain(..count).collect())
}

#[op2]
#[buffer]
pub(super) fn op_tls_stream_output(state: &OpState, id: u32) -> Result<Vec<u8>, JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let mut streams = state.streams.borrow_mut();
    let stream = streams
        .get_mut(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    let mut output = Vec::new();
    let count = stream.connection.write_tls(&mut output).map_err(io_error)?;
    output.truncate(count);
    Ok(output)
}

#[op2(fast)]
pub(super) fn op_tls_stream_shutdown(state: &OpState, id: u32) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Rc<TlsState>>();
    let mut streams = state.streams.borrow_mut();
    let stream = streams
        .get_mut(&id)
        .ok_or_else(|| tls_error("EBADF", "connection closed"))?;
    if !stream.local_closed {
        stream.connection.send_close_notify();
        stream.local_closed = true;
    }
    Ok(())
}

#[op2]
#[string]
pub(super) fn op_tls_stream_info(state: &OpState, id: u32) -> String {
    let state = state.borrow::<Rc<TlsState>>();
    state.streams.borrow().get(&id).map_or_else(
        || "\0\0\0".to_owned(),
        |stream| {
            let alpn = stream
                .connection
                .alpn_protocol()
                .map_or_else(String::new, |protocol| {
                    String::from_utf8_lossy(protocol).into_owned()
                });
            let handshaking = stream.connection.is_handshaking();
            format!(
                "{alpn}\0{}\0{}\0{}",
                if !handshaking && stream.authorized {
                    "1"
                } else {
                    "0"
                },
                if handshaking { "1" } else { "0" },
                if stream.peer_close == PeerClose::Clean {
                    "1"
                } else {
                    "0"
                },
            )
        },
    )
}

#[op2(fast)]
pub(super) fn op_tls_stream_close(state: &OpState, id: u32) {
    let state = state.borrow::<Rc<TlsState>>();
    let _ = state.streams.borrow_mut().remove(&id);
}
