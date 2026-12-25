//! Pooled async HTTP/1.1 + TLS client powering native `fetch`.
//!
//! Responsibilities:
//! - Keep-alive connection pooling keyed by `(scheme, host, port, proxy)` with
//!   bounded idle capacity and lazy expiry eviction (zero background timers).
//! - Optional env proxy routing (`HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`) when
//!   enabled via `NODE_USE_ENV_PROXY=1` or `--use-env-proxy`.
//! - Strict CRLF HTTP/1.x response head parsing via `httparse`, skipping `1xx`
//!   informational heads and defending against response splitting / `TE`+`CL`
//!   smuggling.
//! - Streaming request upload (`Transfer-Encoding: chunked` over bounded mpsc)
//!   and streaming response body reads (`Content-Length`, chunked, or EOF) with
//!   automatic `gzip`/`deflate`/`br` decoding.
//! - WHATWG redirect loop (`follow` / `manual` / `error`, max 20 redirects,
//!   method/body/header rewriting and cross-origin credential stripping).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use rustc_hash::FxHashMap;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tokio_rustls::client::TlsStream;
use url::Url;

use crate::decompress::DecoderChain;
use crate::tls::{self, TlsError};

const MAX_HEAD_BYTES: usize = 64 * 1024;
const MAX_HEADERS: usize = 1024;
const MAX_TRAILER_BYTES: usize = 64 * 1024;
const READ_CHUNK_SIZE: usize = 16 * 1024;
const MAX_REDIRECTS: usize = 20;
const MAX_REDIRECT_DRAIN_BYTES: usize = 64 * 1024;
const MAX_IDLE_PER_KEY: usize = 6;
const MAX_TOTAL_IDLE: usize = 32;
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Error returned by the native HTTP client with a stable diagnostic code.
#[derive(Debug)]
pub(crate) struct FetchError {
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) aborted: bool,
}

impl FetchError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            aborted: false,
        }
    }

    pub(crate) fn aborted() -> Self {
        Self {
            code: "ABORT_ERR",
            message: "This operation was aborted".to_owned(),
            aborted: true,
        }
    }

    pub(crate) fn io(error: &io::Error) -> Self {
        let code = match error.kind() {
            io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
            io::ErrorKind::ConnectionReset => "ECONNRESET",
            io::ErrorKind::ConnectionAborted => "ECONNABORTED",
            io::ErrorKind::BrokenPipe => "EPIPE",
            io::ErrorKind::TimedOut => "ETIMEDOUT",
            io::ErrorKind::AddrInUse => "EADDRINUSE",
            io::ErrorKind::AddrNotAvailable => "EADDRNOTAVAIL",
            io::ErrorKind::UnexpectedEof => "EOF",
            io::ErrorKind::NotConnected => "ENOTCONN",
            io::ErrorKind::PermissionDenied => "EACCES",
            io::ErrorKind::HostUnreachable => "EHOSTUNREACH",
            io::ErrorKind::NetworkUnreachable => "ENETUNREACH",
            _ => "EIO",
        };
        Self::new(code, error.to_string())
    }

    fn tls(error: TlsError) -> Self {
        if let Some(io_err) = error.io_error {
            Self::io(&io_err)
        } else {
            Self::new(error.code, error.message)
        }
    }
}

/// Cooperative cancellation token shared between `op_fetch_abort`, in-flight
/// requests, and streaming response readers.
#[derive(Debug, Default)]
pub(crate) struct CancelToken {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancelToken {
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub(crate) async fn run<F, T>(&self, fut: F) -> Result<T, FetchError>
    where
        F: std::future::Future<Output = Result<T, FetchError>>,
    {
        if self.is_cancelled() {
            return Err(FetchError::aborted());
        }
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return Err(FetchError::aborted());
        }
        tokio::select! {
            biased;
            () = &mut notified => Err(FetchError::aborted()),
            result = fut => result,
        }
    }
}

/// Out-of-band abort signal for a streaming request body so stream errors are
/// never dropped even when the bounded chunk channel is full.
#[derive(Debug, Default)]
pub(crate) struct StreamAbort {
    aborted: AtomicBool,
    notify: Notify,
}

