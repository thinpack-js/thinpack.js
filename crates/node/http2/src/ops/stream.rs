use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use bytes::Bytes;
use h2::{Reason, RecvStream};
use thinpack_ops::{JsErrorBox, OpState, op2};
use tokio::sync::mpsc;

use crate::events::{Headers, SessionEvent, SessionInfo, StreamEvent, header_entries};

use super::headers::{response_from_headers, trailers_from_headers};
use super::transport::{MAX_GOAWAY_OPAQUE_LEN, goaway_frame};
use super::{
    Http2State, Outbound, SessionCommand, closed_error, http2_error, invalid, invalid_session,
    session_of, stream_of,
};

pub(super) async fn read_body(mut body: RecvStream, events: mpsc::UnboundedSender<StreamEvent>) {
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
pub(super) async fn op_http2_write(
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
pub(super) async fn op_http2_respond(
    state: Rc<RefCell<OpState>>,
    stream_id: u32,
    #[serde] headers: Headers,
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
pub(super) async fn op_http2_send_trailers(
    state: Rc<RefCell<OpState>>,
    stream_id: u32,
    #[serde] headers: Headers,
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
#[serde]
pub(super) async fn op_http2_next_event(
    state: Rc<RefCell<OpState>>,
    stream_id: u32,
) -> Result<Option<StreamEvent>, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let stream = stream_of(&state, stream_id)?;
    let mut incoming = stream.incoming.lock().await;
    Ok(incoming.recv().await)
}

#[op2]
pub(super) async fn op_http2_reset_stream(
    state: Rc<RefCell<OpState>>,
    stream_id: u32,
    reason: u32,
) {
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
pub(super) fn op_http2_close_session(state: &OpState, session_id: u32) {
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
#[serde]
pub(super) fn op_http2_session_info(
    state: &OpState,
    session_id: u32,
) -> Result<Option<SessionInfo>, JsErrorBox> {
    let state = state.borrow::<Arc<Http2State>>();
    Ok(session_of(state, session_id)?.info.clone())
}

#[op2(fast)]
pub(super) fn op_http2_goaway(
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
        let frame = goaway_frame(last_stream_id, code, opaque).ok_or_else(|| {
            JsErrorBox::coded(
                "ERR_OUT_OF_RANGE",
                format!(
                    "GOAWAY opaque data length ({}) exceeds maximum frame payload ({MAX_GOAWAY_OPAQUE_LEN} bytes)",
                    opaque.len()
                ),
            )
        })?;
        let inject = session
            .inject
            .lock()
            .expect("http2 inject")
            .clone()
            .ok_or_else(invalid_session)?;
        inject.send(frame).map_err(|_| invalid_session())?;
        return Ok(());
    }
    session
        .control
        .send(SessionCommand::GoAway(Reason::from(code)))
        .map_err(|_| invalid_session())
}

#[op2(async(lazy), fast)]
#[serde]
pub(super) async fn op_http2_session_event(
    state: Rc<RefCell<OpState>>,
    session_id: u32,
) -> Result<Option<SessionEvent>, JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let session = session_of(&state, session_id)?;
    let mut incoming = session.incoming.lock().await;
    Ok(incoming.recv().await)
}

#[op2(async(lazy), fast)]
pub(super) async fn op_http2_ping(
    state: Rc<RefCell<OpState>>,
    session_id: u32,
) -> Result<(), JsErrorBox> {
    let state = Arc::clone(state.borrow().borrow::<Arc<Http2State>>());
    let session = session_of(&state, session_id)?;
    let mut ping = session.ping.lock().await;
    let ping = ping
        .as_mut()
        .ok_or_else(|| JsErrorBox::coded("ERR_HTTP2_PING_CANCEL", "connection closed"))?;
    ping.ping(h2::Ping::opaque()).await.map_err(http2_error)?;
    Ok(())
}
