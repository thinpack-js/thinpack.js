use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::mpsc;

use crate::events::SessionEvent;

pub(super) const H2_PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

const FRAME_HEADER_LEN: usize = 9;
const FRAME_TYPE_GOAWAY: u8 = 0x07;
const GOAWAY_MIN_PAYLOAD: usize = 8;
/// RFC 9113 §4.2 / §6.5.2 default `SETTINGS_MAX_FRAME_SIZE`.
const MAX_FRAME_PAYLOAD: usize = 16_384;
pub(super) const MAX_GOAWAY_OPAQUE_LEN: usize = MAX_FRAME_PAYLOAD - GOAWAY_MIN_PAYLOAD;

/// Zero-copy HTTP/2 transport wrapper that observes inbound `GOAWAY` frames directly
/// from caller `ReadBuf`s and injects outbound raw `GOAWAY` frames cleanly on HTTP/2
/// frame boundaries without background proxy tasks or intermediate duplex buffers.
pub(super) struct H2Transport<S> {
    inner: S,
    inbound: InboundObserver,
    outbound: OutboundFramer,
    inject_rx: mpsc::UnboundedReceiver<Vec<u8>>,
    inject_closed: bool,
    pending_inject: Option<Vec<u8>>,
    inject_state: InjectState,
}

enum InjectState {
    Idle,
    Writing {
        frame: Vec<u8>,
        offset: usize,
    },
    Flushing,
    /// A partial injected frame already hit the wire before a write failure;
    /// further outbound traffic would splice mid-frame and corrupt HTTP/2 framing.
    Poisoned(io::ErrorKind),
}

impl<S> H2Transport<S> {
    pub(super) fn client(
        inner: S,
        events: mpsc::UnboundedSender<SessionEvent>,
    ) -> (Self, mpsc::UnboundedSender<Vec<u8>>) {
        Self::new(inner, false, events)
    }

    pub(super) fn server(
        inner: S,
        events: mpsc::UnboundedSender<SessionEvent>,
    ) -> (Self, mpsc::UnboundedSender<Vec<u8>>) {
        Self::new(inner, true, events)
    }

    fn new(
        inner: S,
        is_server: bool,
        events: mpsc::UnboundedSender<SessionEvent>,
    ) -> (Self, mpsc::UnboundedSender<Vec<u8>>) {
        let (inject_tx, inject_rx) = mpsc::unbounded_channel();
        (
            Self {
                inner,
                inbound: InboundObserver::new(is_server, events),
                outbound: OutboundFramer::new(!is_server),
                inject_rx,
                inject_closed: false,
                pending_inject: None,
                inject_state: InjectState::Idle,
            },
            inject_tx,
        )
    }

    fn poll_next_inject(&mut self, cx: &mut Context<'_>) {
        if self.pending_inject.is_some() || self.inject_closed {
            return;
        }
        match self.inject_rx.poll_recv(cx) {
            Poll::Ready(Some(frame)) => self.pending_inject = Some(frame),
            Poll::Ready(None) => self.inject_closed = true,
            Poll::Pending => {}
        }
    }
}

