use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::rc::Rc;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use bytes::{Buf, Bytes, BytesMut};
use deno_core::convert::ByteString;
use deno_core::{OpDecl, OpState, op2};
use deno_error::JsErrorBox;
use h2::client::{self, SendRequest};
use h2::server::{Connection as ServerConnection, SendResponse};
use h2::{PingPong, Reason, RecvStream, SendStream};
use http::{HeaderMap, Request, Response, Version};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use crate::events::{
    Headers, ListenerInfo, SessionEvent, SessionInfo, StreamEvent, header_entries, request_entries,
};

pub(crate) const OPS: &[OpDecl] = &[
    op_http2_connect(),
    op_http2_connect_tls(),
    op_http2_request(),
    op_http2_write(),
    op_http2_next_event(),
    op_http2_reset_stream(),
    op_http2_close_session(),
    op_http2_session_info(),
    op_http2_goaway(),
    op_http2_listen(),
    op_http2_listen_secure(),
    op_http2_set_secure_context(),
    op_http2_listener_close(),
    op_http2_accept_session(),
    op_http2_session_event(),
    op_http2_respond(),
    op_http2_send_trailers(),
    op_http2_ping(),
];

enum SessionCommand {
    GoAway(Reason),
}

enum Inject {
    Frame(Vec<u8>),
    Close,
}

struct Session {
    send: Mutex<Option<SendRequest<Bytes>>>,
    streams: Mutex<HashMap<u32, Arc<Stream>>>,
    driver: Mutex<Option<tokio::task::JoinHandle<()>>>,
    events: mpsc::UnboundedSender<SessionEvent>,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<SessionEvent>>,
    info: Option<SessionInfo>,
    ping: tokio::sync::Mutex<Option<PingPong>>,
    control: mpsc::UnboundedSender<SessionCommand>,
    inject: Mutex<Option<mpsc::UnboundedSender<Inject>>>,
}

struct Stream {
    session: u32,
    events: mpsc::UnboundedSender<StreamEvent>,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<StreamEvent>>,
    outbound: tokio::sync::Mutex<Option<Outbound>>,
}

enum Outbound {
    Pending(SendResponse<Bytes>),
    Open(SendStream<Bytes>),
}

#[derive(Default)]
pub(crate) struct Http2State {
    sessions: Mutex<HashMap<u32, Arc<Session>>>,
    streams: Mutex<HashMap<u32, Arc<Stream>>>,
    listeners: Mutex<HashMap<u32, Arc<Listener>>>,
}

impl Http2State {
    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<Session>>> {
        self.sessions.lock().expect("http2 session table")
    }

    fn streams(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<Stream>>> {
        self.streams.lock().expect("http2 stream table")
    }

    fn listeners(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Arc<Listener>>> {
        self.listeners.lock().expect("http2 listeners")
    }
}

impl Drop for Http2State {
    fn drop(&mut self) {
        for session in self
            .sessions
            .get_mut()
            .expect("http2 session table")
            .values()
        {
            session.stop_driver();
        }
    }
}

impl Session {
    fn stop_driver(&self) {
        let driver = self.driver.lock().expect("http2 driver").take();
        if let Some(driver) = driver {
            driver.abort();
        }
        let inject = self.inject.lock().expect("http2 inject").take();
        if let Some(inject) = inject {
            let _ = inject.send(Inject::Close);
        }
    }
}

static SESSIONS: thinpack_core::IdCounter = thinpack_core::IdCounter::new();
static STREAMS: thinpack_core::IdCounter = thinpack_core::IdCounter::new();
static LISTENERS: thinpack_core::IdCounter = thinpack_core::IdCounter::new();

fn next_session_id() -> u32 {
    SESSIONS.next()
}

fn next_stream_id() -> u32 {
    STREAMS.next()
}

fn session_of(state: &Http2State, id: u32) -> Result<Arc<Session>, JsErrorBox> {
    state
        .sessions()
        .get(&id)
        .cloned()
        .ok_or_else(|| JsErrorBox::new("Error", "ERR_HTTP2_INVALID_SESSION\0session is closed"))
}

fn stream_of(state: &Http2State, id: u32) -> Result<Arc<Stream>, JsErrorBox> {
    state
        .streams()
        .get(&id)
        .cloned()
        .ok_or_else(|| JsErrorBox::new("Error", "ERR_HTTP2_INVALID_STREAM\0stream is closed"))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used as a direct `map_err` handler, which requires an owned error"
)]
fn http2_error(error: h2::Error) -> JsErrorBox {
    JsErrorBox::new("Error", format!("ERR_HTTP2_ERROR\0{error}"))
}

fn invalid(detail: &str) -> JsErrorBox {
    JsErrorBox::new("Error", format!("ERR_HTTP2_ERROR\0{detail}"))
}

fn closed_error() -> JsErrorBox {
    JsErrorBox::new("Error", "ERR_HTTP2_STREAM_ERROR\0stream is closed")
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used as a direct `map_err` handler, which requires an owned error"
)]
fn io_error(error: io::Error) -> JsErrorBox {
    let errno = error.raw_os_error().map_or(5, |code| -code);
    JsErrorBox::new("Error", errno.to_string())
}

