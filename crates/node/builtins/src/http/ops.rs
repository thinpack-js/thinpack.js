use thinpack_engine::ResourceId;
use thinpack_ops::{OpDecl, OpState, op2};

use super::parser::{ErrorCode, HttpParser, ParserType};

pub(super) const OPS: &[OpDecl] = &[
    op_http_parser_new(),
    op_http_parser_free(),
    op_http_parser_reset(),
    op_http_parser_execute(),
    op_http_parser_finish(),
    op_http_parser_pause(),
    op_http_parser_resume(),
    op_http_parser_buffered(),
    op_http_parser_error_reason(),
    op_http_websocket_mask(),
    op_http_websocket_unmask(),
];

#[inline]
const fn decode_handle(handle: u32) -> Option<ResourceId> {
    match handle.checked_sub(1) {
        Some(id) => Some(ResourceId(id)),
        None => None,
    }
}

/// Allocates a streaming HTTP/1.1 parser resource and returns a non-zero handle
/// (`ResourceId.0 + 1`) so callers can treat `0` as an invalid/released handle.
#[op2]
fn op_http_parser_new(
    state: &mut OpState,
    #[smi] parser_type: u32,
    max_header_size: Option<u32>,
) -> u32 {
    let Some(kind) = ParserType::from_u32(parser_type) else {
        return 0;
    };
    let limit = max_header_size.filter(|&n| n > 0).map(|n| n as usize);
    let rid = state.insert_resource(HttpParser::new(kind, limit));
    rid.0.saturating_add(1)
}

/// Releases an HTTP/1.1 parser resource.
#[op2]
fn op_http_parser_free(state: &mut OpState, #[smi] handle: u32) {
    if let Some(rid) = decode_handle(handle) {
        let _ = state.remove_resource(rid);
    }
}

/// Resets an existing HTTP/1.1 parser resource for reuse (`reinitialize`).
#[op2]
fn op_http_parser_reset(
    state: &mut OpState,
    #[smi] handle: u32,
    #[smi] parser_type: u32,
    max_header_size: Option<u32>,
) -> u32 {
    let Some(rid) = decode_handle(handle) else {
        return ErrorCode::Internal.as_u32();
    };
    let Some(kind) = ParserType::from_u32(parser_type) else {
        return ErrorCode::Internal.as_u32();
    };
    let Some(parser) = state.get_resource_mut::<HttpParser>(rid) else {
        return ErrorCode::Internal.as_u32();
    };
    let limit = max_header_size.filter(|&n| n > 0).map(|n| n as usize);
    parser.reset(kind, limit);
    ErrorCode::Ok.as_u32()
}

/// Feeds `input[offset..]` into the incremental HTTP/1.1 parser, writing compact
/// native-endian `u32` event records into `out` and returning the step status code.
#[op2]
fn op_http_parser_execute(
    state: &mut OpState,
    #[smi] handle: u32,
    #[buffer] input: &[u8],
    #[smi] offset: u32,
    #[smi] headers_action: i32,
    #[buffer] out: &mut [u8],
) -> u32 {
    let Some(rid) = decode_handle(handle) else {
        return ErrorCode::Internal.as_u32();
    };
    let Some(parser) = state.get_resource_mut::<HttpParser>(rid) else {
        return ErrorCode::Internal.as_u32();
    };
    parser.execute(input, offset as usize, headers_action, out)
}

/// Signals stream EOF to the HTTP/1.1 parser.
#[op2]
fn op_http_parser_finish(state: &mut OpState, #[smi] handle: u32) -> u32 {
    let Some(rid) = decode_handle(handle) else {
        return ErrorCode::Internal.as_u32();
    };
    let Some(parser) = state.get_resource_mut::<HttpParser>(rid) else {
        return ErrorCode::Internal.as_u32();
    };
    parser.finish()
}

/// Marks the parser paused, optionally rolling back to a mid-batch body boundary.
#[op2]
fn op_http_parser_pause(
    state: &mut OpState,
    #[smi] handle: u32,
    #[smi] state_tag: u32,
    rem_lo: u32,
    rem_hi: u32,
) {
    let Some(rid) = decode_handle(handle) else {
        return;
    };
    if let Some(parser) = state.get_resource_mut::<HttpParser>(rid) {
        let remaining = u64::from(rem_lo) | (u64::from(rem_hi) << 32);
        parser.pause(state_tag, remaining);
    }
}

/// Resumes a paused HTTP/1.1 parser.
#[op2]
fn op_http_parser_resume(state: &mut OpState, #[smi] handle: u32) -> u32 {
    let Some(rid) = decode_handle(handle) else {
        return ErrorCode::Internal.as_u32();
    };
    let Some(parser) = state.get_resource_mut::<HttpParser>(rid) else {
        return ErrorCode::Internal.as_u32();
    };
    parser.resume()
}

/// Returns the buffered head or trailer bytes referenced by `SRC_BUFFERED` events.
/// Never called on the fast path when headers/trailers arrive within a single chunk.
#[op2]
#[buffer]
fn op_http_parser_buffered(state: &OpState, #[smi] handle: u32) -> Vec<u8> {
    let Some(rid) = decode_handle(handle) else {
        return Vec::new();
    };
    state
        .get_resource::<HttpParser>(rid)
        .map_or_else(Vec::new, |parser| parser.buffered().to_vec())
}