impl<S: AsyncWrite + Unpin> H2Transport<S> {
    fn poll_flush_inject(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            match &mut self.inject_state {
                InjectState::Idle => {
                    self.poll_next_inject(cx);
                    if !self.outbound.at_frame_boundary() {
                        return Poll::Ready(Ok(()));
                    }
                    let Some(frame) = self.pending_inject.take() else {
                        return Poll::Ready(Ok(()));
                    };
                    self.inject_state = InjectState::Writing { frame, offset: 0 };
                }
                InjectState::Writing { frame, offset } => {
                    while *offset < frame.len() {
                        let written = match Pin::new(&mut self.inner)
                            .poll_write(cx, &frame[*offset..])
                        {
                            Poll::Pending => return Poll::Pending,
                            Poll::Ready(Ok(0)) => {
                                self.inject_state = if *offset > 0 {
                                    InjectState::Poisoned(io::ErrorKind::WriteZero)
                                } else {
                                    InjectState::Idle
                                };
                                return Poll::Ready(Err(io::Error::from(io::ErrorKind::WriteZero)));
                            }
                            Poll::Ready(Ok(n)) => n,
                            Poll::Ready(Err(error))
                                if error.kind() == io::ErrorKind::Interrupted =>
                            {
                                continue;
                            }
                            Poll::Ready(Err(error)) => {
                                self.inject_state = if *offset > 0 {
                                    InjectState::Poisoned(error.kind())
                                } else {
                                    InjectState::Idle
                                };
                                return Poll::Ready(Err(error));
                            }
                        };
                        *offset += written;
                    }
                    self.inject_state = InjectState::Flushing;
                }
                InjectState::Flushing => match Pin::new(&mut self.inner).poll_flush(cx) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(Ok(())) => self.inject_state = InjectState::Idle,
                    Poll::Ready(Err(error)) if error.kind() == io::ErrorKind::Interrupted => {}
                    Poll::Ready(Err(error)) => {
                        self.inject_state = InjectState::Idle;
                        return Poll::Ready(Err(error));
                    }
                },
                InjectState::Poisoned(kind) => {
                    return Poll::Ready(Err(io::Error::new(
                        *kind,
                        "HTTP/2 outbound stream poisoned after partial injected frame write",
                    )));
                }
            }
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> AsyncRead for H2Transport<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        // Drain any injected frames (e.g. GOAWAY) even when the connection is idle
        // and only polling for reads, and register the read waker on `inject_rx`.
        if let Poll::Ready(Err(error)) = self.poll_flush_inject(cx)
            && matches!(self.inject_state, InjectState::Poisoned(_))
        {
            return Poll::Ready(Err(error));
        }

        let before = buf.filled().len();
        ready!(Pin::new(&mut self.inner).poll_read(cx, buf))?;
        let newly_read = &buf.filled()[before..];
        if !newly_read.is_empty() {
            self.inbound.feed(newly_read);
        }
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for H2Transport<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        ready!(self.poll_flush_inject(cx))?;
        let slice = if self.pending_inject.is_some() {
            let limit = self.outbound.bytes_until_boundary();
            &buf[..buf.len().min(limit)]
        } else {
            buf
        };
        let written = ready!(Pin::new(&mut self.inner).poll_write(cx, slice))?;
        self.outbound.advance(&slice[..written]);
        Poll::Ready(Ok(written))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_flush_inject(cx))?;
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_flush_inject(cx))?;
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        ready!(self.poll_flush_inject(cx))?;
        if self.pending_inject.is_some() {
            let first = bufs
                .iter()
                .find(|buf| !buf.is_empty())
                .map_or(&[][..], |buf| &**buf);
            let limit = self.outbound.bytes_until_boundary();
            let slice = &first[..first.len().min(limit)];
            let written = ready!(Pin::new(&mut self.inner).poll_write(cx, slice))?;
            self.outbound.advance(&slice[..written]);
            return Poll::Ready(Ok(written));
        }
        let written = ready!(Pin::new(&mut self.inner).poll_write_vectored(cx, bufs))?;
        let mut remaining = written;
        for buf in bufs {
            if remaining == 0 {
                break;
            }
            let take = remaining.min(buf.len());
            self.outbound.advance(&buf[..take]);
            remaining -= take;
        }
        Poll::Ready(Ok(written))
    }

    fn is_write_vectored(&self) -> bool {
        self.pending_inject.is_none() && self.inner.is_write_vectored()
    }
}

const fn parse_frame_length(header: [u8; FRAME_HEADER_LEN]) -> usize {
    ((header[0] as usize) << 16) | ((header[1] as usize) << 8) | (header[2] as usize)
}

enum InboundState {
    Skip {
        remaining: usize,
    },
    Header {
        buf: [u8; FRAME_HEADER_LEN],
        filled: usize,
    },
    GoawayPayload {
        remaining: usize,
        buf: Vec<u8>,
    },
}

struct InboundObserver {
    state: InboundState,
    events: mpsc::UnboundedSender<SessionEvent>,
}