fn insert_session(state: &Http2State, session: Session) -> u32 {
    let id = next_session_id();
    state.sessions().insert(id, Arc::new(session));
    id
}

fn new_session(
    send: Option<SendRequest<Bytes>>,
    info: Option<SessionInfo>,
    ping: Option<PingPong>,
    inject: Option<mpsc::UnboundedSender<Inject>>,
) -> (Session, mpsc::UnboundedReceiver<SessionCommand>) {
    let (events, incoming) = mpsc::unbounded_channel();
    let (control, commands) = mpsc::unbounded_channel();
    (
        Session {
            send: Mutex::new(send),
            streams: Mutex::new(HashMap::new()),
            driver: Mutex::new(None),
            events,
            incoming: tokio::sync::Mutex::new(incoming),
            info,
            ping: tokio::sync::Mutex::new(ping),
            control,
            inject: Mutex::new(inject),
        },
        commands,
    )
}

fn header_text(bytes: ByteString) -> Result<String, JsErrorBox> {
    String::from_utf8(bytes.into()).map_err(|_| invalid("header is not ASCII"))
}

fn request_from_headers(headers: Headers) -> Result<Request<()>, JsErrorBox> {
    let mut method = "GET".to_owned();
    let mut scheme = "http".to_owned();
    let mut authority = String::new();
    let mut path = "/".to_owned();
    let mut fields = Vec::new();
    for (name, value) in headers {
        let name = header_text(name)?;
        let value = header_text(value)?;
        match name.as_str() {
            ":method" => method = value,
            ":scheme" => scheme = value,
            ":authority" => authority = value,
            ":path" => path = value,
            _ => fields.push((name, value)),
        }
    }
    let uri = if authority.is_empty() {
        format!("{scheme}://{path}")
    } else {
        format!("{scheme}://{authority}{path}")
    };
    let mut builder = Request::builder()
        .method(method.as_str())
        .version(Version::HTTP_2)
        .uri(uri);
    for (name, value) in fields {
        builder = builder.header(name, value);
    }
    builder
        .body(())
        .map_err(|error| invalid(&error.to_string()))
}

fn response_from_headers(headers: Headers) -> Result<Response<()>, JsErrorBox> {
    let mut status = 200u16;
    let mut fields = Vec::new();
    for (name, value) in headers {
        let name = header_text(name)?;
        let value = header_text(value)?;
        if name == ":status" {
            status = value.parse().map_err(|_| invalid("invalid :status"))?;
        } else if name.starts_with(':') {
            return Err(invalid(&format!("unsupported pseudo header {name}")));
        } else {
            fields.push((name, value));
        }
    }
    let mut builder = Response::builder().version(Version::HTTP_2).status(status);
    for (name, value) in fields {
        builder = builder.header(name, value);
    }
    builder
        .body(())
        .map_err(|error| invalid(&error.to_string()))
}

fn trailers_from_headers(headers: Headers) -> Result<HeaderMap, JsErrorBox> {
    let mut trailers = HeaderMap::new();
    for (name, value) in headers {
        let name = header_text(name)?;
        let value = header_text(value)?;
        let name = http::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| invalid(&format!("invalid header name {name}")))?;
        let value = http::header::HeaderValue::from_str(&value)
            .map_err(|_| invalid(&format!("invalid header value for {name}")))?;
        trailers.insert(name, value);
    }
    Ok(trailers)
}