/// Returns the human-readable reason for the parser's last error.
#[op2]
#[string]
fn op_http_parser_error_reason(state: &OpState, #[smi] handle: u32) -> String {
    let Some(rid) = decode_handle(handle) else {
        return String::from("invalid parser handle");
    };
    state
        .get_resource::<HttpParser>(rid)
        .map_or_else(String::new, |parser| parser.error_reason().to_owned())
}

/// Applies a 4-byte RFC 6455 WebSocket XOR mask across `source[..length]` into
/// `output[offset..offset + length]`, processing 8 bytes at a time via `u64` words.
#[op2]
fn op_http_websocket_mask(
    #[buffer] source: &[u8],
    #[buffer] output: &mut [u8],
    offset: u32,
    length: u32,
    mask: u32,
) {
    let offset = offset as usize;
    let length = length as usize;
    let Some(src) = source.get(..length) else {
        return;
    };
    let Some(end) = offset.checked_add(length) else {
        return;
    };
    let Some(dst) = output.get_mut(offset..end) else {
        return;
    };
    let mask_bytes = mask.to_le_bytes();
    let mask64 = u64::from_ne_bytes([
        mask_bytes[0],
        mask_bytes[1],
        mask_bytes[2],
        mask_bytes[3],
        mask_bytes[0],
        mask_bytes[1],
        mask_bytes[2],
        mask_bytes[3],
    ]);

    let mut index = 0usize;
    let chunks = length / 8;
    for chunk in 0..chunks {
        let pos = chunk * 8;
        let word = u64::from_ne_bytes(src[pos..pos + 8].try_into().expect("8-byte slice"));
        dst[pos..pos + 8].copy_from_slice(&(word ^ mask64).to_ne_bytes());
        index = pos + 8;
    }
    while index < length {
        dst[index] = src[index] ^ mask_bytes[index & 3];
        index += 1;
    }
}

