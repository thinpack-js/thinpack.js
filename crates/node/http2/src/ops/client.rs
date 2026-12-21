use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use h2::client;
use thinpack_ops::{JsErrorBox, OpState, op2};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use crate::events::{Headers, SessionEvent, StreamEvent, header_entries};

use super::headers::request_from_headers;
use super::stream::read_body;
use super::transport::H2Transport;
use super::{
    Http2State, Outbound, Stream, http2_error, insert_session, invalid_session, new_session,
    next_stream_id, session_of,
};

#[op2]
pub(super) async fn op_http2_connect(
    state: Rc<RefCell<OpState>>,
    tcp_id: u32,
) -> Result<u32, JsErrorBox> {
    let http2 = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let transport = thinpack_node_net::take_transport(&state.borrow(), tcp_id).map_err(
        |error| match error {
            thinpack_node_net::TakeStreamError::NotFound => {
                JsErrorBox::coded("EBADF", "unknown connection")
            }
            thinpack_node_net::TakeStreamError::Busy => {
                JsErrorBox::coded("EBUSY", "connection is busy")
            }
            thinpack_node_net::TakeStreamError::NotTcp => JsErrorBox::coded(
                "ERR_NOT_IMPLEMENTED",
                "HTTP/2 over a named pipe or descriptor",
            ),
        },
    )?;
    connect_session(&http2, transport).await
}

#[op2]
pub(super) async fn op_http2_connect_tls(
    state: Rc<RefCell<OpState>>,
    tls_id: u32,
) -> Result<u32, JsErrorBox> {
    let http2 = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let tls =
        thinpack_node_tls::take_connection(&state.borrow(), tls_id).map_err(
            |error| match error {
                thinpack_node_tls::TakeError::NotFound => {
                    JsErrorBox::coded("EBADF", "unknown connection")
                }
                thinpack_node_tls::TakeError::Busy => {
                    JsErrorBox::coded("EBUSY", "connection is busy")
                }
            },
        )?;
    connect_session(&http2, tls).await
}

async fn connect_session<S>(state: &Arc<Http2State>, transport: S) -> Result<u32, JsErrorBox>
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (events, incoming) = mpsc::unbounded_channel();
    let (transport, inject) = H2Transport::client(transport, events.clone());
    let (send, mut connection) = client::handshake(transport).await.map_err(http2_error)?;
    let send = send.ready().await.map_err(http2_error)?;
    let ping = connection.ping_pong();
    let (session, _commands) =
        new_session(Some(send), None, ping, events.clone(), incoming, inject);
    let id = insert_session(state, session);
    let driver = tokio::spawn(async move {
        let _ = connection.await;
        let _ = events.send(SessionEvent::Close);
    });
    *session_of(state, id)?.driver.lock().expect("http2 driver") = Some(driver);
    Ok(id)
}

#[op2]
pub(super) fn op_http2_request(
    state: &OpState,
    session_id: u32,
    #[serde] headers: Headers,
    end_stream: bool,
) -> Result<u32, JsErrorBox> {
    let state = state.borrow::<Arc<Http2State>>();
    let session = session_of(state, session_id)?;
    let request = request_from_headers(headers)?;
    let stream_id = next_stream_id();
    let mut send = session.send.lock().expect("http2 send");
    let send = send.as_mut().ok_or_else(invalid_session)?;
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
        .insert(stream_id, Arc::clone(&stream));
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