#[op2]
async fn op_http2_connect(state: Rc<RefCell<OpState>>, tcp_id: u32) -> Result<u32, JsErrorBox> {
    let http2 = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let tcp =
        thinpack_node_net::take_stream(&state.borrow(), tcp_id).map_err(|error| match error {
            thinpack_node_net::TakeStreamError::NotFound => {
                JsErrorBox::new("Error", "EBADF\0unknown connection")
            }
            thinpack_node_net::TakeStreamError::Busy => {
                JsErrorBox::new("Error", "EBUSY\0connection is busy")
            }
            thinpack_node_net::TakeStreamError::NotTcp => JsErrorBox::new(
                "Error",
                "ERR_NOT_IMPLEMENTED\0HTTP/2 over a Unix domain socket",
            ),
            thinpack_node_net::TakeStreamError::Io(error) => JsErrorBox::new(
                "Error",
                format!("-{}\0{error}", error.raw_os_error().unwrap_or(5)),
            ),
        })?;
    connect_session(&http2, tcp).await
}

fn injectable_transport<S>(
    transport: S,
    observer: Arc<Mutex<Option<mpsc::UnboundedSender<SessionEvent>>>>,
) -> (tokio::io::DuplexStream, mpsc::UnboundedSender<Inject>)
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (h2_io, proxy_io) = tokio::io::duplex(64 * 1024);
    let (inject, mut frames): (
        mpsc::UnboundedSender<Inject>,
        mpsc::UnboundedReceiver<Inject>,
    ) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let (mut transport_read, mut transport_write) = tokio::io::split(transport);
        let (mut h2_read, mut h2_write) = tokio::io::split(proxy_io);
        let (closed, mut remote_closed) = tokio::sync::oneshot::channel();
        let reader_observer = Arc::clone(&observer);
        let reader = tokio::spawn(async move {
            let mut buffer = vec![0u8; 16 * 1024];
            let mut pending = BytesMut::new();
            loop {
                match transport_read.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        observe_frames(&mut pending, &buffer[..count], &reader_observer);
                        if h2_write.write_all(&buffer[..count]).await.is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = closed.send(());
        });
        let mut buffer = vec![0u8; 16 * 1024];
        loop {
            tokio::select! {
                _ = &mut remote_closed => break,
                read = h2_read.read(&mut buffer) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        if transport_write.write_all(&buffer[..count]).await.is_err() {
                            break;
                        }
                    }
                },
                frame = frames.recv() => match frame {
                    Some(Inject::Frame(frame)) => {
                        if transport_write.write_all(&frame).await.is_err() {
                            break;
                        }
                    }
                    Some(Inject::Close) | None => {
                        let _ = transport_write.shutdown().await;
                        break;
                    }
                },
            }
        }
        reader.abort();
    });
    (h2_io, inject)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "RFC 9113 encodes the frame payload length in a 24-bit field, so the low three bytes of the length are exactly the frame header"
)]
fn goaway_frame(last_stream_id: u32, code: u32, debug: &[u8]) -> Vec<u8> {
    let length = 8 + debug.len();
    let mut frame = Vec::with_capacity(9 + length);
    frame.extend_from_slice(&[
        (length >> 16) as u8,
        (length >> 8) as u8,
        length as u8,
        0x07,
        0,
        0,
        0,
        0,
        0,
    ]);
    frame.extend_from_slice(&(last_stream_id & 0x7fff_ffff).to_be_bytes());
    frame.extend_from_slice(&code.to_be_bytes());
    frame.extend_from_slice(debug);
    frame
}