/// Unmasks a WebSocket payload buffer in place using 8-byte `u64` word XOR.
#[op2]
fn op_http_websocket_unmask(#[buffer] buffer: &mut [u8], mask: u32) {
    let length = buffer.len();
    let mask_bytes = mask.to_le_bytes();
    let mask64 = u64::from_ne_bytes([
        mask_bytes[0],
        mask_bytes[1],
        mask_bytes[2],
        mask_bytes[3],
        mask_bytes[0],
        mask_bytes[1],
        mask_bytes[2],
        mask_bytes[3],
    ]);

    let mut index = 0usize;
    let chunks = length / 8;
    for chunk in 0..chunks {
        let pos = chunk * 8;
        let word = u64::from_ne_bytes(buffer[pos..pos + 8].try_into().expect("8-byte slice"));
        buffer[pos..pos + 8].copy_from_slice(&(word ^ mask64).to_ne_bytes());
        index = pos + 8;
    }
    while index < length {
        buffer[index] ^= mask_bytes[index & 3];
        index += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::parser::{
        EV_BODY, EV_HEADERS_BLOCK, EV_HEADERS_COMPLETE, EV_MESSAGE_BEGIN, EV_MESSAGE_COMPLETE,
        EV_REQUEST_LINE, EV_STATUS_LINE, EV_TRAILER, FINISH_COMPLETE, FINISH_OK,
        HEADERS_FLAG_KEEP_ALIVE, HEADERS_FLAG_UPGRADE, PAUSE_KEEP_CURRENT, SRC_CHUNK,
        STATUS_GROW_OUT, STATUS_HEADERS_COMPLETE, STATUS_MORE, STATUS_OK, STATUS_PAUSED,
        STATUS_PAUSED_UPGRADE, TAPE_HEADER_WORDS,
    };

    #[derive(Debug, Default, PartialEq, Eq)]
    struct ParsedMessage {
        method: Vec<u8>,
        url: Vec<u8>,
        status_code: u16,
        reason: Vec<u8>,
        major: u8,
        minor: u8,
        upgrade: bool,
        keep_alive: bool,
        headers: Vec<(Vec<u8>, Vec<u8>)>,
        body: Vec<u8>,
        trailers: Vec<(Vec<u8>, Vec<u8>)>,
        begins: usize,
        completes: usize,
    }

    fn read_u32(buf: &[u8], slot: usize) -> u32 {
        let offset = slot * 4;
        u32::from_ne_bytes(buf[offset..offset + 4].try_into().expect("u32 slot"))
    }

    struct TestDriver {
        parser: HttpParser,
        out: Vec<u8>,
        messages: Vec<ParsedMessage>,
        current: ParsedMessage,
        in_message: bool,
    }

    impl TestDriver {
        fn new(parser_type: ParserType, max_header_size: Option<usize>) -> Self {
            Self::with_tape_words(parser_type, max_header_size, 512)
        }

        fn with_tape_words(
            parser_type: ParserType,
            max_header_size: Option<usize>,
            tape_words: usize,
        ) -> Self {
            Self {
                parser: HttpParser::new(parser_type, max_header_size),
                out: vec![0u8; tape_words * 4],
                messages: Vec::new(),
                current: ParsedMessage::default(),
                in_message: false,
            }
        }

        fn slice_from(&self, chunk: &[u8], src_flag: u32, start: usize, end: usize) -> Vec<u8> {
            let src = if src_flag == SRC_CHUNK {
                chunk
            } else {
                self.parser.buffered()
            };
            src[start..end].to_vec()
        }

        fn read_next(&self, cursor: &mut usize) -> u32 {
            let val = read_u32(&self.out, *cursor);
            *cursor += 1;
            val
        }

        fn dispatch_event(
            &mut self,
            chunk: &[u8],
            cursor: &mut usize,
            next_action: &mut i32,
            on_headers: &mut impl FnMut(&ParsedMessage) -> i32,
            on_body_pause: &mut impl FnMut(&[u8]) -> bool,
        ) -> Option<usize> {
            match self.read_next(cursor) {
                EV_MESSAGE_BEGIN => {
                    self.current = ParsedMessage::default();
                    self.current.begins += 1;
                    self.in_message = true;
                }
                EV_REQUEST_LINE => {
                    let f = self.read_next(cursor);
                    let (ms, me) = (
                        self.read_next(cursor) as usize,
                        self.read_next(cursor) as usize,
                    );
                    let (us, ue) = (
                        self.read_next(cursor) as usize,
                        self.read_next(cursor) as usize,
                    );
                    self.current.method = self.slice_from(chunk, f, ms, me);
                    self.current.url = self.slice_from(chunk, f, us, ue);
                }
                EV_STATUS_LINE => {
                    let f = self.read_next(cursor);
                    let code = self.read_next(cursor);
                    let (rs, re) = (
                        self.read_next(cursor) as usize,
                        self.read_next(cursor) as usize,
                    );
                    self.current.status_code = u16::try_from(code).expect("status code");
                    if re > rs {
                        self.current.reason = self.slice_from(chunk, f, rs, re);
                    }
                }
                EV_HEADERS_BLOCK => {
                    let f = self.read_next(cursor);
                    let count = self.read_next(cursor) as usize;
                    for _ in 0..count {
                        let (ns, ne) = (
                            self.read_next(cursor) as usize,
                            self.read_next(cursor) as usize,
                        );
                        let (vs, ve) = (
                            self.read_next(cursor) as usize,
                            self.read_next(cursor) as usize,
                        );
                        let name = self.slice_from(chunk, f, ns, ne);
                        let value = self.slice_from(chunk, f, vs, ve);
                        self.current.headers.push((name, value));
                    }
                }
                EV_HEADERS_COMPLETE => {
                    let code = self.read_next(cursor);
                    let ver = self.read_next(cursor);
                    let flags = self.read_next(cursor);
                    self.current.status_code = u16::try_from(code).expect("status code");
                    self.current.major = u8::try_from(ver >> 8).expect("major");
                    self.current.minor = u8::try_from(ver & 0xff).expect("minor");
                    self.current.upgrade = (flags & HEADERS_FLAG_UPGRADE) != 0;
                    self.current.keep_alive = (flags & HEADERS_FLAG_KEEP_ALIVE) != 0;
                    *next_action = on_headers(&self.current);
                }
                EV_BODY => {
                    let bs = self.read_next(cursor) as usize;
                    let be = self.read_next(cursor) as usize;
                    let pause_state = self.read_next(cursor);
                    let rem_lo = self.read_next(cursor);
                    let rem_hi = self.read_next(cursor);
                    let piece = &chunk[bs..be];
                    self.current.body.extend_from_slice(piece);
                    if on_body_pause(piece) {
                        let rem = u64::from(rem_lo) | (u64::from(rem_hi) << 32);
                        self.parser.pause(pause_state, rem);
                        return Some(be);
                    }
                }
                EV_TRAILER => {
                    let f = self.read_next(cursor);
                    let (ns, ne) = (
                        self.read_next(cursor) as usize,
                        self.read_next(cursor) as usize,
                    );
                    let (vs, ve) = (
                        self.read_next(cursor) as usize,
                        self.read_next(cursor) as usize,
                    );
                    let name = self.slice_from(chunk, f, ns, ne);
                    let value = self.slice_from(chunk, f, vs, ve);
                    self.current.trailers.push((name, value));
                }
                EV_MESSAGE_COMPLETE => {
                    let _ = self.read_next(cursor);
                    self.current.completes += 1;
                    self.messages.push(std::mem::take(&mut self.current));
                    self.in_message = false;
                }
                other => panic!("unexpected tape event {other}"),
            }
            None
        }

        fn feed_with(
            &mut self,
            chunk: &[u8],
            mut on_headers: impl FnMut(&ParsedMessage) -> i32,
            mut on_body_pause: impl FnMut(&[u8]) -> bool,
        ) -> (u32, usize) {
            let mut offset = 0usize;
            let mut action = 0i32;
            loop {
                let status = self.parser.execute(chunk, offset, action, &mut self.out);
                offset = read_u32(&self.out, 0) as usize;
                if status == STATUS_GROW_OUT {
                    let needed = read_u32(&self.out, 1) as usize;
                    self.out.resize(needed * 4, 0);
                    continue;
                }
                let end = read_u32(&self.out, 1) as usize;
                let mut cursor = TAPE_HEADER_WORDS;
                let mut next_action = 0i32;
                action = 0;

                while cursor < end {
                    if let Some(paused_at) = self.dispatch_event(
                        chunk,
                        &mut cursor,
                        &mut next_action,
                        &mut on_headers,
                        &mut on_body_pause,
                    ) {
                        return (STATUS_PAUSED, paused_at);
                    }
                }

                if status == STATUS_HEADERS_COMPLETE {
                    action = next_action;
                    continue;
                }
                if status == STATUS_MORE {
                    continue;
                }
                return (status, offset);
            }
        }

        fn feed(&mut self, chunk: &[u8]) -> (u32, usize) {
            self.feed_with(chunk, |_| 0, |_| false)
        }

        fn finish(&mut self) -> u32 {
            let outcome = self.parser.finish();
            if outcome == FINISH_COMPLETE {
                self.current.completes += 1;
                self.messages.push(std::mem::take(&mut self.current));
                self.in_message = false;
            }
            outcome
        }
    }

    #[test]
    fn request_and_response_basic_and_latin1_reason() {
        let mut req = TestDriver::new(ParserType::Request, Some(16 * 1024));
        let (st, pos) = req.feed(
            b"\r\nPOST /submit?a=1 HTTP/1.1\r\nHost: example.com\r\nX-Empty:   \r\nX-Trim:\tval\t \r\nContent-Length: 5\r\n\r\nhello",
        );
        assert_eq!(st, STATUS_OK);
        assert_eq!(pos, 102);
        assert_eq!(req.messages.len(), 1);
        let msg = &req.messages[0];
        assert_eq!(msg.method, b"POST");
        assert_eq!(msg.url, b"/submit?a=1");
        assert_eq!((msg.major, msg.minor), (1, 1));
        assert!(msg.keep_alive);
        assert!(!msg.upgrade);
        assert_eq!(msg.headers[1], (b"X-Empty".to_vec(), Vec::new()));
        assert_eq!(msg.headers[2], (b"X-Trim".to_vec(), b"val".to_vec()));
        assert_eq!(msg.body, b"hello");
        assert_eq!((msg.begins, msg.completes), (1, 1));

        // Non-ASCII Latin-1 reason phrase and empty reason phrase on responses.
        let mut res = TestDriver::new(ParserType::Response, Some(16 * 1024));
        let raw = b"HTTP/1.0 200 Caf\xe9\r\nConnection: keep-alive\r\nContent-Length: 0\r\n\r\nHTTP/1.1 200\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let (st, pos) = res.feed(raw);
        assert_eq!(st, STATUS_OK);
        assert_eq!(pos, raw.len());
        assert_eq!(res.messages.len(), 2);
        assert_eq!(res.messages[0].status_code, 200);
        assert_eq!(res.messages[0].reason, b"Caf\xe9");
        assert_eq!((res.messages[0].major, res.messages[0].minor), (1, 0));
        assert!(res.messages[0].keep_alive);
        assert_eq!(res.messages[0].body, b"");
        assert_eq!(res.messages[1].status_code, 200);
        assert_eq!(res.messages[1].reason, b"");
        assert!(!res.messages[1].keep_alive);
        assert_eq!(res.messages[1].body, b"ok");
    }

    #[test]
    fn many_headers_and_tape_growth_single_and_split() {
        let mut raw = b"GET /many HTTP/1.1\r\n".to_vec();
        for idx in 0..120 {
            raw.extend_from_slice(format!("X-Header-{idx}: value-{idx}\r\n").as_bytes());
        }
        raw.extend_from_slice(b"\r\n");

        // Tiny initial tape (32 words) forces STATUS_GROW_OUT + dynamic >64 header storage.
        let mut single = TestDriver::with_tape_words(ParserType::Request, Some(64 * 1024), 32);
        let (st, pos) = single.feed(&raw);
        assert_eq!(st, STATUS_OK);
        assert_eq!(pos, raw.len());
        assert_eq!(single.messages.len(), 1);
        assert_eq!(single.messages[0].headers.len(), 120);
        assert_eq!(
            single.messages[0].headers[119],
            (b"X-Header-119".to_vec(), b"value-119".to_vec())
        );

        // Same head split across chunks + trailing body in chunk 2.
        let mut with_body = raw;
        with_body.splice(
            with_body.len() - 2..with_body.len() - 2,
            b"Content-Length: 4\r\n".iter().copied(),
        );
        with_body.extend_from_slice(b"BODY");
        let split_at = 40;
        let mut split = TestDriver::with_tape_words(ParserType::Request, Some(64 * 1024), 32);
        assert_eq!(split.feed(&with_body[..split_at]).0, STATUS_OK);
        let (st, pos) = split.feed(&with_body[split_at..]);
        assert_eq!(st, STATUS_OK);
        assert_eq!(pos, with_body.len() - split_at);
        assert_eq!(split.messages.len(), 1);
        assert_eq!(split.messages[0].headers.len(), 121);
        assert_eq!(split.messages[0].body, b"BODY");
    }

    #[test]
    fn chunked_framing_extensions_and_trailers() {
        let wire = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Transfer-Encoding: gzip, chunked\r\n",
            "Trailer: X-Checksum, X-Time\r\n",
            "\r\n",
            "5;ext=1;foo=\"bar\"\r\nhello\r\n",
            "1\r\n \r\n",
            "0A\r\nworld12345\r\n",
            "0;last=yes\r\n",
            "X-Checksum: \tabc123 \r\n",
            "X-Time: 42\r\n",
            "\r\n",
        );

        let mut single = TestDriver::new(ParserType::Response, Some(16 * 1024));
        let (st, pos) = single.feed(wire.as_bytes());
        assert_eq!(st, STATUS_OK);
        assert_eq!(pos, wire.len());
        assert_eq!(single.messages.len(), 1);
        let msg = &single.messages[0];
        assert_eq!(msg.body, b"hello world12345");
        assert_eq!(
            msg.trailers,
            vec![
                (b"X-Checksum".to_vec(), b"abc123".to_vec()),
                (b"X-Time".to_vec(), b"42".to_vec()),
            ]
        );

        // Byte-by-byte streaming MUST produce identical result (split CRLF everywhere).
        let mut streamed = TestDriver::new(ParserType::Response, Some(16 * 1024));
        for byte in wire.as_bytes() {
            let (st, pos) = streamed.feed(std::slice::from_ref(byte));
            assert_eq!(st, STATUS_OK);
            assert_eq!(pos, 1);
        }
        assert_eq!(streamed.messages, single.messages);
    }

    #[test]
    fn split_crlf_and_buffered_plus_inline_trailers() {
        let mut drv = TestDriver::new(ParserType::Request, Some(16 * 1024));
        let chunks: &[&[u8]] = &[
            b"POST /up HTTP/1.1\r",
            b"\nHost: a\r\nTransfer-",
            b"Encoding: chunked\r\n\r",
            b"\n4\r",
            b"\npart\r",
            b"\n0\r",
            b"\nX-Split-",
            b"One: 1\r\nX-Inline-Two: 2\r\nX-Split-Three: ",
            b"3\r\n\r",
            b"\n",
        ];
        for piece in chunks {
            let (st, pos) = drv.feed(piece);
            assert_eq!(st, STATUS_OK);
            assert_eq!(pos, piece.len());
        }
        assert_eq!(drv.messages.len(), 1);
        let msg = &drv.messages[0];
        assert_eq!(msg.body, b"part");
        assert_eq!(
            msg.trailers,
            vec![
                (b"X-Split-One".to_vec(), b"1".to_vec()),
                (b"X-Inline-Two".to_vec(), b"2".to_vec()),
                (b"X-Split-Three".to_vec(), b"3".to_vec()),
            ]
        );
    }

    #[test]
    fn pipelined_requests_and_reinitialize() {
        let wire = concat!(
            "GET /one HTTP/1.1\r\nHost: x\r\n\r\n",
            "POST /two HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nabc",
            "POST /three HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n",
        );
        let mut drv = TestDriver::new(ParserType::Request, Some(16 * 1024));
        let (st, pos) = drv.feed(wire.as_bytes());
        assert_eq!(st, STATUS_OK);
        assert_eq!(pos, wire.len());
        assert_eq!(drv.messages.len(), 3);
        assert_eq!(drv.messages[0].url, b"/one");
        assert_eq!(drv.messages[0].body, b"");
        assert_eq!(drv.messages[1].url, b"/two");
        assert_eq!(drv.messages[1].body, b"abc");
        assert_eq!(drv.messages[2].url, b"/three");
        assert_eq!(drv.messages[2].body, b"hi");

        // Reinitialize the same parser from Request -> Response.
        drv.parser.reset(ParserType::Response, Some(16 * 1024));
        drv.messages.clear();
        let (st, _) = drv.feed(b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok");
        assert_eq!(st, STATUS_OK);
        assert_eq!(drv.messages.len(), 1);
        assert_eq!(drv.messages[0].status_code, 201);
        assert_eq!(drv.messages[0].body, b"ok");
    }

    #[test]
    fn informational_1xx_204_304_and_head_responses() {
        let wire = concat!(
            "HTTP/1.1 100 Continue\r\n\r\n",
            "HTTP/1.1 103 Early Hints\r\nLink: </a.css>; rel=preload\r\n\r\n",
            "HTTP/1.1 204 No Content\r\nContent-Length: 99\r\n\r\n",
            "HTTP/1.1 304 Not Modified\r\nContent-Length: 42\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n", // HEAD (skip body via action=1)
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n", // HEAD chunked (skip body)
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\ndone",
        );
        let mut drv = TestDriver::new(ParserType::Response, Some(16 * 1024));
        let mut seen_200 = 0usize;
        let (st, pos) = drv.feed_with(
            wire.as_bytes(),
            |msg| {
                if msg.status_code == 200 {
                    seen_200 += 1;
                    if seen_200 <= 2 {
                        return 1; // HEAD skip-body
                    }
                }
                0
            },
            |_| false,
        );
        assert_eq!(st, STATUS_OK);
        assert_eq!(pos, wire.len());
        assert_eq!(drv.messages.len(), 7);
        assert_eq!(
            drv.messages
                .iter()
                .map(|m| m.status_code)
                .collect::<Vec<_>>(),
            vec![100, 103, 204, 304, 200, 200, 200]
        );
        for msg in &drv.messages[..6] {
            assert_eq!(msg.body, b"");
        }
        assert_eq!(drv.messages[6].body, b"done");
    }

    #[test]
    fn upgrade_and_connect_pause_with_trailing_bytes() {
        // 101 Switching Protocols response
        let mut res = TestDriver::new(ParserType::Response, Some(16 * 1024));
        let wire = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n\x81\x02hi";
        let (st, pos) = res.feed_with(
            wire,
            |msg| {
                assert!(msg.upgrade);
                assert_eq!(msg.status_code, 101);
                2
            },
            |_| false,
        );
        assert_eq!(st, STATUS_PAUSED_UPGRADE);
        assert_eq!(&wire[pos..], b"\x81\x02hi");
        assert_eq!(res.finish(), FINISH_OK);

        // CONNECT request sets upgrade=true and yields trailing tunnel bytes.
        let mut req = TestDriver::new(ParserType::Request, Some(16 * 1024));
        let connect =
            b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\nTLS_CLIENT_HELLO";
        let (st, pos) = req.feed_with(
            connect,
            |msg| {
                assert_eq!(msg.method, b"CONNECT");
                assert!(msg.upgrade);
                2
            },
            |_| false,
        );
        assert_eq!(st, STATUS_PAUSED_UPGRADE);
        assert_eq!(&connect[pos..], b"TLS_CLIENT_HELLO");
    }

    #[test]
    fn pause_resume_mid_batch_chunked_and_last_byte_fixed() {
        // Multi-chunk body in one buffer where caller pauses after first chunk, unshifts
        // remaining bytes, resumes, and re-feeds (exact undici backpressure flow).
        let wire = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nfirst\r\n6\r\nsecond\r\n0\r\n\r\n";
        let mut drv = TestDriver::new(ParserType::Response, Some(16 * 1024));
        let mut paused_once = false;
        let (st, pos) = drv.feed_with(
            wire,
            |_| 0,
            |_| {
                if paused_once {
                    false
                } else {
                    paused_once = true;
                    true
                }
            },
        );
        assert_eq!(st, STATUS_PAUSED);
        assert_eq!(&wire[pos..], b"\r\n6\r\nsecond\r\n0\r\n\r\n");
        assert_eq!(drv.current.body, b"first");
        assert_eq!(drv.parser.resume(), ErrorCode::Ok.as_u32());
        let (st, pos2) = drv.feed(&wire[pos..]);
        assert_eq!(st, STATUS_OK);
        assert_eq!(pos2, wire.len() - pos);
        assert_eq!(drv.messages.len(), 1);
        assert_eq!(drv.messages[0].body, b"firstsecond");

        // Pause on the VERY LAST byte of a fixed-length body, then resume with empty buffer.
        let fixed = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nDATA";
        let mut drv2 = TestDriver::new(ParserType::Response, Some(16 * 1024));
        let (st, pos) = drv2.feed_with(fixed, |_| 0, |_| true);
        assert_eq!(st, STATUS_PAUSED);
        assert_eq!(pos, fixed.len());
        assert_eq!(drv2.messages.len(), 0);
        assert_eq!(drv2.parser.resume(), ErrorCode::Ok.as_u32());
        let (st, _) = drv2.feed(b"");
        assert_eq!(st, STATUS_OK);
        assert_eq!(drv2.messages.len(), 1);
        assert_eq!(drv2.messages[0].body, b"DATA");

        // Pause on headersComplete (`action = 21`) and explicit pause().
        let mut drv3 = TestDriver::new(ParserType::Response, Some(16 * 1024));
        let (st, pos) = drv3.feed_with(fixed, |_| i32::try_from(STATUS_PAUSED).unwrap(), |_| false);
        assert_eq!(st, STATUS_PAUSED);
        assert_eq!(&fixed[pos..], b"DATA");
        drv3.parser.pause(PAUSE_KEEP_CURRENT, 0);
        assert_eq!(drv3.feed(&fixed[pos..]).0, STATUS_PAUSED);
        assert_eq!(drv3.parser.resume(), ErrorCode::Ok.as_u32());
        assert_eq!(drv3.feed(&fixed[pos..]).0, STATUS_OK);
        assert_eq!(drv3.messages[0].body, b"DATA");
    }

    #[test]
    fn eof_body_and_invalid_eof_states() {
        let mut eof = TestDriver::new(ParserType::Response, Some(16 * 1024));
        assert_eq!(eof.feed(b"HTTP/1.0 200 OK\r\n\r\npart1").0, STATUS_OK);
        assert_eq!(eof.feed(b"part2").0, STATUS_OK);
        assert_eq!(eof.messages.len(), 0);
        assert_eq!(eof.finish(), FINISH_COMPLETE);
        assert_eq!(eof.messages.len(), 1);
        assert_eq!(eof.messages[0].body, b"part1part2");
        assert_eq!(eof.finish(), FINISH_OK);

        let truncated_cases: &[&[u8]] = &[
            b"GET /partial HTTP/1.1\r\nHost: a",
            b"POST / HTTP/1.1\r\nContent-Length: 5\r\n\r\nab",
            b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nabc",
            b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Tr: 1\r\n",
        ];
        for case in truncated_cases {
            let mut drv = TestDriver::new(ParserType::Request, Some(16 * 1024));
            assert_eq!(drv.feed(case).0, STATUS_OK);
            assert_eq!(drv.finish(), ErrorCode::InvalidEofState.as_u32());
        }
    }

    #[test]
    fn max_header_size_enforcement() {
        let head = b"GET / HTTP/1.1\r\nHost: example.com\r\n\r\n";
        let exact = head.len();

        // Exact limit passes (even when followed by a much larger body).
        let mut ok_wire = b"POST / HTTP/1.1\r\nContent-Length: 100\r\n\r\n".to_vec();
        let ok_limit = ok_wire.len();
        ok_wire.extend_from_slice(&[b'x'; 100]);
        let mut ok_drv = TestDriver::new(ParserType::Request, Some(ok_limit));
        assert_eq!(ok_drv.feed(&ok_wire).0, STATUS_OK);
        assert_eq!(ok_drv.messages[0].body.len(), 100);

        // Single-chunk head exceeding limit by 1 byte fails immediately.
        let mut over = TestDriver::new(ParserType::Request, Some(exact - 1));
        assert_eq!(over.feed(head).0, ErrorCode::HeaderOverflow.as_u32());
        assert!(
            over.parser
                .error_reason()
                .contains(&(exact - 1).to_string())
        );

        // Split partial head fails before `\r\n\r\n` arrives.
        let mut slow = TestDriver::new(ParserType::Request, Some(32));
        assert_eq!(slow.feed(b"GET / HTTP/1.1\r\nHost: ").0, STATUS_OK);
        assert_eq!(
            slow.feed(b"0123456789abcdef").0,
            ErrorCode::HeaderOverflow.as_u32()
        );

        // Oversized chunked trailers also trigger HeaderOverflow.
        let mut tr = TestDriver::new(ParserType::Request, Some(64));
        let req = b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nX-Big: ";
        assert_eq!(tr.feed(req).0, STATUS_OK);
        assert_eq!(tr.feed(&[b'a'; 70]).0, ErrorCode::HeaderOverflow.as_u32());
    }

    fn assert_rejected_requests(cases: &[(&[u8], ErrorCode)]) {
        for &(input, expected) in cases {
            let mut drv = TestDriver::new(ParserType::Request, Some(16 * 1024));
            let (st, _) = drv.feed(input);
            assert_eq!(
                st,
                expected.as_u32(),
                "input {:?} expected {:?} ({}) got {} ({:?})",
                String::from_utf8_lossy(input),
                expected,
                expected.as_u32(),
                st,
                drv.parser.error_reason(),
            );
        }
    }

    #[test]
    fn request_smuggling_rejection() {
        assert_rejected_requests(&[
            // Transfer-Encoding + Content-Length ambiguity (both orders)
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n",
                ErrorCode::UnexpectedContentLength,
            ),
            (
                b"POST / HTTP/1.1\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n",
                ErrorCode::UnexpectedContentLength,
            ),
            // Conflicting duplicate Content-Length (separate headers & comma-separated)
            (
                b"POST / HTTP/1.1\r\nContent-Length: 5\r\nContent-Length: 10\r\n\r\n",
                ErrorCode::InvalidContentLength,
            ),
            (
                b"POST / HTTP/1.1\r\nContent-Length: 5, 10\r\n\r\n",
                ErrorCode::InvalidContentLength,
            ),
            // Invalid Content-Length syntax
            (
                b"POST / HTTP/1.1\r\nContent-Length: \r\n\r\n",
                ErrorCode::InvalidContentLength,
            ),
            (
                b"POST / HTTP/1.1\r\nContent-Length: +5\r\n\r\n",
                ErrorCode::InvalidContentLength,
            ),
            (
                b"POST / HTTP/1.1\r\nContent-Length: -5\r\n\r\n",
                ErrorCode::InvalidContentLength,
            ),
            (
                b"POST / HTTP/1.1\r\nContent-Length: 5 5\r\n\r\n",
                ErrorCode::InvalidContentLength,
            ),
            // Invalid Transfer-Encoding smuggling vectors
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked, chunked\r\n\r\n",
                ErrorCode::InvalidTransferEncoding,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked, gzip\r\n\r\n",
                ErrorCode::InvalidTransferEncoding,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: gzip\r\n\r\n",
                ErrorCode::InvalidTransferEncoding,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: xchunked\r\n\r\n",
                ErrorCode::InvalidTransferEncoding,
            ),
            (
                b"POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n",
                ErrorCode::InvalidTransferEncoding,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: \r\n\r\n",
                ErrorCode::InvalidTransferEncoding,
            ),
        ]);

        // Identical duplicate Content-Length values are accepted per RFC 9110 §8.6.
        let mut dup_ok = TestDriver::new(ParserType::Request, Some(16 * 1024));
        let (st, _) = dup_ok
            .feed(b"POST / HTTP/1.1\r\nContent-Length: 4\r\nContent-Length: 4, 4\r\n\r\ntest");
        assert_eq!(st, STATUS_OK);
        assert_eq!(dup_ok.messages[0].body, b"test");
    }

    #[test]
    fn malformed_headers_and_chunked_rejection() {
        assert_rejected_requests(&[
            // Header name / obs-fold / space-before-colon / CR-LF-NUL injection
            (
                b"GET / HTTP/1.1\r\nHost : example.com\r\n\r\n",
                ErrorCode::InvalidHeaderToken,
            ),
            (
                b"GET / HTTP/1.1\r\n folded: 1\r\n\r\n",
                ErrorCode::InvalidHeaderToken,
            ),
            (
                b"GET / HTTP/1.1\r\nBad(Name): 1\r\n\r\n",
                ErrorCode::InvalidHeaderToken,
            ),
            (
                b"GET / HTTP/1.1\r\nX-Nul: a\x00b\r\n\r\n",
                ErrorCode::InvalidHeaderToken,
            ),
            (
                b"GET / HTTP/1.1\r\nX-Cr: a\rb\r\n\r\n",
                ErrorCode::InvalidHeaderToken,
            ),
            // Bare leading CR / bare leading LF
            (b"\rGET / HTTP/1.1\r\n\r\n", ErrorCode::LfExpected),
            (b"\nGET / HTTP/1.1\r\n\r\n", ErrorCode::CrExpected),
            // Bare-LF smuggling vectors in request line, header split, and head terminator
            (b"GET / HTTP/1.1\nHost: a\n\n", ErrorCode::CrExpected),
            (
                b"GET / HTTP/1.1\r\nX-Foo: a\nTransfer-Encoding: chunked\r\n\r\n",
                ErrorCode::CrExpected,
            ),
            (b"GET / HTTP/1.1\r\nHost: a\r\n\n", ErrorCode::CrExpected),
            // Invalid version / method
            (b"GET / HTTP/2.0\r\n\r\n", ErrorCode::InvalidVersion),
            (b"G@T / HTTP/1.1\r\n\r\n", ErrorCode::InvalidMethod),
            // Chunked framing errors
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n 5\r\nhello\r\n0\r\n\r\n",
                ErrorCode::InvalidChunkSize,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n-5\r\nhello\r\n0\r\n\r\n",
                ErrorCode::InvalidChunkSize,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\nhello\r\n0\r\n\r\n",
                ErrorCode::CrExpected,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\n0\r\n\r\n",
                ErrorCode::CrExpected,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n1\r\na\rx0\r\n\r\n",
                ErrorCode::LfExpected,
            ),
            (
                b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\nBad Trailer: 1\r\n\r\n",
                ErrorCode::InvalidHeaderToken,
            ),
        ]);
    }

    #[test]
    fn bare_lf_split_and_response_rejection() {
        // Bare LF split across chunks in header smuggling vector.
        let mut split_hdr = TestDriver::new(ParserType::Request, Some(16 * 1024));
        assert_eq!(split_hdr.feed(b"GET / HTTP/1.1\r\nX-Foo: a").0, STATUS_OK);
        assert_eq!(
            split_hdr.feed(b"\nTransfer-Encoding: chunked\r\n\r\n").0,
            ErrorCode::CrExpected.as_u32()
        );

        // Bare LF terminator split across chunks (`\r\n` + `\n`).
        let mut split_term = TestDriver::new(ParserType::Request, Some(16 * 1024));
        assert_eq!(
            split_term.feed(b"GET / HTTP/1.1\r\nHost: a\r\n").0,
            STATUS_OK
        );
        assert_eq!(split_term.feed(b"\n").0, ErrorCode::CrExpected.as_u32());

        // Bare LF on response status line and headers.
        let mut res = TestDriver::new(ParserType::Response, Some(16 * 1024));
        assert_eq!(
            res.feed(b"HTTP/1.1 200 OK\nContent-Length: 0\r\n\r\n").0,
            ErrorCode::CrExpected.as_u32()
        );
    }

    #[test]
    fn op_state_resource_handle_encoding() {
        assert!(decode_handle(0).is_none());
        let mut state = OpState::default();
        let rid = state.insert_resource(HttpParser::new(ParserType::Request, Some(1024)));
        let handle = rid.0.saturating_add(1);
        assert!(handle >= 1);
        let decoded = decode_handle(handle).expect("non-zero handle");
        assert!(state.get_resource_mut::<HttpParser>(decoded).is_some());
        assert!(state.remove_resource(decoded));
        assert!(state.get_resource_mut::<HttpParser>(decoded).is_none());
    }
}
