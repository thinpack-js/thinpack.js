//! `QuickJS` `#[op2]` bindings for the native Rust `fetch` client.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use thinpack_ops::{JsBuffer, JsErrorBox, OpDecl, OpState, op2};
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use crate::client::{
    CancelToken, ConnPool, RedirectMode, RequestBody, ResponseBody, SendRequest, StreamAbort,
    send_request,
};
use crate::decompress::decompress_all;

const BODY_CHANNEL_CAPACITY: usize = 8;

pub(crate) const OPS: &[OpDecl] = &[
    op_fetch_send(),
    op_fetch_body_create(),
    op_fetch_body_write(),
    op_fetch_body_finish(),
    op_fetch_body_read(),
    op_fetch_abort(),
    op_fetch_close(),
    op_fetch_decompress(),
];

struct ResponseEntry {
    body: AsyncMutex<ResponseBody>,
    cancel: Arc<CancelToken>,
}

struct PendingBodyStream {
    sender: mpsc::Sender<Vec<u8>>,
    receiver: Option<mpsc::Receiver<Vec<u8>>>,
    abort: Arc<StreamAbort>,
}

/// Per-isolate state holding pooled connections, active responses, streaming
/// request upload channels, and cooperative abort tokens.
#[derive(Default)]
pub(crate) struct FetchState {
    next_id: Cell<u32>,
    pool: Rc<RefCell<ConnPool>>,
    cancels: RefCell<FxHashMap<u32, Arc<CancelToken>>>,
    responses: RefCell<FxHashMap<u32, Rc<ResponseEntry>>>,
    body_streams: RefCell<FxHashMap<u32, PendingBodyStream>>,
}

impl FetchState {
    fn alloc_id(&self) -> u32 {
        let next = self.next_id.get().wrapping_add(1);
        let id = if next == 0 { 1 } else { next };
        self.next_id.set(id);
        id
    }