fn observe_frames(
    pending: &mut BytesMut,
    data: &[u8],
    observer: &Arc<Mutex<Option<mpsc::UnboundedSender<SessionEvent>>>>,
) {
    pending.extend_from_slice(data);
    loop {
        if pending.len() < 9 {
            return;
        }
        let length =
            ((pending[0] as usize) << 16) | ((pending[1] as usize) << 8) | pending[2] as usize;
        if pending.len() < 9 + length {
            return;
        }
        if pending[3] == 0x07 && length >= 8 {
            let code = u32::from_be_bytes([pending[13], pending[14], pending[15], pending[16]]);
            let last = u32::from_be_bytes([pending[9], pending[10], pending[11], pending[12]])
                & 0x7fff_ffff;
            let debug = &pending[17..9 + length];
            let event = SessionEvent::Goaway {
                code,
                last_stream_id: last,
                opaque: (!debug.is_empty()).then(|| debug.to_vec().into()).into(),
            };
            if let Some(sender) = observer.lock().expect("http2 goaway observer").as_ref() {
                let _ = sender.send(event);
            }
        }
        pending.advance(9 + length);
    }
}

#[op2]
async fn op_http2_connect_tls(state: Rc<RefCell<OpState>>, tls_id: u32) -> Result<u32, JsErrorBox> {
    let http2 = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let tls =
        thinpack_node_tls::take_connection(&state.borrow(), tls_id).map_err(
            |error| match error {
                thinpack_node_tls::TakeError::NotFound => {
                    JsErrorBox::new("Error", "EBADF\0unknown connection")
                }
                thinpack_node_tls::TakeError::Busy => {
                    JsErrorBox::new("Error", "EBUSY\0connection is busy")
                }
            },
        )?;
    connect_session(&http2, tls).await
}

async fn connect_session<S>(state: &Arc<Http2State>, transport: S) -> Result<u32, JsErrorBox>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    let observer = Arc::new(Mutex::new(None));
    let (transport, inject) = injectable_transport(transport, Arc::clone(&observer));
    let (send, mut connection) = client::handshake(transport).await.map_err(http2_error)?;
    let send = send.ready().await.map_err(http2_error)?;
    let ping = connection.ping_pong();
    let (session, _commands) = new_session(Some(send), None, ping, Some(inject));
    let id = insert_session(state, session);
    let events = session_of(state, id)?.events.clone();
    *observer.lock().expect("http2 goaway observer") = Some(events.clone());
    let driver = tokio::spawn(async move {
        let _ = connection.await;
        let _ = events.send(SessionEvent::Close);
    });
    *session_of(state, id)?.driver.lock().expect("http2 driver") = Some(driver);
    Ok(id)
}

#[op2]
fn op_http2_request(
    state: &OpState,
    session_id: u32,
    #[scoped] headers: Headers,
    end_stream: bool,
) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Arc<Http2State>>();
    let session = session_of(state, session_id)?;
    let request = request_from_headers(headers)?;
    let stream_id = next_stream_id();
    let mut send = session.send.lock().expect("http2 send");
    let send = send
        .as_mut()
        .ok_or_else(|| JsErrorBox::new("Error", "ERR_HTTP2_INVALID_SESSION\0session is closed"))?;
    let (response, send_stream) = send
        .send_request(request, end_stream)
        .map_err(http2_error)?;
    let (events, incoming) = mpsc::unbounded_channel();
    let stream = Arc::new(Stream {
        session: session_id,
        events: events.clone(),
        incoming: tokio::sync::Mutex::new(incoming),
        outbound: tokio::sync::Mutex::new(Some(Outbound::Open(send_stream))),
    });
    session
        .streams
        .lock()
        .expect("http2 session streams")
        .insert(stream_id, stream.clone());
    state.streams().insert(stream_id, stream);
    tokio::spawn(read_response(response, events));
    Ok(stream_id)
}

async fn read_response(
    response: client::ResponseFuture,
    events: mpsc::UnboundedSender<StreamEvent>,
) {
    let response = match response.await {
        Ok(response) => response,
        Err(error) => {
            let _ = events.send(StreamEvent::Failure(error.to_string()));
            return;
        }
    };
    let (parts, body) = response.into_parts();
    let event = StreamEvent::Response {
        end_stream: body.is_end_stream(),
        status: parts.status.as_u16(),
        headers: header_entries(&parts.headers),
    };
    if events.send(event).is_err() {
        return;
    }
    read_body(body, events).await;
}