impl StreamAbort {
    pub(crate) fn abort(&self) {
        self.aborted.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    pub(crate) fn is_aborted(&self) -> bool {
        self.aborted.load(Ordering::Acquire)
    }

    async fn run_write<F>(&self, fut: F) -> Result<(), FetchError>
    where
        F: std::future::Future<Output = Result<(), FetchError>>,
    {
        if self.is_aborted() {
            return Err(FetchError::new(
                "ERR_REQUEST_BODY_ABORTED",
                "request body stream aborted",
            ));
        }
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_aborted() {
            return Err(FetchError::new(
                "ERR_REQUEST_BODY_ABORTED",
                "request body stream aborted",
            ));
        }
        tokio::select! {
            biased;
            () = &mut notified => Err(FetchError::new(
                "ERR_REQUEST_BODY_ABORTED",
                "request body stream aborted",
            )),
            res = fut => res,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RedirectMode {
    Follow,
    Manual,
    Error,
}

impl RedirectMode {
    pub(crate) fn parse(mode: &str) -> Result<Self, FetchError> {
        match mode {
            "follow" => Ok(Self::Follow),
            "manual" => Ok(Self::Manual),
            "error" => Ok(Self::Error),
            other => Err(FetchError::new(
                "ERR_INVALID_ARG_VALUE",
                format!("unsupported redirect mode: {other}"),
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
enum Scheme {
    Http,
    Https,
}

impl Scheme {
    fn from_url(url: &Url) -> Result<Self, FetchError> {
        match url.scheme() {
            "http" => Ok(Self::Http),
            "https" => Ok(Self::Https),
            other => Err(FetchError::new(
                "ERR_UNSUPPORTED_SCHEME",
                format!("unsupported URL scheme: {other}"),
            )),
        }
    }

    const fn default_port(self) -> u16 {
        match self {
            Self::Http => 80,
            Self::Https => 443,
        }
    }
}

#[derive(Clone, Debug, Hash, PartialEq, Eq)]
struct PoolKey {
    scheme: Scheme,
    host: String,
    port: u16,
    proxy: Option<String>,
}

enum Transport {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for Transport {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Transport {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

struct IdleConn {
    transport: Transport,
    idle_since: Instant,
}

/// Bounded keep-alive pool for HTTP/1.1 connections.
#[derive(Default)]
pub(crate) struct ConnPool {
    entries: FxHashMap<PoolKey, VecDeque<IdleConn>>,
    total: usize,
}

impl ConnPool {
    fn evict_expired(&mut self, now: Instant) {
        self.entries.retain(|_, list| {
            let before = list.len();
            list.retain(|entry| now.saturating_duration_since(entry.idle_since) < IDLE_TIMEOUT);
            self.total -= before - list.len();
            !list.is_empty()
        });
    }

    fn take(&mut self, key: &PoolKey) -> Option<Transport> {
        let now = Instant::now();
        self.evict_expired(now);
        let list = self.entries.get_mut(key)?;
        // LIFO keeps the warmest connection active.
        let conn = list.pop_back()?;
        self.total -= 1;
        if list.is_empty() {
            self.entries.remove(key);
        }
        Some(conn.transport)
    }

    fn put(&mut self, key: PoolKey, transport: Transport) {
        let now = Instant::now();
        self.evict_expired(now);

        if self.total >= MAX_TOTAL_IDLE {
            // Drop the oldest idle connection across all buckets.
            let oldest_key = self
                .entries
                .iter()
                .filter_map(|(k, list)| list.front().map(|c| (k, c.idle_since)))
                .min_by_key(|(_, ts)| *ts)
                .map(|(k, _)| k.clone());
            if let Some(evict_key) = oldest_key
                && let Some(list) = self.entries.get_mut(&evict_key)
                && list.pop_front().is_some()
            {
                self.total -= 1;
                if list.is_empty() {
                    self.entries.remove(&evict_key);
                }
            }
        }

        let list = self.entries.entry(key).or_default();
        if list.len() >= MAX_IDLE_PER_KEY && list.pop_front().is_some() {
            self.total -= 1;
        }
        list.push_back(IdleConn {
            transport,
            idle_since: now,
        });
        self.total += 1;
    }
}

/// Request body source passed to [`send_request`].
pub(crate) enum RequestBody {
    Empty,
    Buffered(Vec<u8>),
    Stream {
        rx: mpsc::Receiver<Vec<u8>>,
        abort: Arc<StreamAbort>,
    },
}

/// Parameters for a single `fetch()` call.
pub(crate) struct SendRequest {
    pub(crate) url: String,
    pub(crate) method: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) redirect: RedirectMode,
    pub(crate) use_env_proxy: bool,
    pub(crate) body: RequestBody,
}

/// Parsed response head returned to JS plus optional streaming body reader.
pub(crate) struct SendResponse {
    pub(crate) status: u16,
    pub(crate) status_text: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) url: String,
    pub(crate) redirected: bool,
    pub(crate) body: Option<ResponseBody>,
}

/// Incremental HTTP/1.1 response body reader with optional decompression and
/// automatic keep-alive pool return on clean EOF.
pub(crate) struct ResponseBody {
    transport: Option<Transport>,
    pool_key: PoolKey,
    keep_alive: bool,
    pool: Rc<RefCell<ConnPool>>,
    buf: Vec<u8>,
    pos: usize,
    framing: BodyFraming,
    decoder: Option<DecoderChain>,
    finished: bool,
}

#[derive(Debug)]
enum BodyFraming {
    Empty,
    ContentLength(u64),
    Chunked(ChunkedState),
    CloseDelimited,
}

#[derive(Clone, Copy, Debug)]
enum ChunkedState {
    SizeLine,
    Data(u64),
    DataCrlf,
    Trailers(usize),
    Done,
}

impl ResponseBody {
    fn maybe_return_to_pool(&mut self) {
        if self.keep_alive
            && self.pos == self.buf.len()
            && let Some(transport) = self.transport.take()
        {
            self.pool.borrow_mut().put(self.pool_key.clone(), transport);
        } else {
            self.transport = None;
        }
    }

    /// Reads the next decoded chunk, or `Ok(None)` when the body reaches EOF.
    pub(crate) async fn read_next(
        &mut self,
        cancel: &CancelToken,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        if self.finished {
            return Ok(None);
        }
        loop {
            match self.read_wire_chunk(cancel).await? {
                Some(wire) if wire.is_empty() => {}
                Some(wire) => {
                    if let Some(decoder) = self.decoder.as_mut() {
                        let out = decoder
                            .push(&wire)
                            .map_err(|err| FetchError::new("ERR_DECOMPRESS", err.to_string()))?;
                        if !out.is_empty() {
                            return Ok(Some(out));
                        }
                    } else {
                        return Ok(Some(wire));
                    }
                }
                None => {
                    self.finished = true;
                    self.maybe_return_to_pool();
                    if let Some(decoder) = self.decoder.take() {
                        let tail = decoder
                            .finish()
                            .map_err(|err| FetchError::new("ERR_DECOMPRESS", err.to_string()))?;
                        if !tail.is_empty() {
                            return Ok(Some(tail));
                        }
                    }
                    return Ok(None);
                }
            }
        }
    }

    async fn fill_buf(&mut self, cancel: &CancelToken) -> Result<usize, FetchError> {
        if self.pos > 0 {
            if self.pos == self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            } else if self.pos >= READ_CHUNK_SIZE {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
        }
        let Some(transport) = self.transport.as_mut() else {
            return Ok(0);
        };
        let mut tmp = vec![0u8; READ_CHUNK_SIZE];
        let n = cancel
            .run(async {
                transport
                    .read(&mut tmp)
                    .await
                    .map_err(|e| FetchError::io(&e))
            })
            .await?;
        if n > 0 {
            self.buf.extend_from_slice(&tmp[..n]);
        }
        Ok(n)
    }

    async fn read_wire_chunk(
        &mut self,
        cancel: &CancelToken,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        match self.framing {
            BodyFraming::Empty => Ok(None),
            BodyFraming::ContentLength(remaining) => {
                if remaining == 0 {
                    return Ok(None);
                }
                if self.pos == self.buf.len() {
                    let n = self.fill_buf(cancel).await?;
                    if n == 0 {
                        self.keep_alive = false;
                        return Err(FetchError::new(
                            "ERR_HTTP_PREMATURE_CLOSE",
                            "unexpected EOF while reading response body",
                        ));
                    }
                }
                let avail = self.buf.len() - self.pos;
                #[expect(clippy::cast_possible_truncation, reason = "clamped to avail: usize")]
                let take = (avail as u64).min(remaining) as usize;
                let chunk = self.buf[self.pos..self.pos + take].to_vec();
                self.pos += take;
                self.framing = BodyFraming::ContentLength(remaining - take as u64);
                Ok(Some(chunk))
            }
            BodyFraming::CloseDelimited => {
                if self.pos < self.buf.len() {
                    let chunk = self.buf[self.pos..].to_vec();
                    self.buf.clear();
                    self.pos = 0;
                    return Ok(Some(chunk));
                }
                let n = self.fill_buf(cancel).await?;
                if n == 0 {
                    return Ok(None);
                }
                let chunk = self.buf[self.pos..].to_vec();
                self.buf.clear();
                self.pos = 0;
                Ok(Some(chunk))
            }
            BodyFraming::Chunked(_) => self.read_chunked_piece(cancel).await,
        }
    }

    async fn read_chunked_piece(
        &mut self,
        cancel: &CancelToken,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        loop {
            let BodyFraming::Chunked(state) = self.framing else {
                return Ok(None);
            };
            match state {
                ChunkedState::Done => return Ok(None),
                ChunkedState::SizeLine => self.step_chunk_size(cancel).await?,
                ChunkedState::Data(remaining) => {
                    if let Some(chunk) = self.step_chunk_data(remaining, cancel).await? {
                        return Ok(Some(chunk));
                    }
                }
                ChunkedState::DataCrlf => self.step_chunk_crlf(cancel).await?,
                ChunkedState::Trailers(seen_bytes) => {
                    if self.step_chunk_trailers(seen_bytes, cancel).await? {
                        return Ok(None);
                    }
                }
            }
        }
    }

    async fn step_chunk_size(&mut self, cancel: &CancelToken) -> Result<(), FetchError> {
        if let Some(crlf_rel) = find_crlf(&self.buf[self.pos..]) {
            let size = parse_chunk_size(&self.buf[self.pos..self.pos + crlf_rel])?;
            self.pos += crlf_rel + 2;
            self.framing = BodyFraming::Chunked(if size == 0 {
                ChunkedState::Trailers(0)
            } else {
                ChunkedState::Data(size)
            });
            return Ok(());
        }
        if self.buf.len() - self.pos > MAX_HEAD_BYTES {
            return Err(FetchError::new(
                "ERR_HTTP_PARSE",
                "chunk size line exceeds limit",
            ));
        }
        if self.fill_buf(cancel).await? == 0 {
            self.keep_alive = false;
            return Err(FetchError::new(
                "ERR_HTTP_PREMATURE_CLOSE",
                "unexpected EOF in chunk size",
            ));
        }
        Ok(())
    }

    async fn step_chunk_data(
        &mut self,
        remaining: u64,
        cancel: &CancelToken,
    ) -> Result<Option<Vec<u8>>, FetchError> {
        if remaining == 0 {
            self.framing = BodyFraming::Chunked(ChunkedState::DataCrlf);
            return Ok(None);
        }
        if self.pos < self.buf.len() {
            let avail = self.buf.len() - self.pos;
            #[expect(clippy::cast_possible_truncation, reason = "clamped to avail: usize")]
            let take = (avail as u64).min(remaining) as usize;
            let chunk = self.buf[self.pos..self.pos + take].to_vec();
            self.pos += take;
            let next_rem = remaining - take as u64;
            self.framing = BodyFraming::Chunked(if next_rem == 0 {
                ChunkedState::DataCrlf
            } else {
                ChunkedState::Data(next_rem)
            });
            return Ok(Some(chunk));
        }
        if self.fill_buf(cancel).await? == 0 {
            self.keep_alive = false;
            return Err(FetchError::new(
                "ERR_HTTP_PREMATURE_CLOSE",
                "unexpected EOF in chunk payload",
            ));
        }
        Ok(None)
    }

    async fn step_chunk_crlf(&mut self, cancel: &CancelToken) -> Result<(), FetchError> {
        if self.buf.len() - self.pos >= 2 {
            if self.buf[self.pos] != b'\r' || self.buf[self.pos + 1] != b'\n' {
                self.keep_alive = false;
                return Err(FetchError::new(
                    "ERR_HTTP_PARSE",
                    "expected CRLF after chunk payload",
                ));
            }
            self.pos += 2;
            self.framing = BodyFraming::Chunked(ChunkedState::SizeLine);
            return Ok(());
        }
        if self.fill_buf(cancel).await? == 0 {
            self.keep_alive = false;
            return Err(FetchError::new(
                "ERR_HTTP_PREMATURE_CLOSE",
                "unexpected EOF after chunk payload",
            ));
        }
        Ok(())
    }

    async fn step_chunk_trailers(
        &mut self,
        seen_bytes: usize,
        cancel: &CancelToken,
    ) -> Result<bool, FetchError> {
        if let Some(crlf_rel) = find_crlf(&self.buf[self.pos..]) {
            if crlf_rel > 0 && self.buf[self.pos..self.pos + crlf_rel].contains(&b'\n') {
                self.keep_alive = false;
                return Err(FetchError::new(
                    "ERR_HTTP_PARSE",
                    "bare LF in chunk trailer",
                ));
            }
            self.pos += crlf_rel + 2;
            if crlf_rel == 0 {
                self.framing = BodyFraming::Chunked(ChunkedState::Done);
                return Ok(true);
            }
            let next_seen = seen_bytes + crlf_rel + 2;
            if next_seen > MAX_TRAILER_BYTES {
                self.keep_alive = false;
                return Err(FetchError::new(
                    "ERR_HTTP_PARSE",
                    "chunk trailers exceed limit",
                ));
            }
            self.framing = BodyFraming::Chunked(ChunkedState::Trailers(next_seen));
            return Ok(false);
        }
        if self.buf.len() - self.pos + seen_bytes > MAX_TRAILER_BYTES {
            self.keep_alive = false;
            return Err(FetchError::new(
                "ERR_HTTP_PARSE",
                "chunk trailers exceed limit",
            ));
        }
        if self.fill_buf(cancel).await? == 0 {
            self.keep_alive = false;
            return Err(FetchError::new(
                "ERR_HTTP_PREMATURE_CLOSE",
                "unexpected EOF in chunk trailers",
            ));
        }
        Ok(false)
    }

    async fn drain_for_redirect(&mut self, cancel: &CancelToken) {
        if !self.keep_alive {
            self.transport = None;
            return;
        }
        let mut drained = 0usize;
        while drained <= MAX_REDIRECT_DRAIN_BYTES {
            match self.read_wire_chunk(cancel).await {
                Ok(Some(chunk)) => drained += chunk.len(),
                Ok(None) => {
                    self.finished = true;
                    self.maybe_return_to_pool();
                    return;
                }
                Err(_) => break,
            }
        }
        self.transport = None;
    }
}

/// Executes an HTTP/HTTPS request with redirect handling, pooling, and
/// cancellation.
pub(crate) async fn send_request(
    pool: Rc<RefCell<ConnPool>>,
    cancel: Arc<CancelToken>,
    mut req: SendRequest,
) -> Result<SendResponse, FetchError> {
    validate_method(&req.method)?;
    for (name, value) in &req.headers {
        validate_header(name, value)?;
    }

    let mut current_url =
        Url::parse(&req.url).map_err(|err| FetchError::new("ERR_INVALID_URL", err.to_string()))?;
    let mut redirect_count = 0usize;
    let mut body_was_stream = matches!(req.body, RequestBody::Stream { .. });

    loop {
        if cancel.is_cancelled() {
            return Err(FetchError::aborted());
        }

        let response = send_once(
            Rc::clone(&pool),
            Arc::clone(&cancel),
            &current_url,
            &req.method,
            &req.headers,
            req.use_env_proxy,
            &mut req.body,
        )
        .await?;

        if is_redirect_status(response.status) {
            let location = response
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.as_str());

            match req.redirect {
                RedirectMode::Manual => {
                    return Ok(SendResponse {
                        url: current_url.to_string(),
                        redirected: redirect_count > 0,
                        ..response
                    });
                }
                RedirectMode::Error => {
                    return Err(FetchError::new("ERR_FETCH_REDIRECT", "unexpected redirect"));
                }
                RedirectMode::Follow => {
                    let Some(location_raw) = location else {
                        return Ok(SendResponse {
                            url: current_url.to_string(),
                            redirected: redirect_count > 0,
                            ..response
                        });
                    };

                    if redirect_count >= MAX_REDIRECTS {
                        return Err(FetchError::new(
                            "ERR_FETCH_REDIRECT",
                            "redirect count exceeded",
                        ));
                    }

                    let next_url = resolve_redirect_url(&current_url, location_raw)?;

                    if let Some(mut body) = response.body {
                        body.drain_for_redirect(&cancel).await;
                    }

                    let rewrite_to_get = response.status == 303
                        || ((response.status == 301 || response.status == 302)
                            && req.method.eq_ignore_ascii_case("POST"));

                    if rewrite_to_get {
                        if !req.method.eq_ignore_ascii_case("HEAD") {
                            "GET".clone_into(&mut req.method);
                        }
                        req.body = RequestBody::Empty;
                        body_was_stream = false;
                        strip_body_headers(&mut req.headers);
                    } else if body_was_stream {
                        return Err(FetchError::new(
                            "ERR_FETCH_REDIRECT",
                            "cannot follow 307/308 redirect with a streaming request body",
                        ));
                    }

                    if !same_origin(&current_url, &next_url) {
                        strip_cross_origin_headers(&mut req.headers);
                    }

                    current_url = next_url;
                    redirect_count += 1;
                    continue;
                }
            }
        }

        return Ok(SendResponse {
            url: current_url.to_string(),
            redirected: redirect_count > 0,
            ..response
        });
    }
}

fn resolve_redirect_url(current: &Url, location: &str) -> Result<Url, FetchError> {
    let mut next = current.join(location).map_err(|err| {
        FetchError::new("ERR_FETCH_REDIRECT", format!("invalid redirect URL: {err}"))
    })?;
    if next.fragment().is_none()
        && let Some(frag) = current.fragment()
    {
        next.set_fragment(Some(frag));
    }
    let _ = Scheme::from_url(&next)?;
    Ok(next)
}

async fn send_once(
    pool: Rc<RefCell<ConnPool>>,
    cancel: Arc<CancelToken>,
    url: &Url,
    method: &str,
    headers: &[(String, String)],
    use_env_proxy: bool,
    body: &mut RequestBody,
) -> Result<SendResponse, FetchError> {
    let scheme = Scheme::from_url(url)?;
    let host = url
        .host_str()
        .ok_or_else(|| FetchError::new("ERR_INVALID_URL", "URL has no host"))?
        .to_owned();
    let port = url.port().unwrap_or_else(|| scheme.default_port());
    let proxy = if use_env_proxy {
        resolve_env_proxy(scheme, &host, port)?
    } else {
        None
    };

    let pool_key = PoolKey {
        scheme,
        host: host.clone(),
        port,
        proxy: proxy.as_ref().map(|p| p.key.clone()),
    };

    let replayable = !matches!(body, RequestBody::Stream { .. });
    let mut attempt = 0u8;

    loop {
        let from_pool = if attempt == 0 {
            pool.borrow_mut().take(&pool_key)
        } else {
            None
        };
        let reused = from_pool.is_some();
        let transport = match from_pool {
            Some(conn) => conn,
            None => connect_fresh(scheme, &host, port, proxy.as_ref(), &cancel).await?,
        };

        let result = exchange_http1(
            Rc::clone(&pool),
            &pool_key,
            transport,
            url,
            scheme,
            &host,
            port,
            proxy.as_ref(),
            method,
            headers,
            body,
            &cancel,
        )
        .await;

        match result {
            Ok(response) => return Ok(response),
            Err(ExchangeError::StaleConnection(err)) if reused && replayable && attempt == 0 => {
                attempt += 1;
                let _ = err;
            }
            Err(ExchangeError::StaleConnection(err) | ExchangeError::Fatal(err)) => {
                return Err(err);
            }
        }
    }
}

enum ExchangeError {
    StaleConnection(FetchError),
    Fatal(FetchError),
}

#[expect(
    clippy::too_many_arguments,
    reason = "single internal wire-exchange helper keeping all HTTP/1.1 framing in one place"
)]
async fn exchange_http1(
    pool: Rc<RefCell<ConnPool>>,
    pool_key: &PoolKey,
    transport: Transport,
    url: &Url,
    scheme: Scheme,
    host: &str,
    port: u16,
    proxy: Option<&ProxyConfig>,
    method: &str,
    headers: &[(String, String)],
    body: &mut RequestBody,
    cancel: &CancelToken,
) -> Result<SendResponse, ExchangeError> {
    let caller_set_accept_encoding = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("accept-encoding"));
    let has_content_length = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-length"));
    let use_http_proxy = scheme == Scheme::Http && proxy.is_some();

    let head_bytes = build_request_head(
        url,
        scheme,
        host,
        port,
        proxy.filter(|_| use_http_proxy),
        method,
        headers,
        body,
        caller_set_accept_encoding,
        has_content_length,
    );

    let (transport, buf, parsed, write_ok) = if matches!(body, RequestBody::Stream { .. }) {
        let RequestBody::Stream { rx, abort } = std::mem::replace(body, RequestBody::Empty) else {
            unreachable!()
        };
        exchange_streaming_http1(
            transport,
            &head_bytes,
            rx,
            &abort,
            !has_content_length,
            cancel,
        )
        .await?
    } else {
        let (t, b, p) = exchange_buffered_http1(transport, &head_bytes, body, cancel).await?;
        (t, b, p, true)
    };

    let (framing, mut keep_alive) =
        determine_framing(method, parsed.status, parsed.minor_version, &parsed.headers)
            .map_err(ExchangeError::Fatal)?;
    if !write_ok {
        keep_alive = false;
    }

    let auto_decompress = !caller_set_accept_encoding && !matches!(framing, BodyFraming::Empty);
    let decoder = if auto_decompress {
        DecoderChain::from_headers(
            parsed
                .headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case("content-encoding"))
                .map(|(_, v)| v.as_str()),
        )
    } else {
        None
    };

    let body = if matches!(framing, BodyFraming::Empty) {
        if keep_alive && parsed.body_offset == buf.len() {
            pool.borrow_mut().put(pool_key.clone(), transport);
        }
        None
    } else {
        Some(ResponseBody {
            transport: Some(transport),
            pool_key: pool_key.clone(),
            keep_alive,
            pool,
            buf,
            pos: parsed.body_offset,
            framing,
            decoder,
            finished: false,
        })
    };

    Ok(SendResponse {
        status: parsed.status,
        status_text: parsed.status_text,
        headers: parsed.headers,
        url: String::new(),
        redirected: false,
        body,
    })
}

async fn exchange_streaming_http1(
    transport: Transport,
    head_bytes: &[u8],
    mut rx: mpsc::Receiver<Vec<u8>>,
    stream_abort: &StreamAbort,
    send_chunked: bool,
    cancel: &CancelToken,
) -> Result<(Transport, Vec<u8>, ParsedHead, bool), ExchangeError> {
    let (mut reader, mut writer) = tokio::io::split(transport);

    let (buf, parsed, write_ok) = {
        let write_body = async {
            writer
                .write_all(head_bytes)
                .await
                .map_err(|e| FetchError::io(&e))?;
            while let Some(data) = rx.recv().await {
                if stream_abort.is_aborted() {
                    return Err(FetchError::new(
                        "ERR_REQUEST_BODY_ABORTED",
                        "request body stream aborted",
                    ));
                }
                if data.is_empty() {
                    continue;
                }
                if send_chunked {
                    let prefix = format!("{:x}\r\n", data.len());
                    writer
                        .write_all(prefix.as_bytes())
                        .await
                        .map_err(|e| FetchError::io(&e))?;
                    writer
                        .write_all(&data)
                        .await
                        .map_err(|e| FetchError::io(&e))?;
                    writer
                        .write_all(b"\r\n")
                        .await
                        .map_err(|e| FetchError::io(&e))?;
                } else {
                    writer
                        .write_all(&data)
                        .await
                        .map_err(|e| FetchError::io(&e))?;
                }
            }
            if stream_abort.is_aborted() {
                return Err(FetchError::new(
                    "ERR_REQUEST_BODY_ABORTED",
                    "request body stream aborted",
                ));
            }
            if send_chunked {
                writer
                    .write_all(b"0\r\n\r\n")
                    .await
                    .map_err(|e| FetchError::io(&e))?;
            }
            writer.flush().await.map_err(|e| FetchError::io(&e))?;
            Ok::<(), FetchError>(())
        };

        let write_fut = cancel.run(stream_abort.run_write(write_body));
        let read_fut = read_response_head(&mut reader, cancel);
        tokio::pin!(write_fut);
        tokio::pin!(read_fut);

        tokio::select! {
            biased;
            write_res = &mut write_fut => match write_res {
                Ok(()) => {
                    let (buf, parsed) = read_fut.as_mut().await.map_err(ExchangeError::Fatal)?;
                    (buf, parsed, true)
                }
                Err(err) if err.aborted || err.code == "ERR_REQUEST_BODY_ABORTED" => {
                    return Err(ExchangeError::Fatal(err));
                }
                Err(write_err) => {
                    // Server may have sent an early error response (e.g. 413/401) and closed.
                    match read_fut.as_mut().await {
                        Ok((buf, parsed)) => (buf, parsed, false),
                        Err(_) => return Err(ExchangeError::Fatal(write_err)),
                    }
                }
            },
            read_res = &mut read_fut => {
                let (buf, parsed) = read_res.map_err(ExchangeError::Fatal)?;
                if stream_abort.is_aborted() {
                    return Err(ExchangeError::Fatal(FetchError::new(
                        "ERR_REQUEST_BODY_ABORTED",
                        "request body stream aborted",
                    )));
                }
                (buf, parsed, false)
            }
        }
    };

    Ok((reader.unsplit(writer), buf, parsed, write_ok))
}

async fn exchange_buffered_http1(
    mut transport: Transport,
    head_bytes: &[u8],
    body: &RequestBody,
    cancel: &CancelToken,
) -> Result<(Transport, Vec<u8>, ParsedHead), ExchangeError> {
    let write_res = cancel
        .run(async {
            match body {
                RequestBody::Buffered(bytes) if !bytes.is_empty() => {
                    if head_bytes.len() + bytes.len() <= 32 * 1024 {
                        let mut combined = Vec::with_capacity(head_bytes.len() + bytes.len());
                        combined.extend_from_slice(head_bytes);
                        combined.extend_from_slice(bytes);
                        transport
                            .write_all(&combined)
                            .await
                            .map_err(|e| FetchError::io(&e))?;
                    } else {
                        transport
                            .write_all(head_bytes)
                            .await
                            .map_err(|e| FetchError::io(&e))?;
                        transport
                            .write_all(bytes)
                            .await
                            .map_err(|e| FetchError::io(&e))?;
                    }
                }
                _ => {
                    transport
                        .write_all(head_bytes)
                        .await
                        .map_err(|e| FetchError::io(&e))?;
                }
            }
            transport.flush().await.map_err(|e| FetchError::io(&e))
        })
        .await;

    if let Err(err) = write_res {
        return Err(if is_stale_error(&err) {
            ExchangeError::StaleConnection(err)
        } else {
            ExchangeError::Fatal(err)
        });
    }

    let (buf, parsed) = match read_response_head(&mut transport, cancel).await {
        Ok(pair) => pair,
        Err(err) => {
            return Err(if is_stale_error(&err) {
                ExchangeError::StaleConnection(err)
            } else {
                ExchangeError::Fatal(err)
            });
        }
    };
    Ok((transport, buf, parsed))
}

fn is_stale_error(err: &FetchError) -> bool {
    matches!(
        err.code,
        "ECONNRESET" | "ECONNABORTED" | "EPIPE" | "EOF" | "ERR_HTTP_EMPTY_RESPONSE"
    )
}

struct ParsedHead {
    status: u16,
    status_text: String,
    minor_version: u8,
    headers: Vec<(String, String)>,
    body_offset: usize,
}

async fn read_response_head<R: AsyncRead + Unpin>(
    reader: &mut R,
    cancel: &CancelToken,
) -> Result<(Vec<u8>, ParsedHead), FetchError> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = vec![0u8; 4096];

    loop {
        if let Some((head, consumed)) = try_parse_head(&buf)? {
            // Skip 1xx informational responses (except 101 Switching Protocols).
            if (100..200).contains(&head.status) && head.status != 101 {
                buf.drain(..consumed);
                continue;
            }
            return Ok((buf, head));
        }

        if buf.len() >= MAX_HEAD_BYTES {
            return Err(FetchError::new(
                "ERR_HTTP_HEADER_OVERFLOW",
                "response header section exceeds 64 KiB limit",
            ));
        }

        let n = cancel
            .run(async { reader.read(&mut tmp).await.map_err(|e| FetchError::io(&e)) })
            .await?;
        if n == 0 {
            if buf.is_empty() {
                return Err(FetchError::new(
                    "ERR_HTTP_EMPTY_RESPONSE",
                    "socket closed before response headers",
                ));
            }
            return Err(FetchError::new(
                "ERR_HTTP_PREMATURE_CLOSE",
                "unexpected EOF while reading response headers",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn try_parse_head(buf: &[u8]) -> Result<Option<(ParsedHead, usize)>, FetchError> {
    if buf.is_empty() {
        return Ok(None);
    }

    // Enforce strict CRLF in every received byte of the header block before parsing.
    let scan_end = find_head_end(buf).unwrap_or(buf.len());
    if has_bare_lf(&buf[..scan_end]) {
        return Err(FetchError::new(
            "ERR_HTTP_PARSE",
            "bare LF in HTTP response headers",
        ));
    }

    let mut stack_headers = [httparse::EMPTY_HEADER; 64];
    let mut resp = httparse::Response::new(&mut stack_headers);
    match resp.parse(buf) {
        Ok(httparse::Status::Complete(consumed)) => {
            Ok(Some((extract_head(&resp, consumed), consumed)))
        }
        Ok(httparse::Status::Partial) => Ok(None),
        Err(httparse::Error::TooManyHeaders) => {
            let mut dyn_headers = vec![httparse::EMPTY_HEADER; MAX_HEADERS];
            let mut resp = httparse::Response::new(&mut dyn_headers);
            match resp.parse(buf) {
                Ok(httparse::Status::Complete(consumed)) => {
                    Ok(Some((extract_head(&resp, consumed), consumed)))
                }
                Ok(httparse::Status::Partial) => Ok(None),
                Err(err) => Err(FetchError::new(
                    "ERR_HTTP_PARSE",
                    format!("invalid HTTP response: {err}"),
                )),
            }
        }
        Err(err) => Err(FetchError::new(
            "ERR_HTTP_PARSE",
            format!("invalid HTTP response: {err}"),
        )),
    }
}

fn extract_head(resp: &httparse::Response<'_, '_>, consumed: usize) -> ParsedHead {
    let status = resp.code.unwrap_or(0);
    let status_text = resp.reason.unwrap_or("").to_owned();
    let minor_version = resp.version.unwrap_or(1);
    let headers = resp
        .headers
        .iter()
        .map(|h| {
            let value = bytes_to_latin1(h.value);
            (h.name.to_owned(), value)
        })
        .collect();
    ParsedHead {
        status,
        status_text,
        minor_version,
        headers,
        body_offset: consumed,
    }
}

fn bytes_to_latin1(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        bytes.iter().map(|&b| char::from(b)).collect()
    }
}

fn determine_framing(
    method: &str,
    status: u16,
    minor_version: u8,
    headers: &[(String, String)],
) -> Result<(BodyFraming, bool), FetchError> {
    let mut conn_close = false;
    let mut conn_keep_alive = false;
    let mut te_values = Vec::new();
    let mut cl_values = Vec::new();

    for (name, value) in headers {
        if name.eq_ignore_ascii_case("connection") {
            for token in value.split(',') {
                let t = token.trim();
                if t.eq_ignore_ascii_case("close") {
                    conn_close = true;
                } else if t.eq_ignore_ascii_case("keep-alive") {
                    conn_keep_alive = true;
                }
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            for token in value.split(',') {
                let t = token.trim();
                if !t.is_empty() {
                    te_values.push(t);
                }
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(FetchError::new(
                    "ERR_HTTP_PARSE",
                    "empty Content-Length header",
                ));
            }
            for token in trimmed.split(',') {
                cl_values.push(token.trim());
            }
        }
    }

    let mut keep_alive = if conn_close {
        false
    } else if minor_version >= 1 {
        true
    } else {
        conn_keep_alive
    };

    if method.eq_ignore_ascii_case("HEAD") || matches!(status, 101 | 204 | 205 | 304) {
        return Ok((BodyFraming::Empty, keep_alive));
    }

    if !te_values.is_empty() {
        // RFC 9112 §6.3: Transfer-Encoding overrides Content-Length; never reuse
        // the connection if both were sent, and reject chunked applied twice or
        // in a non-final position.
        if !cl_values.is_empty() {
            keep_alive = false;
        }
        let chunked_count = te_values
            .iter()
            .filter(|t| t.eq_ignore_ascii_case("chunked"))
            .count();
        if chunked_count > 1 {
            return Err(FetchError::new(
                "ERR_HTTP_PARSE",
                "duplicate chunked Transfer-Encoding",
            ));
        }
        if te_values
            .last()
            .is_some_and(|last| last.eq_ignore_ascii_case("chunked"))
        {
            return Ok((BodyFraming::Chunked(ChunkedState::SizeLine), keep_alive));
        }
        if chunked_count > 0 {
            return Err(FetchError::new(
                "ERR_HTTP_PARSE",
                "chunked must be the final Transfer-Encoding",
            ));
        }
        return Ok((BodyFraming::CloseDelimited, false));
    }

    if !cl_values.is_empty() {
        let len = parse_content_length(&cl_values)?;
        return Ok((
            if len == 0 {
                BodyFraming::Empty
            } else {
                BodyFraming::ContentLength(len)
            },
            keep_alive,
        ));
    }

    Ok((BodyFraming::CloseDelimited, false))
}

fn parse_content_length(values: &[&str]) -> Result<u64, FetchError> {
    let mut parsed_len: Option<u64> = None;
    for &raw in values {
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(FetchError::new(
                "ERR_HTTP_PARSE",
                format!("invalid Content-Length: {raw}"),
            ));
        }
        let len = raw.parse::<u64>().map_err(|_| {
            FetchError::new("ERR_HTTP_PARSE", format!("Content-Length overflow: {raw}"))
        })?;
        if let Some(prev) = parsed_len
            && prev != len
        {
            return Err(FetchError::new(
                "ERR_HTTP_PARSE",
                "conflicting Content-Length headers",
            ));
        }
        parsed_len = Some(len);
    }
    Ok(parsed_len.unwrap_or(0))
}

#[expect(
    clippy::too_many_arguments,
    reason = "serializes HTTP/1.1 request head directly into one buffer"
)]
fn build_request_head(
    url: &Url,
    scheme: Scheme,
    host: &str,
    port: u16,
    http_proxy: Option<&ProxyConfig>,
    method: &str,
    headers: &[(String, String)],
    body: &RequestBody,
    caller_set_accept_encoding: bool,
    has_content_length: bool,
) -> Vec<u8> {
    let target = if http_proxy.is_some() {
        // Strip fragment for absolute-form proxy request target.
        let full = url.as_str();
        full.split('#').next().unwrap_or(full).to_owned()
    } else {
        let mut t = url.path().to_owned();
        if t.is_empty() {
            t.push('/');
        }
        if let Some(query) = url.query() {
            t.push('?');
            t.push_str(query);
        } else if url
            .as_str()
            .split('#')
            .next()
            .is_some_and(|s| s.ends_with('?'))
        {
            t.push('?');
        }
        t
    };

    let mut out = String::with_capacity(256 + headers.len() * 32);
    let _ = write!(out, "{method} {target} HTTP/1.1\r\n");

    let has_header = |target_name: &str| {
        headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case(target_name))
    };

    if !has_header("host") {
        if port == scheme.default_port() {
            let _ = write!(out, "Host: {host}\r\n");
        } else {
            let _ = write!(out, "Host: {host}:{port}\r\n");
        }
    }
    if !has_header("connection") {
        out.push_str("Connection: keep-alive\r\n");
    }
    if !has_header("accept") {
        out.push_str("Accept: */*\r\n");
    }
    if !has_header("user-agent") {
        out.push_str("User-Agent: node\r\n");
    }
    if !caller_set_accept_encoding {
        out.push_str("Accept-Encoding: gzip, deflate, br\r\n");
    }
    if let Some(proxy) = http_proxy
        && let Some(auth) = &proxy.basic_auth
        && !has_header("proxy-authorization")
    {
        let _ = write!(out, "Proxy-Authorization: Basic {auth}\r\n");
    }

    match body {
        RequestBody::Buffered(bytes) => {
            if !has_content_length && !has_header("transfer-encoding") {
                let _ = write!(out, "Content-Length: {}\r\n", bytes.len());
            }
        }
        RequestBody::Empty => {
            if !has_content_length
                && !has_header("transfer-encoding")
                && matches!(method, "POST" | "PUT" | "PATCH" | "post" | "put" | "patch")
            {
                out.push_str("Content-Length: 0\r\n");
            }
        }
        RequestBody::Stream { .. } => {
            if !has_content_length && !has_header("transfer-encoding") {
                out.push_str("Transfer-Encoding: chunked\r\n");
            }
        }
    }

    for (name, value) in headers {
        let _ = write!(out, "{name}: {value}\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

async fn connect_fresh(
    scheme: Scheme,
    host: &str,
    port: u16,
    proxy: Option<&ProxyConfig>,
    cancel: &CancelToken,
) -> Result<Transport, FetchError> {
    if let Some(proxy) = proxy {
        let tcp = connect_tcp(&proxy.host, proxy.port, cancel).await?;
        if scheme == Scheme::Http {
            return Ok(Transport::Plain(tcp));
        }
        // HTTPS through HTTP CONNECT tunnel.
        let mut tcp = tcp;
        let authority = format!("{host}:{port}");
        let mut connect_req = format!(
            "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: keep-alive\r\n"
        );
        if let Some(auth) = &proxy.basic_auth {
            let _ = write!(connect_req, "Proxy-Authorization: Basic {auth}\r\n");
        }
        connect_req.push_str("\r\n");
        cancel
            .run(async {
                tcp.write_all(connect_req.as_bytes())
                    .await
                    .map_err(|e| FetchError::io(&e))?;
                tcp.flush().await.map_err(|e| FetchError::io(&e))
            })
            .await?;

        let (_, head) = read_response_head(&mut tcp, cancel).await?;
        if !(200..300).contains(&head.status) {
            return Err(FetchError::new(
                "ERR_PROXY_TUNNEL",
                format!("proxy CONNECT failed with status {}", head.status),
            ));
        }
        let tls_stream = cancel
            .run(async { tls::connect(tcp, host).await.map_err(FetchError::tls) })
            .await?;
        return Ok(Transport::Tls(Box::new(tls_stream)));
    }

    let tcp = connect_tcp(host, port, cancel).await?;
    match scheme {
        Scheme::Http => Ok(Transport::Plain(tcp)),
        Scheme::Https => {
            let tls_stream = cancel
                .run(async { tls::connect(tcp, host).await.map_err(FetchError::tls) })
                .await?;
            Ok(Transport::Tls(Box::new(tls_stream)))
        }
    }
}

async fn connect_tcp(host: &str, port: u16, cancel: &CancelToken) -> Result<TcpStream, FetchError> {
    let bare = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    let stream = cancel
        .run(async {
            TcpStream::connect((bare, port))
                .await
                .map_err(|e| FetchError::io(&e))
        })
        .await?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

#[derive(Clone, Debug)]
struct ProxyConfig {
    key: String,
    host: String,
    port: u16,
    basic_auth: Option<String>,
}

fn resolve_env_proxy(
    scheme: Scheme,
    host: &str,
    port: u16,
) -> Result<Option<ProxyConfig>, FetchError> {
    let raw = match scheme {
        Scheme::Http => env_nonempty("http_proxy").or_else(|| env_nonempty("HTTP_PROXY")),
        Scheme::Https => env_nonempty("https_proxy").or_else(|| env_nonempty("HTTPS_PROXY")),
    };
    let Some(raw) = raw else {
        return Ok(None);
    };
    if let Some(no_proxy) = env_nonempty("no_proxy").or_else(|| env_nonempty("NO_PROXY"))
        && matches_no_proxy(&no_proxy, host, port)
    {
        return Ok(None);
    }
    let parsed = Url::parse(&raw)
        .map_err(|err| FetchError::new("ERR_PROXY_INVALID_CONFIG", err.to_string()))?;
    if parsed.scheme() != "http" {
        return Err(FetchError::new(
            "ERR_PROXY_INVALID_CONFIG",
            format!("unsupported proxy protocol: {}", parsed.scheme()),
        ));
    }
    let proxy_host = parsed
        .host_str()
        .ok_or_else(|| FetchError::new("ERR_PROXY_INVALID_CONFIG", "proxy URL missing host"))?
        .to_owned();
    let proxy_port = parsed.port().unwrap_or(80);
    let basic_auth = if !parsed.username().is_empty() || parsed.password().is_some() {
        let user = percent_decode(parsed.username());
        let pass = percent_decode(parsed.password().unwrap_or(""));
        let mut creds = user;
        creds.push(b':');
        creds.extend_from_slice(&pass);
        Some(base64_encode(&creds))
    } else {
        None
    };
    Ok(Some(ProxyConfig {
        key: format!("{proxy_host}:{proxy_port}"),
        host: proxy_host,
        port: proxy_port,
        basic_auth,
    }))
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn matches_no_proxy(list: &str, host: &str, port: u16) -> bool {
    let bare_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
        .to_ascii_lowercase();
    for entry in list.split(',') {
        let item = entry.trim().to_ascii_lowercase();
        if item.is_empty() {
            continue;
        }
        if item == "*" {
            return true;
        }
        let (pattern_host, pattern_port) = split_no_proxy_entry(&item);
        if let Some(p) = pattern_port
            && p != port
        {
            continue;
        }
        let pattern = pattern_host.strip_prefix('.').unwrap_or(pattern_host);
        if bare_host == pattern
            || (bare_host.len() > pattern.len()
                && bare_host.ends_with(pattern)
                && bare_host.as_bytes()[bare_host.len() - pattern.len() - 1] == b'.')
        {
            return true;
        }
    }
    false
}

fn split_no_proxy_entry(item: &str) -> (&str, Option<u16>) {
    if let Some(rest) = item.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let host = &rest[..end];
        let port = rest[end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok());
        return (host, port);
    }
    if let Some((h, p)) = item.rsplit_once(':')
        && !h.contains(':')
        && let Ok(port) = p.parse::<u16>()
    {
        return (h, Some(port));
    }
    (item, None)
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(char::from(TABLE[((triple >> 18) & 0x3f) as usize]));
        out.push(char::from(TABLE[((triple >> 12) & 0x3f) as usize]));
        out.push(if chunk.len() > 1 {
            char::from(TABLE[((triple >> 6) & 0x3f) as usize])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(TABLE[(triple & 0x3f) as usize])
        } else {
            '='
        });
    }
    out
}

const fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

fn strip_body_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("content-length")
            && !name.eq_ignore_ascii_case("content-type")
            && !name.eq_ignore_ascii_case("content-encoding")
            && !name.eq_ignore_ascii_case("content-language")
            && !name.eq_ignore_ascii_case("content-location")
            && !name.eq_ignore_ascii_case("transfer-encoding")
    });
}

fn percent_decode(input: &str) -> Vec<u8> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn strip_cross_origin_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("authorization")
            && !name.eq_ignore_ascii_case("proxy-authorization")
            && !name.eq_ignore_ascii_case("cookie")
            && !name.eq_ignore_ascii_case("host")
    });
}

fn validate_method(method: &str) -> Result<(), FetchError> {
    if method.is_empty() || !method.bytes().all(is_tchar) {
        return Err(FetchError::new(
            "ERR_INVALID_HTTP_TOKEN",
            format!("invalid HTTP method: {method}"),
        ));
    }
    Ok(())
}

fn validate_header(name: &str, value: &str) -> Result<(), FetchError> {
    if name.is_empty() || !name.bytes().all(is_tchar) {
        return Err(FetchError::new(
            "ERR_INVALID_HTTP_TOKEN",
            format!("invalid HTTP header name: {name}"),
        ));
    }
    if value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0) {
        return Err(FetchError::new(
            "ERR_HTTP_INVALID_HEADER_VALUE",
            format!("invalid HTTP header value for {name}"),
        ));
    }
    Ok(())
}

const fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn find_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(2).position(|w| w == b"\r\n")
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn has_bare_lf(buf: &[u8]) -> bool {
    for (idx, &b) in buf.iter().enumerate() {
        if b == b'\n' && (idx == 0 || buf[idx - 1] != b'\r') {
            return true;
        }
    }
    false
}

fn parse_chunk_size(line: &[u8]) -> Result<u64, FetchError> {
    if line.contains(&b'\n') {
        return Err(FetchError::new("ERR_HTTP_PARSE", "bare LF in chunk size"));
    }
    let size_part = line.split(|&b| b == b';').next().unwrap_or(b"");
    let trimmed = trim_ows(size_part);
    if trimmed.is_empty() || !trimmed.iter().all(u8::is_ascii_hexdigit) {
        return Err(FetchError::new("ERR_HTTP_PARSE", "invalid chunk size"));
    }
    let text = std::str::from_utf8(trimmed)
        .map_err(|_| FetchError::new("ERR_HTTP_PARSE", "invalid chunk size"))?;
    u64::from_str_radix(text, 16)
        .map_err(|_| FetchError::new("ERR_HTTP_PARSE", "chunk size overflow"))
}

fn trim_ows(mut bytes: &[u8]) -> &[u8] {
    while let Some(&first) = bytes.first() {
        if first == b' ' || first == b'\t' {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = bytes.last() {
        if last == b' ' || last == b'\t' {
            bytes = &bytes[..bytes.len() - 1];
        } else {
            break;
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::{
        CancelToken, ConnPool, RedirectMode, RequestBody, SendRequest, base64_encode, has_bare_lf,
        matches_no_proxy, parse_chunk_size, send_request, try_parse_head,
    };

    #[test]
    fn rejects_bare_lf_and_parses_chunk_sizes() {
        assert!(has_bare_lf(b"HTTP/1.1 200 OK\n\n"));
        assert!(!has_bare_lf(b"HTTP/1.1 200 OK\r\n\r\n"));
        assert!(try_parse_head(b"HTTP/1.1 200 OK\nContent-Length: 0\r\n\r\n").is_err());

        assert_eq!(parse_chunk_size(b"1a;ext=1").unwrap(), 0x1a);
        assert_eq!(parse_chunk_size(b"0").unwrap(), 0);
        assert!(parse_chunk_size(b"+5").is_err());
        assert!(parse_chunk_size(b"").is_err());
    }

    #[test]
    fn no_proxy_and_base64_work() {
        assert!(matches_no_proxy("*", "example.com", 80));
        assert!(matches_no_proxy(
            "localhost, .example.com",
            "sub.example.com",
            443
        ));
        assert!(matches_no_proxy("127.0.0.1:8080", "127.0.0.1", 8080));
        assert!(!matches_no_proxy("127.0.0.1:8080", "127.0.0.1", 9090));
        assert!(!matches_no_proxy("example.com", "notexample.com", 80));
        assert_eq!(base64_encode(b"alice:s3cr3t"), "YWxpY2U6czNjcjN0");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn pools_keep_alive_and_strips_cross_origin_auth_on_redirect() {
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_port = origin.local_addr().unwrap().port();

        let target_task = tokio::spawn(async move {
            let (mut sock, _) = target.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let n = sock.read(&mut buf).await.unwrap();
            let req_text = String::from_utf8_lossy(&buf[..n]).into_owned();
            let resp = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n";
            sock.write_all(resp).await.unwrap();
            req_text
        });

        let origin_task = tokio::spawn(async move {
            let (mut sock, _) = origin.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let _ = sock.read(&mut buf).await.unwrap();
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{target_port}/final\r\nContent-Length: 0\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let pool = Rc::new(RefCell::new(ConnPool::default()));
        let cancel = Arc::new(CancelToken::default());
        let resp = send_request(
            Rc::clone(&pool),
            Arc::clone(&cancel),
            SendRequest {
                url: format!("http://127.0.0.1:{origin_port}/start"),
                method: "POST".to_owned(),
                headers: vec![
                    ("Authorization".to_owned(), "Bearer secret".to_owned()),
                    ("Cookie".to_owned(), "sid=1".to_owned()),
                    ("X-Keep".to_owned(), "yes".to_owned()),
                ],
                redirect: RedirectMode::Follow,
                use_env_proxy: false,
                body: RequestBody::Buffered(b"payload".to_vec()),
            },
        )
        .await
        .unwrap();

        assert_eq!(resp.status, 200);
        assert!(resp.redirected);
        assert_eq!(resp.url, format!("http://127.0.0.1:{target_port}/final"));

        let mut body = resp.body.unwrap();
        let mut bytes = Vec::new();
        while let Some(chunk) = body.read_next(&cancel).await.unwrap() {
            bytes.extend_from_slice(&chunk);
        }
        assert_eq!(bytes, b"ok");
        // Both connections should have been returned cleanly to the pool.
        assert_eq!(pool.borrow().total, 2);

        origin_task.await.unwrap();
        let forwarded = target_task.await.unwrap();
        assert!(forwarded.starts_with("GET /final HTTP/1.1\r\n"));
        assert!(!forwarded.to_ascii_lowercase().contains("authorization:"));
        assert!(!forwarded.to_ascii_lowercase().contains("cookie:"));
        assert!(forwarded.contains("X-Keep: yes\r\n"));
    }

    async fn collect_body(mut body: super::ResponseBody, cancel: &CancelToken) -> Vec<u8> {
        let mut out = Vec::new();
        while let Some(c) = body.read_next(cancel).await.unwrap() {
            out.extend_from_slice(&c);
        }
        out
    }

    #[tokio::test(flavor = "current_thread")]
    async fn skips_1xx_and_retries_stale_pooled_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let _ = s1.read(&mut buf).await.unwrap();
            s1.write_all(
                b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nfirst",
            )
            .await
            .unwrap();
            drop(s1);

            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = s2.read(&mut buf).await.unwrap();
            s2.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nsecond")
                .await
                .unwrap();
        });

        let pool = Rc::new(RefCell::new(ConnPool::default()));
        let cancel = Arc::new(CancelToken::default());

        let r1 = send_request(
            Rc::clone(&pool),
            Arc::clone(&cancel),
            SendRequest {
                url: format!("http://127.0.0.1:{port}/one"),
                method: "GET".to_owned(),
                headers: Vec::new(),
                redirect: RedirectMode::Follow,
                use_env_proxy: false,
                body: RequestBody::Empty,
            },
        )
        .await
        .unwrap();
        assert_eq!(collect_body(r1.body.unwrap(), &cancel).await, b"first");
        assert_eq!(pool.borrow().total, 1);

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;

        let r2 = send_request(
            Rc::clone(&pool),
            Arc::clone(&cancel),
            SendRequest {
                url: format!("http://127.0.0.1:{port}/two"),
                method: "GET".to_owned(),
                headers: Vec::new(),
                redirect: RedirectMode::Follow,
                use_env_proxy: false,
                body: RequestBody::Empty,
            },
        )
        .await
        .unwrap();
        assert_eq!(collect_body(r2.body.unwrap(), &cancel).await, b"second");
        server.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn treats_connection_aborted_as_retryable_stale_pooled_error() {
        use std::io;
        use std::pin::Pin;
        use std::task::{Context, Poll};
        use tokio::io::{AsyncRead, ReadBuf};

        struct AbortingReader;
        impl AsyncRead for AbortingReader {
            fn poll_read(
                self: Pin<&mut Self>,
                _cx: &mut Context<'_>,
                _buf: &mut ReadBuf<'_>,
            ) -> Poll<io::Result<()>> {
                Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::ConnectionAborted,
                    "An established connection was aborted by the software in your host machine.",
                )))
            }
        }

        for kind in [
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::BrokenPipe,
            io::ErrorKind::UnexpectedEof,
        ] {
            let err = super::FetchError::io(&io::Error::from(kind));
            assert!(
                super::is_stale_error(&err),
                "{kind:?} ({}) must be treated as retryable on reused pooled connections",
                err.code
            );
        }
        assert!(super::is_stale_error(&super::FetchError::new(
            "ERR_HTTP_EMPTY_RESPONSE",
            "socket closed before response headers",
        )));

        for non_stale in [
            super::FetchError::io(&io::Error::from(io::ErrorKind::ConnectionRefused)),
            super::FetchError::io(&io::Error::from(io::ErrorKind::TimedOut)),
            super::FetchError::new("ERR_HTTP_PREMATURE_CLOSE", "partial headers"),
            super::FetchError::aborted(),
        ] {
            assert!(
                !super::is_stale_error(&non_stale),
                "{} must not be treated as a stale-connection retry",
                non_stale.code
            );
        }

        let cancel = CancelToken::default();
        let mut reader = AbortingReader;
        let err = super::read_response_head(&mut reader, &cancel)
            .await
            .err()
            .expect("aborting reader must fail");
        assert_eq!(err.code, "ECONNABORTED");
        assert!(super::is_stale_error(&err));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn streams_chunked_request_upload() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let mut uploaded = Vec::new();
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                uploaded.extend_from_slice(&buf[..n]);
                if uploaded.windows(5).any(|w| w == b"0\r\n\r\n") {
                    break;
                }
            }
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\n\r\nuploaded")
                .await
                .unwrap();
            String::from_utf8_lossy(&uploaded).into_owned()
        });

        let pool = Rc::new(RefCell::new(ConnPool::default()));
        let cancel = Arc::new(CancelToken::default());
        let abort = Arc::new(super::StreamAbort::default());
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        let producer = tokio::spawn(async move {
            tx.send(b"hello ".to_vec()).await.unwrap();
            tx.send(b"stream".to_vec()).await.unwrap();
        });
        let resp = send_request(
            Rc::clone(&pool),
            Arc::clone(&cancel),
            SendRequest {
                url: format!("http://127.0.0.1:{port}/up"),
                method: "POST".to_owned(),
                headers: Vec::new(),
                redirect: RedirectMode::Follow,
                use_env_proxy: false,
                body: RequestBody::Stream { rx, abort },
            },
        )
        .await
        .unwrap();
        producer.await.unwrap();
        assert_eq!(collect_body(resp.body.unwrap(), &cancel).await, b"uploaded");

        let raw_upload = server.await.unwrap();
        assert!(raw_upload.contains("Transfer-Encoding: chunked\r\n"));
        assert!(raw_upload.contains("6\r\nhello \r\n6\r\nstream\r\n0\r\n\r\n"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn streaming_upload_abort_under_backpressure_and_early_response_do_not_deadlock() {
        // 1. Aborted stream while server waits for full body must fail promptly (never deadlock or send 0\r\n\r\n).
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv1 = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let mut received = Vec::new();
            while let Ok(n) = sock.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                received.extend_from_slice(&buf[..n]);
            }
            received
        });

        let pool = Rc::new(RefCell::new(ConnPool::default()));
        let cancel = Arc::new(CancelToken::default());
        let abort = Arc::new(super::StreamAbort::default());
        let (tx, rx) = tokio::sync::mpsc::channel(1);
        // Fill bounded channel to simulate full backpressure, then signal out-of-band abort.
        tx.send(b"part".to_vec()).await.unwrap();
        abort.abort();
        drop(tx);

        let Err(err) = send_request(
            Rc::clone(&pool),
            Arc::clone(&cancel),
            SendRequest {
                url: format!("http://127.0.0.1:{port}/abort-upload"),
                method: "POST".to_owned(),
                headers: Vec::new(),
                redirect: RedirectMode::Follow,
                use_env_proxy: false,
                body: RequestBody::Stream { rx, abort },
            },
        )
        .await
        else {
            panic!("expected aborted upload error");
        };
        assert_eq!(err.code, "ERR_REQUEST_BODY_ABORTED");
        let received = srv1.await.unwrap();
        assert!(!received.windows(5).any(|w| w == b"0\r\n\r\n"));

        // 2. Early 413 response while upload stream stays open must resolve without deadlock & not pool socket.
        let listener2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let srv2 = tokio::spawn(async move {
            let (mut sock, _) = listener2.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let _ = sock.read(&mut buf).await;
            sock.write_all(b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 4\r\n\r\nstop")
                .await
                .unwrap();
        });

        let abort2 = Arc::new(super::StreamAbort::default());
        let (_tx2, rx2) = tokio::sync::mpsc::channel(1); // intentionally left open!
        let resp = send_request(
            Rc::clone(&pool),
            Arc::clone(&cancel),
            SendRequest {
                url: format!("http://127.0.0.1:{port2}/early-413"),
                method: "POST".to_owned(),
                headers: Vec::new(),
                redirect: RedirectMode::Follow,
                use_env_proxy: false,
                body: RequestBody::Stream {
                    rx: rx2,
                    abort: abort2,
                },
            },
        )
        .await
        .unwrap();
        assert_eq!(resp.status, 413);
        assert_eq!(collect_body(resp.body.unwrap(), &cancel).await, b"stop");
        assert_eq!(pool.borrow().total, 0);
        srv2.await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn rejects_307_redirect_on_streaming_request_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 2048];
            let _ = sock.read(&mut buf).await;
            sock.write_all(
                b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /next\r\nContent-Length: 0\r\n\r\n",
            )
            .await
            .unwrap();
        });

        let pool = Rc::new(RefCell::new(ConnPool::default()));
        let cancel = Arc::new(CancelToken::default());
        let abort = Arc::new(super::StreamAbort::default());
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        tx.send(b"body".to_vec()).await.unwrap();
        drop(tx);

        let Err(err) = send_request(
            pool,
            cancel,
            SendRequest {
                url: format!("http://127.0.0.1:{port}/temp"),
                method: "POST".to_owned(),
                headers: Vec::new(),
                redirect: RedirectMode::Follow,
                use_env_proxy: false,
                body: RequestBody::Stream { rx, abort },
            },
        )
        .await
        else {
            panic!("307 with streaming body must fail");
        };
        assert_eq!(err.code, "ERR_FETCH_REDIRECT");
        srv.await.unwrap();
    }

    #[test]
    fn rejects_conflicting_content_length_and_invalid_transfer_encoding() {
        assert!(
            super::determine_framing(
                "GET",
                200,
                1,
                &[
                    ("Content-Length".to_owned(), "5".to_owned()),
                    ("Content-Length".to_owned(), "6".to_owned()),
                ],
            )
            .is_err()
        );
        assert!(
            super::determine_framing(
                "GET",
                200,
                1,
                &[("Content-Length".to_owned(), String::new())],
            )
            .is_err()
        );
        assert!(
            super::determine_framing(
                "GET",
                200,
                1,
                &[(
                    "Transfer-Encoding".to_owned(),
                    "chunked, chunked".to_owned()
                )],
            )
            .is_err()
        );
        assert!(
            super::determine_framing(
                "GET",
                200,
                1,
                &[("Transfer-Encoding".to_owned(), "chunked, gzip".to_owned())],
            )
            .is_err()
        );
    }
}