    fn cancel_token(&self, request_id: u32) -> Arc<CancelToken> {
        Arc::clone(
            self.cancels
                .borrow_mut()
                .entry(request_id)
                .or_insert_with(|| Arc::new(CancelToken::default())),
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchRequestArgs {
    request_id: u32,
    url: String,
    method: String,
    headers: Vec<(String, String)>,
    redirect: String,
    use_env_proxy: bool,
    body_stream_id: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FetchResponseHead {
    response_id: u32,
    status: u16,
    status_text: String,
    headers: Vec<(String, String)>,
    url: String,
    redirected: bool,
}

fn fetch_error_to_js(error: &crate::client::FetchError) -> JsErrorBox {
    if error.aborted {
        JsErrorBox::coded("ABORT_ERR", &error.message)
    } else {
        JsErrorBox::coded(error.code, &error.message)
    }
}

/// Creates a bounded channel for streaming a `ReadableStream` request body.
#[op2]
fn op_fetch_body_create(state: &OpState) -> u32 {
    let fetch = state.borrow::<Rc<FetchState>>();
    let id = fetch.alloc_id();
    let (sender, receiver) = mpsc::channel(BODY_CHANNEL_CAPACITY);
    fetch.body_streams.borrow_mut().insert(
        id,
        PendingBodyStream {
            sender,
            receiver: Some(receiver),
            abort: Arc::new(StreamAbort::default()),
        },
    );
    id
}

/// Writes a chunk into a streaming request body with bounded backpressure.
#[op2]
async fn op_fetch_body_write(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[buffer] chunk: JsBuffer,
) -> Result<(), JsErrorBox> {
    let entry = {
        let borrowed = state.borrow();
        let fetch = borrowed.borrow::<Rc<FetchState>>();
        fetch
            .body_streams
            .borrow()
            .get(&id)
            .map(|entry| (entry.sender.clone(), Arc::clone(&entry.abort)))
    };
    let Some((sender, abort)) = entry else {
        return Err(JsErrorBox::coded("ERR_BODY_CLOSED", "request body closed"));
    };
    if abort.is_aborted() {
        return Err(JsErrorBox::coded(
            "ERR_REQUEST_BODY_ABORTED",
            "request body aborted",
        ));
    }
    sender
        .send(chunk.as_ref().to_vec())
        .await
        .map_err(|_| JsErrorBox::coded("ERR_BODY_CLOSED", "request body closed"))
}

/// Finishes or aborts a streaming request body and releases its sender slot.
#[op2]
fn op_fetch_body_finish(state: &OpState, #[smi] id: u32, aborted: bool) {
    let fetch = state.borrow::<Rc<FetchState>>();
    if let Some(entry) = fetch.body_streams.borrow_mut().remove(&id)
        && aborted
    {
        entry.abort.abort();
    }
}

/// Sends an HTTP/HTTPS request and resolves once the final response headers arrive.
#[op2]
#[serde]
async fn op_fetch_send(
    state: Rc<RefCell<OpState>>,
    #[serde] args: FetchRequestArgs,
    #[buffer] body: Option<JsBuffer>,
) -> Result<FetchResponseHead, JsErrorBox> {
    let redirect = RedirectMode::parse(&args.redirect).map_err(|e| fetch_error_to_js(&e))?;
    let fetch = Rc::clone(state.borrow().borrow::<Rc<FetchState>>());
    let cancel = fetch.cancel_token(args.request_id);

    let request_body = if let Some(stream_id) = args.body_stream_id {
        let taken = fetch
            .body_streams
            .borrow_mut()
            .get_mut(&stream_id)
            .and_then(|entry| {
                entry
                    .receiver
                    .take()
                    .map(|rx| (rx, Arc::clone(&entry.abort)))
            });
        let Some((rx, abort)) = taken else {
            fetch.cancels.borrow_mut().remove(&args.request_id);
            return Err(JsErrorBox::coded(
                "ERR_INVALID_STATE",
                "missing streaming request body",
            ));
        };
        RequestBody::Stream { rx, abort }
    } else if let Some(buf) = body {
        let bytes = buf.as_ref();
        if bytes.is_empty() {
            RequestBody::Empty
        } else {
            RequestBody::Buffered(bytes.to_vec())
        }
    } else {
        RequestBody::Empty
    };

    let result = send_request(
        Rc::clone(&fetch.pool),
        Arc::clone(&cancel),
        SendRequest {
            url: args.url,
            method: args.method,
            headers: args.headers,
            redirect,
            use_env_proxy: args.use_env_proxy,
            body: request_body,
        },
    )
    .await;

    if let Some(stream_id) = args.body_stream_id {
        fetch.body_streams.borrow_mut().remove(&stream_id);
    }

    let response = match result {
        Ok(resp) => resp,
        Err(err) => {
            fetch.cancels.borrow_mut().remove(&args.request_id);
            return Err(fetch_error_to_js(&err));
        }
    };

    let response_id = if let Some(body) = response.body {
        let id = fetch.alloc_id();
        fetch.responses.borrow_mut().insert(
            id,
            Rc::new(ResponseEntry {
                body: AsyncMutex::new(body),
                cancel,
            }),
        );
        id
    } else {
        fetch.cancels.borrow_mut().remove(&args.request_id);
        0
    };

    Ok(FetchResponseHead {
        response_id,
        status: response.status,
        status_text: response.status_text,
        headers: response.headers,
        url: response.url,
        redirected: response.redirected,
    })
}

/// Reads the next decoded chunk from an open response body; returns `None` on EOF.
#[op2]
#[buffer]
async fn op_fetch_body_read(
    state: Rc<RefCell<OpState>>,
    #[smi] response_id: u32,
    #[smi] request_id: u32,
) -> Result<Option<Vec<u8>>, JsErrorBox> {
    let fetch = Rc::clone(state.borrow().borrow::<Rc<FetchState>>());
    let entry = fetch.responses.borrow().get(&response_id).cloned();
    let Some(entry) = entry else {
        return Ok(None);
    };

    let mut body = entry.body.lock().await;
    let result = body.read_next(&entry.cancel).await;
    drop(body);

    match result {
        Ok(Some(chunk)) => Ok(Some(chunk)),
        Ok(None) => {
            fetch.responses.borrow_mut().remove(&response_id);
            fetch.cancels.borrow_mut().remove(&request_id);
            Ok(None)
        }
        Err(err) => {
            fetch.responses.borrow_mut().remove(&response_id);
            fetch.cancels.borrow_mut().remove(&request_id);
            Err(fetch_error_to_js(&err))
        }
    }
}

/// Signals cooperative cancellation for an in-flight request or response stream.
#[op2]
fn op_fetch_abort(state: &OpState, #[smi] request_id: u32) {
    let fetch = state.borrow::<Rc<FetchState>>();
    if let Some(token) = fetch.cancels.borrow().get(&request_id) {
        token.cancel();
    }
}

/// Releases an unread or cancelled response body resource and its abort token.
#[op2]
fn op_fetch_close(state: &OpState, #[smi] response_id: u32, #[smi] request_id: u32) {
    let fetch = state.borrow::<Rc<FetchState>>();
    if response_id != 0 {
        fetch.responses.borrow_mut().remove(&response_id);
    }
    if request_id != 0 {
        fetch.cancels.borrow_mut().remove(&request_id);
    }
}

/// Decompresses a buffered payload according to a `Content-Encoding` header.
/// Used by the optional `node:http2` fallback path so compressed H2 responses
/// decode without requiring `node:zlib`.
#[op2]
#[buffer]
fn op_fetch_decompress(
    #[string] encoding: &str,
    #[buffer] input: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    decompress_all(encoding, input)
        .map_err(|err| JsErrorBox::coded("ERR_DECOMPRESS", err.to_string()))
}