async fn read_body(mut body: RecvStream, events: mpsc::UnboundedSender<StreamEvent>) {
    if !body.is_end_stream() {
        loop {
            match body.data().await {
                Some(Ok(chunk)) => {
                    let _ = body.flow_control().release_capacity(chunk.len());
                    if events
                        .send(StreamEvent::Data(chunk.to_vec().into()))
                        .is_err()
                    {
                        return;
                    }
                }
                Some(Err(error)) => {
                    if let Some(reason) = error.reason() {
                        let _ = events.send(StreamEvent::Close {
                            reason: u32::from(reason),
                        });
                        return;
                    }
                    let _ = events.send(StreamEvent::Failure(error.to_string()));
                    return;
                }
                None => break,
            }
        }
        match body.trailers().await {
            Ok(Some(trailers)) => {
                if events
                    .send(StreamEvent::Trailers(header_entries(&trailers)))
                    .is_err()
                {
                    return;
                }
            }
            Ok(None) => {}
            Err(error) => {
                let _ = events.send(StreamEvent::Failure(error.to_string()));
                return;
            }
        }
    }
    let _ = events.send(StreamEvent::End);
    let _ = events.send(StreamEvent::Close { reason: 0 });
}

#[op2]
async fn op_http2_write(
    state: Rc<RefCell<OpState>>,
    stream_id: u32,
    #[buffer(copy)] data: Vec<u8>,
    end_stream: bool,
) -> Result<(), JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let stream = stream_of(&state, stream_id)?;
    let mut outbound = stream.outbound.lock().await;
    {
        let sender = match outbound.as_mut() {
            Some(Outbound::Open(sender)) => sender,
            Some(Outbound::Pending(_)) => {
                return Err(invalid("respond() must be called before writing"));
            }
            None => return Err(closed_error()),
        };
        let mut data = Bytes::from(data);
        if data.is_empty() {
            if end_stream {
                sender.send_data(Bytes::new(), true).map_err(http2_error)?;
            }
        } else {
            while !data.is_empty() {
                sender.reserve_capacity(data.len());
                let available = std::future::poll_fn(|context| sender.poll_capacity(context))
                    .await
                    .ok_or_else(closed_error)?
                    .map_err(http2_error)?;
                let chunk = data.split_to(available.min(data.len()));
                sender
                    .send_data(chunk, end_stream && data.is_empty())
                    .map_err(http2_error)?;
            }
        }
    }
    if end_stream {
        *outbound = None;
    }
    Ok(())
}

#[op2]
async fn op_http2_respond(
    state: Rc<RefCell<OpState>>,
    stream_id: u32,
    #[scoped] headers: Headers,
    end_stream: bool,
) -> Result<(), JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let stream = stream_of(&state, stream_id)?;
    let response = response_from_headers(headers)?;
    let mut outbound = stream.outbound.lock().await;
    let mut pending = match outbound.take() {
        Some(Outbound::Pending(response_handle)) => response_handle,
        Some(Outbound::Open(sender)) => {
            *outbound = Some(Outbound::Open(sender));
            return Err(invalid("respond() has already been called"));
        }
        None => return Err(closed_error()),
    };
    let sender = pending
        .send_response(response, end_stream)
        .map_err(http2_error)?;
    if !end_stream {
        *outbound = Some(Outbound::Open(sender));
    }
    Ok(())
}

#[op2]
async fn op_http2_send_trailers(
    state: Rc<RefCell<OpState>>,
    stream_id: u32,
    #[scoped] headers: Headers,
) -> Result<(), JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let stream = stream_of(&state, stream_id)?;
    let trailers = trailers_from_headers(headers)?;
    let mut outbound = stream.outbound.lock().await;
    match outbound.take() {
        Some(Outbound::Open(mut sender)) => sender.send_trailers(trailers).map_err(http2_error),
        Some(Outbound::Pending(response)) => {
            *outbound = Some(Outbound::Pending(response));
            Err(invalid("respond() must be called before sending trailers"))
        }
        None => Err(closed_error()),
    }
}

#[op2(async(lazy), fast)]
async fn op_http2_next_event(
    state: Rc<RefCell<OpState>>,
    stream_id: u32,
) -> Result<Option<StreamEvent>, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let stream = stream_of(&state, stream_id)?;
    let mut incoming = stream.incoming.lock().await;
    Ok(incoming.recv().await)
}