impl InboundObserver {
    const fn new(expect_preface: bool, events: mpsc::UnboundedSender<SessionEvent>) -> Self {
        let state = if expect_preface {
            InboundState::Skip {
                remaining: H2_PREFACE.len(),
            }
        } else {
            InboundState::Header {
                buf: [0; FRAME_HEADER_LEN],
                filled: 0,
            }
        };
        Self { state, events }
    }

    fn feed(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            match &mut self.state {
                InboundState::Skip { remaining } => {
                    let skip = data.len().min(*remaining);
                    *remaining -= skip;
                    data = &data[skip..];
                    if *remaining == 0 {
                        self.state = InboundState::Header {
                            buf: [0; FRAME_HEADER_LEN],
                            filled: 0,
                        };
                    }
                }
                InboundState::Header { buf, filled } => {
                    let take = data.len().min(FRAME_HEADER_LEN - *filled);
                    buf[*filled..*filled + take].copy_from_slice(&data[..take]);
                    *filled += take;
                    data = &data[take..];
                    if *filled == FRAME_HEADER_LEN {
                        let length = parse_frame_length(*buf);
                        let frame_type = buf[3];
                        if frame_type == FRAME_TYPE_GOAWAY && length >= GOAWAY_MIN_PAYLOAD {
                            self.state = InboundState::GoawayPayload {
                                remaining: length,
                                buf: Vec::with_capacity(length.min(1024)),
                            };
                        } else if length == 0 {
                            *filled = 0;
                        } else {
                            self.state = InboundState::Skip { remaining: length };
                        }
                    }
                }
                InboundState::GoawayPayload { remaining, buf } => {
                    let take = data.len().min(*remaining);
                    buf.extend_from_slice(&data[..take]);
                    *remaining -= take;
                    data = &data[take..];
                    if *remaining == 0 {
                        let last_stream_id =
                            u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) & 0x7fff_ffff;
                        let code = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
                        let opaque = (buf.len() > GOAWAY_MIN_PAYLOAD)
                            .then(|| buf[GOAWAY_MIN_PAYLOAD..].to_vec().into());
                        let _ = self.events.send(SessionEvent::Goaway {
                            code,
                            last_stream_id,
                            opaque,
                        });
                        self.state = InboundState::Header {
                            buf: [0; FRAME_HEADER_LEN],
                            filled: 0,
                        };
                    }
                }
            }
        }
    }
}

enum OutboundState {
    Preface {
        remaining: usize,
    },
    Header {
        buf: [u8; FRAME_HEADER_LEN],
        filled: usize,
    },
    Payload {
        remaining: usize,
    },
}

struct OutboundFramer {
    state: OutboundState,
    /// RFC 9113 §3.4 requires the first outbound frame from both endpoints to be
    /// `SETTINGS`; never inject a frame before that initial frame completes.
    initial_frame_sent: bool,
}

impl OutboundFramer {
    const fn new(expect_preface: bool) -> Self {
        let state = if expect_preface {
            OutboundState::Preface {
                remaining: H2_PREFACE.len(),
            }
        } else {
            OutboundState::Header {
                buf: [0; FRAME_HEADER_LEN],
                filled: 0,
            }
        };
        Self {
            state,
            initial_frame_sent: false,
        }
    }

    const fn at_frame_boundary(&self) -> bool {
        self.initial_frame_sent && matches!(self.state, OutboundState::Header { filled: 0, .. })
    }

    const fn bytes_until_boundary(&self) -> usize {
        match self.state {
            OutboundState::Preface { remaining } | OutboundState::Payload { remaining } => {
                remaining
            }
            OutboundState::Header { filled, .. } => FRAME_HEADER_LEN - filled,
        }
    }

