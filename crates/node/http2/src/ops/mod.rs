mod client;
mod headers;
mod server;
mod stream;
mod transport;

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::Bytes;
use h2::client::SendRequest;
use h2::server::SendResponse;
use h2::{FlowControl, PingPong, Reason, SendStream};
use rustc_hash::FxHashMap;
use thinpack_core::uv::io_error_to_uv;
use thinpack_ops::{JsErrorBox, OpDecl};
use tokio::sync::{Notify, mpsc};

use crate::events::{SessionEvent, SessionInfo, StreamEvent};

use server::Listener;

pub(crate) const OPS: &[OpDecl] = &[
    client::op_http2_connect(),
    client::op_http2_connect_tls(),
    client::op_http2_request(),
    stream::op_http2_write(),
    stream::op_http2_next_event(),
    stream::op_http2_read_data(),
    stream::op_http2_reset_stream(),
    stream::op_http2_close_session(),
    stream::op_http2_session_info(),
    stream::op_http2_goaway(),
    server::op_http2_listen(),
    server::op_http2_listen_unix(),
    server::op_http2_listen_secure(),
    server::op_http2_listen_secure_unix(),
    server::op_http2_set_secure_context(),
    server::op_http2_listener_close(),
    server::op_http2_accept_session(),
    stream::op_http2_session_event(),
    stream::op_http2_respond(),
    stream::op_http2_send_trailers(),
    stream::op_http2_ping(),
];

enum SessionCommand {
    GoAway(Reason),
}

struct Session {
    send: Mutex<Option<SendRequest<Bytes>>>,
    streams: Mutex<FxHashMap<u32, Arc<Stream>>>,
    driver: Mutex<Option<tokio::task::JoinHandle<()>>>,
    events: mpsc::UnboundedSender<SessionEvent>,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<SessionEvent>>,
    info: Option<SessionInfo>,
    ping: tokio::sync::Mutex<Option<PingPong>>,
    control: mpsc::UnboundedSender<SessionCommand>,
    inject: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
}

const STREAM_CHANNEL_CAPACITY: usize = 16;

enum InternalStreamEvent {
    Control(StreamEvent),
    Data { bytes: Bytes, flow: FlowControl },
}

struct Stream {
    session: u32,
    incoming: tokio::sync::Mutex<mpsc::Receiver<InternalStreamEvent>>,
    stashed_control: Mutex<Option<StreamEvent>>,
    stashed_data: Mutex<Option<Vec<u8>>>,
    close_flag: AtomicBool,
    close_notify: Notify,
    close_emitted: AtomicBool,
    outbound: tokio::sync::Mutex<Option<Outbound>>,
}

impl Stream {
    fn new(
        session: u32,
        incoming: mpsc::Receiver<InternalStreamEvent>,
        outbound: Outbound,
    ) -> Self {
        Self {
            session,
            incoming: tokio::sync::Mutex::new(incoming),
            stashed_control: Mutex::new(None),
            stashed_data: Mutex::new(None),
            close_flag: AtomicBool::new(false),
            close_notify: Notify::new(),
            close_emitted: AtomicBool::new(false),
            outbound: tokio::sync::Mutex::new(Some(outbound)),
        }
    }

    fn cancel_close(&self) {
        self.close_flag.store(true, Ordering::Release);
        self.close_notify.notify_waiters();
    }

    async fn recv_or_close(
        &self,
        incoming: &mut mpsc::Receiver<InternalStreamEvent>,
    ) -> Option<Option<InternalStreamEvent>> {
        if self.close_flag.load(Ordering::Acquire) {
            return None;
        }
        let notified = self.close_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.close_flag.load(Ordering::Acquire) {
            return None;
        }
        tokio::select! {
            event = incoming.recv() => Some(event),
            () = &mut notified => None,
        }
    }
}

enum Outbound {
    Pending(SendResponse<Bytes>),
    Open(SendStream<Bytes>),
}

#[derive(Default)]
pub(crate) struct Http2State {
    sessions: Mutex<FxHashMap<u32, Arc<Session>>>,
    streams: Mutex<FxHashMap<u32, Arc<Stream>>>,
    listeners: Mutex<FxHashMap<u32, Arc<Listener>>>,
}

impl Http2State {
    fn sessions(&self) -> MutexGuard<'_, FxHashMap<u32, Arc<Session>>> {
        self.sessions.lock().expect("http2 session table")
    }

    fn streams(&self) -> MutexGuard<'_, FxHashMap<u32, Arc<Stream>>> {
        self.streams.lock().expect("http2 stream table")
    }

    fn listeners(&self) -> MutexGuard<'_, FxHashMap<u32, Arc<Listener>>> {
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
        self.inject.lock().expect("http2 inject").take();
    }
}

static SESSIONS: thinpack_core::IdCounter = thinpack_core::IdCounter::new();
static STREAMS: thinpack_core::IdCounter = thinpack_core::IdCounter::new();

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
        .ok_or_else(invalid_session)
}

fn stream_of(state: &Http2State, id: u32) -> Result<Arc<Stream>, JsErrorBox> {
    state
        .streams()
        .get(&id)
        .cloned()
        .ok_or_else(|| JsErrorBox::coded("ERR_HTTP2_INVALID_STREAM", "stream is closed"))
}

fn invalid_session() -> JsErrorBox {
    JsErrorBox::coded("ERR_HTTP2_INVALID_SESSION", "session is closed")
}

fn http2_error(error: h2::Error) -> JsErrorBox {
    JsErrorBox::coded("ERR_HTTP2_ERROR", error)
}

fn invalid(detail: &str) -> JsErrorBox {
    JsErrorBox::coded("ERR_HTTP2_ERROR", detail)
}

fn closed_error() -> JsErrorBox {
    JsErrorBox::coded("ERR_HTTP2_STREAM_ERROR", "stream is closed")
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used as a direct `map_err` handler, which requires an owned error"
)]
fn io_error(error: io::Error) -> JsErrorBox {
    JsErrorBox::coded(io_error_to_uv(&error), &error)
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
    events: mpsc::UnboundedSender<SessionEvent>,
    incoming: mpsc::UnboundedReceiver<SessionEvent>,
    inject: mpsc::UnboundedSender<Vec<u8>>,
) -> (Session, mpsc::UnboundedReceiver<SessionCommand>) {
    let (control, commands) = mpsc::unbounded_channel();
    (
        Session {
            send: Mutex::new(send),
            streams: Mutex::new(FxHashMap::default()),
            driver: Mutex::new(None),
            events,
            incoming: tokio::sync::Mutex::new(incoming),
            info,
            ping: tokio::sync::Mutex::new(ping),
            control,
            inject: Mutex::new(Some(inject)),
        },
        commands,
    )
}