#[op2]
async fn op_http2_reset_stream(state: Rc<RefCell<OpState>>, stream_id: u32, reason: u32) {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let Some(stream) = state.streams().remove(&stream_id) else {
        return;
    };
    let session = state.sessions().get(&stream.session).cloned();
    if let Some(session) = session {
        session
            .streams
            .lock()
            .expect("http2 session streams")
            .remove(&stream_id);
    }
    let mut outbound = stream.outbound.lock().await;
    match outbound.take() {
        Some(Outbound::Open(mut sender)) => sender.send_reset(Reason::from(reason)),
        Some(Outbound::Pending(mut response)) => response.send_reset(Reason::from(reason)),
        None => {}
    }
}

#[op2(fast)]
fn op_http2_close_session(state: &OpState, session_id: u32) {
    let state = state.borrow::<Arc<Http2State>>();
    let Some(session) = state.sessions().remove(&session_id) else {
        return;
    };
    session.send.lock().expect("http2 send").take();
    session.stop_driver();
    let pending = std::mem::take(&mut *session.streams.lock().expect("http2 session streams"));
    let mut table = state.streams();
    for (stream_id, stream) in pending {
        let _ = stream.events.send(StreamEvent::Close { reason: 0 });
        table.remove(&stream_id);
    }
    let _ = session.events.send(SessionEvent::Close);
}

#[op2]
fn op_http2_session_info(
    state: &OpState,
    session_id: u32,
) -> Result<Option<SessionInfo>, JsErrorBox> {
    let state = state.borrow::<Arc<Http2State>>();
    Ok(session_of(state, session_id)?.info.clone())
}

#[op2(fast)]
fn op_http2_goaway(
    state: &OpState,
    session_id: u32,
    code: u32,
    last_stream_id: u32,
    #[buffer] opaque: &[u8],
) -> Result<(), JsErrorBox> {
    let state = state.borrow::<Arc<Http2State>>();
    let session = session_of(state, session_id)?;
    let is_client = session.send.lock().expect("http2 send").is_some();
    if is_client || last_stream_id != 0 || !opaque.is_empty() {
        let inject = session
            .inject
            .lock()
            .expect("http2 inject")
            .clone()
            .ok_or_else(|| {
                JsErrorBox::new("Error", "ERR_HTTP2_INVALID_SESSION\0session is closed")
            })?;
        inject
            .send(Inject::Frame(goaway_frame(last_stream_id, code, opaque)))
            .map_err(|_| {
                JsErrorBox::new("Error", "ERR_HTTP2_INVALID_SESSION\0session is closed")
            })?;
        return Ok(());
    }
    session
        .control
        .send(SessionCommand::GoAway(Reason::from(code)))
        .map_err(|_| JsErrorBox::new("Error", "ERR_HTTP2_INVALID_SESSION\0session is closed"))
}

struct Listener {
    tcp: TcpListener,
    acceptor: Mutex<Option<Arc<thinpack_node_tls::ServerAcceptor>>>,
    notify: Arc<tokio::sync::Notify>,
}

fn next_listener_id() -> u32 {
    LISTENERS.next()
}

const ALPN_H2: &str = "h2";
const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

#[rustfmt::skip]
const BAD_PREFACE_REPLY: [u8; 26] = [
    0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x08, 0x07, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02,
];

fn register_listener(
    state: &Http2State,
    listener: TcpListener,
    acceptor: Option<thinpack_node_tls::ServerAcceptor>,
) -> Result<ListenerInfo, JsErrorBox> {
    let local = listener
        .local_addr()
        .map(|address| address.to_string())
        .map_err(io_error)?;
    let id = next_listener_id();
    state.listeners().insert(
        id,
        Arc::new(Listener {
            tcp: listener,
            acceptor: Mutex::new(acceptor.map(Arc::new)),
            notify: Arc::new(tokio::sync::Notify::new()),
        }),
    );
    Ok(ListenerInfo { id, local })
}

#[op2(async(lazy), fast)]
async fn op_http2_listen(
    state: Rc<RefCell<OpState>>,
    #[string] host: String,
    port: u16,
) -> Result<ListenerInfo, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let listener = TcpListener::bind((host.as_str(), port))
        .await
        .map_err(io_error)?;
    register_listener(&state, listener, None)
}