    fn advance(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            match &mut self.state {
                OutboundState::Preface { remaining } => {
                    let skip = data.len().min(*remaining);
                    *remaining -= skip;
                    data = &data[skip..];
                    if *remaining == 0 {
                        self.state = OutboundState::Header {
                            buf: [0; FRAME_HEADER_LEN],
                            filled: 0,
                        };
                    }
                }
                OutboundState::Header { buf, filled } => {
                    let take = data.len().min(FRAME_HEADER_LEN - *filled);
                    buf[*filled..*filled + take].copy_from_slice(&data[..take]);
                    *filled += take;
                    data = &data[take..];
                    if *filled == FRAME_HEADER_LEN {
                        let length = parse_frame_length(*buf);
                        if length == 0 {
                            *filled = 0;
                            self.initial_frame_sent = true;
                        } else {
                            self.state = OutboundState::Payload { remaining: length };
                        }
                    }
                }
                OutboundState::Payload { remaining } => {
                    let skip = data.len().min(*remaining);
                    *remaining -= skip;
                    data = &data[skip..];
                    if *remaining == 0 {
                        self.state = OutboundState::Header {
                            buf: [0; FRAME_HEADER_LEN],
                            filled: 0,
                        };
                        self.initial_frame_sent = true;
                    }
                }
            }
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "length is validated against MAX_FRAME_PAYLOAD (16_384), which fits in 24 bits"
)]
pub(super) fn goaway_frame(last_stream_id: u32, code: u32, debug: &[u8]) -> Option<Vec<u8>> {
    if debug.len() > MAX_GOAWAY_OPAQUE_LEN {
        return None;
    }
    let length = GOAWAY_MIN_PAYLOAD + debug.len();
    let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + length);
    frame.extend_from_slice(&[
        (length >> 16) as u8,
        (length >> 8) as u8,
        length as u8,
        FRAME_TYPE_GOAWAY,
        0,
        0,
        0,
        0,
        0,
    ]);
    frame.extend_from_slice(&(last_stream_id & 0x7fff_ffff).to_be_bytes());
    frame.extend_from_slice(&code.to_be_bytes());
    frame.extend_from_slice(debug);
    Some(frame)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
    use tokio::sync::mpsc;

    use crate::events::SessionEvent;

    use super::{FRAME_HEADER_LEN, H2_PREFACE, H2Transport, MAX_GOAWAY_OPAQUE_LEN, goaway_frame};

    #[expect(
        clippy::cast_possible_truncation,
        reason = "test frame payload lengths fit in 24 bits"
    )]
    fn make_frame(frame_type: u8, stream_id: u32, payload: &[u8]) -> Vec<u8> {
        let len = payload.len();
        let mut out = Vec::with_capacity(FRAME_HEADER_LEN + len);
        out.extend_from_slice(&[
            (len >> 16) as u8,
            (len >> 8) as u8,
            len as u8,
            frame_type,
            0,
        ]);
        out.extend_from_slice(&(stream_id & 0x7fff_ffff).to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[tokio::test]
    async fn server_skips_client_preface_and_observes_goaway() {
        let (mut peer, local) = tokio::io::duplex(4096);
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (mut transport, _inject) = H2Transport::server(local, events_tx);

        let settings = make_frame(0x04, 0, &[]);
        let goaway = goaway_frame(7, 2, b"graceful").expect("valid goaway");
        let mut wire = Vec::new();
        wire.extend_from_slice(H2_PREFACE);
        wire.extend_from_slice(&settings);
        wire.extend_from_slice(&goaway);

        let wire_clone = wire.clone();
        let writer = tokio::spawn(async move {
            // Drip-feed in awkward small chunks to exercise state transitions across boundaries.
            for chunk in wire_clone.chunks(5) {
                peer.write_all(chunk).await.expect("write chunk");
            }
            peer.shutdown().await.expect("shutdown");
        });

        let mut received = Vec::new();
        transport.read_to_end(&mut received).await.expect("read");
        writer.await.expect("writer task");

        assert_eq!(received, wire);
        let event = events_rx.try_recv().expect("observed goaway");
        match event {
            SessionEvent::Goaway {
                code,
                last_stream_id,
                opaque,
            } => {
                assert_eq!(code, 2);
                assert_eq!(last_stream_id, 7);
                assert_eq!(opaque.as_deref(), Some(&b"graceful"[..]));
            }
            other => panic!("expected goaway, got {other:?}"),
        }
        assert!(events_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn large_non_goaway_frames_skip_without_buffering() {
        let (mut peer, local) = tokio::io::duplex(128 * 1024);
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (mut transport, _inject) = H2Transport::client(local, events_tx);

        let large_data = make_frame(0x00, 1, &vec![0xab; 80 * 1024]);
        let goaway = goaway_frame(1, 0, b"done").expect("valid goaway");

        let mut wire = Vec::with_capacity(large_data.len() + goaway.len());
        wire.extend_from_slice(&large_data);
        wire.extend_from_slice(&goaway);
        let expected = wire.clone();

        let writer = tokio::spawn(async move {
            peer.write_all(&wire).await.expect("write large");
            peer.shutdown().await.expect("shutdown");
        });

        let mut received = Vec::new();
        transport.read_to_end(&mut received).await.expect("read");
        writer.await.expect("writer task");

        assert_eq!(received, expected);
        let event = events_rx
            .try_recv()
            .expect("observed goaway after large data");
        match event {
            SessionEvent::Goaway {
                code,
                last_stream_id,
                opaque,
            } => {
                assert_eq!(code, 0);
                assert_eq!(last_stream_id, 1);
                assert_eq!(opaque.as_deref(), Some(&b"done"[..]));
            }
            other => panic!("expected goaway, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn goaway_injection_waits_for_outbound_frame_boundary() {
        let (mut peer, local) = tokio::io::duplex(128 * 1024);
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let (mut transport, inject) = H2Transport::server(local, events_tx);

        let large_data = make_frame(0x00, 1, &vec![0x5a; 32 * 1024]);
        let headers = make_frame(0x01, 3, b"hdr");
        let goaway = goaway_frame(3, 0, b"bye").expect("valid goaway");

        // Write the first half of the 32 KiB DATA frame (leaving us mid-frame).
        let split_at = 16 * 1024;
        transport
            .write_all(&large_data[..split_at])
            .await
            .expect("first half of DATA");

        // Queue a GOAWAY while mid-frame.
        inject.send(goaway.clone()).expect("queue goaway");

        // Pass the remainder of DATA + the next HEADERS frame in a single buffer!
        // `H2Transport` must finish DATA, inject GOAWAY at the boundary, and then write HEADERS.
        let mut combined = Vec::new();
        combined.extend_from_slice(&large_data[split_at..]);
        combined.extend_from_slice(&headers);
        transport
            .write_all(&combined)
            .await
            .expect("tail of DATA + HEADERS");
        transport.flush().await.expect("flush");
        transport.shutdown().await.expect("shutdown");

        let mut wire = Vec::new();
        peer.read_to_end(&mut wire).await.expect("read wire");

        let mut expected = Vec::new();
        expected.extend_from_slice(&large_data);
        expected.extend_from_slice(&goaway);
        expected.extend_from_slice(&headers);
        assert_eq!(wire, expected);
    }

    #[tokio::test]
    async fn client_outbound_skips_preface_before_injecting_goaway() {
        let (mut peer, local) = tokio::io::duplex(4096);
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let (mut transport, inject) = H2Transport::client(local, events_tx);

        // Non-empty SETTINGS payload (one 6-byte setting) plus a follow-up HEADERS frame.
        let settings = make_frame(0x04, 0, &[0x00, 0x03, 0x00, 0x00, 0x00, 0x64]);
        let headers = make_frame(0x01, 1, b"hdr");
        let goaway = goaway_frame(0, 0, b"client-bye").expect("valid goaway");

        // Write partial preface, then inject GOAWAY mid-preface.
        transport
            .write_all(&H2_PREFACE[..10])
            .await
            .expect("partial preface");
        inject.send(goaway.clone()).expect("queue goaway");

        // Write rest of preface + initial SETTINGS + HEADERS in one call.
        // RFC 9113 §3.4 requires initial SETTINGS before any GOAWAY.
        let mut rest = Vec::new();
        rest.extend_from_slice(&H2_PREFACE[10..]);
        rest.extend_from_slice(&settings);
        rest.extend_from_slice(&headers);
        transport.write_all(&rest).await.expect("rest");
        transport.shutdown().await.expect("shutdown");

        let mut wire = Vec::new();
        peer.read_to_end(&mut wire).await.expect("read wire");

        let mut expected = Vec::new();
        expected.extend_from_slice(H2_PREFACE);
        expected.extend_from_slice(&settings);
        expected.extend_from_slice(&goaway);
        expected.extend_from_slice(&headers);
        assert_eq!(wire, expected);
    }

    #[tokio::test]
    async fn server_outbound_waits_for_initial_settings_before_injecting_goaway() {
        let (mut peer, local) = tokio::io::duplex(4096);
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let (mut transport, inject) = H2Transport::server(local, events_tx);

        let settings = make_frame(0x04, 0, &[]);
        let headers = make_frame(0x01, 1, b"hdr");
        let goaway = goaway_frame(0, 0, b"server-bye").expect("valid goaway");

        // Queue GOAWAY before the server has written its initial SETTINGS frame.
        inject.send(goaway.clone()).expect("queue goaway");

        // Even while polling read on an otherwise idle connection, GOAWAY must wait
        // until the initial SETTINGS frame has been sent.
        let mut read_buf = [0u8; 16];
        let mut poll_read = std::pin::pin!(transport.read(&mut read_buf));
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(poll_read.as_mut().poll(&mut cx).is_pending());

        // Write initial SETTINGS + HEADERS together: GOAWAY must land between them.
        let mut combined = Vec::new();
        combined.extend_from_slice(&settings);
        combined.extend_from_slice(&headers);
        transport.write_all(&combined).await.expect("write");
        transport.shutdown().await.expect("shutdown");

        let mut wire = Vec::new();
        peer.read_to_end(&mut wire).await.expect("read wire");

        let mut expected = Vec::new();
        expected.extend_from_slice(&settings);
        expected.extend_from_slice(&goaway);
        expected.extend_from_slice(&headers);
        assert_eq!(wire, expected);
    }

    #[tokio::test]
    async fn idle_transport_flushes_injected_goaway_while_polling_read() {
        let (mut peer, local) = tokio::io::duplex(4096);
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let (mut transport, inject) = H2Transport::server(local, events_tx);

        let settings = make_frame(0x04, 0, &[]);
        let goaway = goaway_frame(5, 0, b"idle").expect("valid goaway");

        // Complete the mandatory initial SETTINGS frame so the transport sits at a
        // valid post-SETTINGS frame boundary before parking in `poll_read`.
        transport
            .write_all(&settings)
            .await
            .expect("initial settings");
        let mut received_settings = vec![0u8; settings.len()];
        peer.read_exact(&mut received_settings)
            .await
            .expect("peer receives initial settings");
        assert_eq!(received_settings, settings);

        let reader_task = tokio::spawn(async move {
            let mut buf = [0u8; 64];
            let _ = transport.read(&mut buf).await;
        });

        // Give the idle reader task a chance to park in `poll_read`.
        tokio::task::yield_now().await;
        inject.send(goaway.clone()).expect("queue goaway");

        let mut received = vec![0u8; goaway.len()];
        peer.read_exact(&mut received)
            .await
            .expect("peer receives injected goaway");
        assert_eq!(received, goaway);

        drop(peer);
        reader_task.await.expect("reader task");
    }

    enum WriteStep {
        Limit(u16),
        Zero,
        Error(io::ErrorKind),
    }

    struct ScriptedStream {
        written: Vec<u8>,
        steps: VecDeque<WriteStep>,
    }

    impl ScriptedStream {
        fn new(steps: impl IntoIterator<Item = WriteStep>) -> Self {
            Self {
                written: Vec::new(),
                steps: steps.into_iter().collect(),
            }
        }
    }

    impl AsyncRead for ScriptedStream {
        fn poll_read(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Poll::Pending
        }
    }

    impl AsyncWrite for ScriptedStream {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            match self.steps.pop_front() {
                Some(WriteStep::Limit(limit)) => {
                    let count = buf.len().min(usize::from(limit));
                    self.written.extend_from_slice(&buf[..count]);
                    Poll::Ready(Ok(count))
                }
                Some(WriteStep::Zero) => Poll::Ready(Ok(0)),
                Some(WriteStep::Error(kind)) => Poll::Ready(Err(io::Error::from(kind))),
                None => {
                    self.written.extend_from_slice(buf);
                    Poll::Ready(Ok(buf.len()))
                }
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn injected_write_retries_on_interrupted() {
        let settings = make_frame(0x04, 0, &[]);
        let goaway = goaway_frame(1, 0, b"retry").expect("valid goaway");
        let headers = make_frame(0x01, 1, b"hdr");

        // Write initial SETTINGS cleanly, then write 5 bytes of GOAWAY, hit EINTR,
        // then finish GOAWAY and HEADERS.
        let sink = ScriptedStream::new([
            WriteStep::Limit(u16::try_from(settings.len()).expect("settings len fits u16")),
            WriteStep::Limit(5),
            WriteStep::Error(io::ErrorKind::Interrupted),
        ]);
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let (mut transport, inject) = H2Transport::server(sink, events_tx);

        transport.write_all(&settings).await.expect("settings");
        inject.send(goaway.clone()).expect("queue goaway");
        transport.write_all(&headers).await.expect("headers");

        let mut expected = Vec::new();
        expected.extend_from_slice(&settings);
        expected.extend_from_slice(&goaway);
        expected.extend_from_slice(&headers);
        assert_eq!(transport.inner.written, expected);
    }

    #[tokio::test]
    async fn partial_injected_write_failure_poisons_outbound_stream() {
        for failure in [WriteStep::Zero, WriteStep::Error(io::ErrorKind::BrokenPipe)] {
            let expected_kind = match failure {
                WriteStep::Zero => io::ErrorKind::WriteZero,
                WriteStep::Error(kind) => kind,
                WriteStep::Limit(_) => unreachable!(),
            };
            let settings = make_frame(0x04, 0, &[]);
            let goaway = goaway_frame(1, 0, b"partial").expect("valid goaway");
            let headers = make_frame(0x01, 1, b"hdr");

            // Allow initial SETTINGS, then write only 5 bytes of GOAWAY before failing.
            let sink = ScriptedStream::new([
                WriteStep::Limit(u16::try_from(settings.len()).expect("settings len fits u16")),
                WriteStep::Limit(5),
                failure,
            ]);
            let (events_tx, _events_rx) = mpsc::unbounded_channel();
            let (mut transport, inject) = H2Transport::server(sink, events_tx);

            transport.write_all(&settings).await.expect("settings");
            inject.send(goaway.clone()).expect("queue goaway");

            let first_err = transport
                .write_all(&headers)
                .await
                .expect_err("partial write must fail");
            assert_eq!(first_err.kind(), expected_kind);

            // Subsequent writes, flushes, and reads must stay poisoned instead of
            // appending `headers` mid-frame after the truncated GOAWAY bytes.
            let second_err = transport
                .write_all(&headers)
                .await
                .expect_err("poisoned stream rejects later writes");
            assert_eq!(second_err.kind(), expected_kind);

            let mut read_buf = [0u8; 8];
            let read_err = transport
                .read(&mut read_buf)
                .await
                .expect_err("poisoned stream rejects later reads");
            assert_eq!(read_err.kind(), expected_kind);

            let mut expected_wire = Vec::new();
            expected_wire.extend_from_slice(&settings);
            expected_wire.extend_from_slice(&goaway[..5]);
            assert_eq!(transport.inner.written, expected_wire);
        }
    }

    #[test]
    fn goaway_frame_enforces_max_frame_payload() {
        let max_opaque = vec![0x42; MAX_GOAWAY_OPAQUE_LEN];
        let frame = goaway_frame(7, 2, &max_opaque).expect("max payload fits in 16_384 bytes");
        assert_eq!(&frame[..3], &[0x00, 0x40, 0x00]);
        assert_eq!(frame.len(), FRAME_HEADER_LEN + 16_384);

        let too_large = vec![0x42; MAX_GOAWAY_OPAQUE_LEN + 1];
        assert!(goaway_frame(7, 2, &too_large).is_none());
    }
}