#[op2(async(lazy), fast)]
async fn op_http2_listen_secure(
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
    register_listener(&state, listener, Some(acceptor))
}

#[op2(fast)]
fn op_http2_listener_close(state: &OpState, listener_id: u32) {
    let state = state.borrow::<Arc<Http2State>>();
    let listener = state.listeners().remove(&listener_id);
    if let Some(listener) = listener {
        listener.notify.notify_waiters();
    }
}

#[op2(fast)]
fn op_http2_set_secure_context(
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
        .ok_or_else(|| JsErrorBox::new("Error", "EBADF\0listener closed"))?;
    let mut acceptor_slot = listener.acceptor.lock().expect("http2 listener acceptor");
    if acceptor_slot.is_none() {
        return Err(invalid("setSecureContext on a plaintext h2c listener"));
    }
    *acceptor_slot = Some(Arc::new(acceptor));
    Ok(())
}

#[op2(async(lazy), fast)]
async fn op_http2_accept_session(
    state: Rc<RefCell<OpState>>,
    listener_id: u32,
) -> Result<u32, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let listener = state
        .listeners()
        .get(&listener_id)
        .cloned()
        .ok_or_else(|| JsErrorBox::new("Error", "EBADF\0listener closed"))?;
    let accepted = tokio::select! {
        accepted = listener.tcp.accept() => accepted,
        () = listener.notify.notified() => {
            return Err(JsErrorBox::new("Error", "ECANCELED\0listener closed"))
        }
    };
    let (mut tcp, _peer) = accepted.map_err(io_error)?;
    let _ = tcp.set_nodelay(true);
    let local = tcp
        .local_addr()
        .map(|address| address.to_string())
        .unwrap_or_default();
    let remote = tcp
        .peer_addr()
        .map(|address| address.to_string())
        .unwrap_or_default();
    let acceptor = listener
        .acceptor
        .lock()
        .expect("http2 listener acceptor")
        .clone();
    let transport: Box<dyn thinpack_node_tls::AsyncReadWrite> = if let Some(acceptor) = &acceptor {
        acceptor.accept(tcp).await?
    } else if reject_bad_preface(&mut tcp).await? {
        return Err(JsErrorBox::new(
            "Error",
            "ERR_HTTP2_ERROR\0Received bad client magic byte string",
        ));
    } else {
        Box::new(tcp)
    };
    let observer = Arc::new(Mutex::new(None));
    let (transport, inject) = injectable_transport(transport, Arc::clone(&observer));
    let mut connection = h2::server::handshake(transport)
        .await
        .map_err(http2_error)?;
    let ping = connection.ping_pong();
    let (session, commands) = new_session(
        None,
        Some(SessionInfo { local, remote }),
        ping,
        Some(inject),
    );
    let session_id = insert_session(&state, session);
    let events = session_of(&state, session_id)?.events.clone();
    *observer.lock().expect("http2 goaway observer") = Some(events.clone());
    let driver = tokio::spawn(accept_requests(
        connection,
        Arc::downgrade(&state),
        session_id,
        events,
        commands,
    ));
    *session_of(&state, session_id)?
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
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin,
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
                .insert(stream_id, stream.clone());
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

#[op2(async(lazy), fast)]
async fn op_http2_session_event(
    state: Rc<RefCell<OpState>>,
    session_id: u32,
) -> Result<Option<SessionEvent>, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let session = session_of(&state, session_id)?;
    let mut incoming = session.incoming.lock().await;
    Ok(incoming.recv().await)
}

#[op2(async(lazy), fast)]
async fn op_http2_ping(state: Rc<RefCell<OpState>>, session_id: u32) -> Result<(), JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let session = session_of(&state, session_id)?;
    let mut ping = session.ping.lock().await;
    let ping = ping
        .as_mut()
        .ok_or_else(|| JsErrorBox::new("Error", "ERR_HTTP2_PING_CANCEL\0connection closed"))?;
    ping.ping(h2::Ping::opaque()).await.map_err(http2_error)?;
    Ok(())
}
