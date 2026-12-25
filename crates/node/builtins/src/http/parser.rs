//! Incremental, streaming RFC 9112 / HTTP/1.1 parser built on `httparse`.
//!
//! Designed as a self-contained Rust state machine with zero engine dependencies so it
//! backs both `node:http` / `fetch` (via `ops.rs`) and future native Rust HTTP clients.

const MAX_STACK_HEADERS: usize = 64;
const MAX_DYNAMIC_HEADERS: usize = 4096;
const MAX_CHUNK_LINE_LEN: usize = 8192;
const MAX_SAFE_INTEGER: u64 = (1u64 << 53) - 1;

pub(super) const TAPE_HEADER_WORDS: usize = 4;

pub(super) const EV_MESSAGE_BEGIN: u32 = 1;
pub(super) const EV_REQUEST_LINE: u32 = 2;
pub(super) const EV_STATUS_LINE: u32 = 3;
pub(super) const EV_HEADERS_BLOCK: u32 = 4;
pub(super) const EV_HEADERS_COMPLETE: u32 = 5;
pub(super) const EV_BODY: u32 = 6;
pub(super) const EV_TRAILER: u32 = 7;
pub(super) const EV_MESSAGE_COMPLETE: u32 = 8;

pub(super) const SRC_CHUNK: u32 = 0;
pub(super) const SRC_BUFFERED: u32 = 1;

pub(super) const HEADERS_FLAG_UPGRADE: u32 = 1 << 0;
pub(super) const HEADERS_FLAG_KEEP_ALIVE: u32 = 1 << 1;

#[cfg(test)]
pub(super) const PAUSE_KEEP_CURRENT: u32 = 0;
pub(super) const PAUSE_START: u32 = 1;
pub(super) const PAUSE_BODY_LENGTH: u32 = 2;
pub(super) const PAUSE_CHUNK_DATA: u32 = 3;
pub(super) const PAUSE_CHUNK_CR: u32 = 4;
pub(super) const PAUSE_BODY_EOF: u32 = 5;

// Control statuses >= 100 are strictly disjoint from llhttp ErrorCode values (1..=39).
pub(super) const STATUS_OK: u32 = 0;
pub(super) const STATUS_PAUSED: u32 = 21;
pub(super) const STATUS_PAUSED_UPGRADE: u32 = 22;
pub(super) const STATUS_HEADERS_COMPLETE: u32 = 100;
pub(super) const STATUS_MORE: u32 = 101;
pub(super) const STATUS_GROW_OUT: u32 = 102;

pub(super) const FINISH_OK: u32 = 0;
pub(super) const FINISH_COMPLETE: u32 = 100;

/// HTTP/1.1 parser mode matching `llhttp` type constants.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ParserType {
    Request = 1,
    Response = 2,
}

impl ParserType {
    pub(super) const fn from_u32(value: u32) -> Option<Self> {
        match value {
            1 => Some(Self::Request),
            2 => Some(Self::Response),
            _ => None,
        }
    }
}

/// Numeric error codes aligned with `llhttp`'s `HPE_*` constants.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ErrorCode {
    Ok = 0,
    Internal = 1,
    LfExpected = 3,
    UnexpectedContentLength = 4,
    InvalidMethod = 6,
    InvalidConstant = 8,
    InvalidVersion = 9,
    InvalidHeaderToken = 10,
    InvalidContentLength = 11,
    InvalidChunkSize = 12,
    InvalidStatus = 13,
    InvalidEofState = 14,
    InvalidTransferEncoding = 15,
    CrExpected = 25,
    HeaderOverflow = 39,
}

impl ErrorCode {
    pub(super) const fn as_u32(self) -> u32 {
        self as u32
    }

    pub(super) const fn default_reason(self) -> &'static str {
        match self {
            Self::Ok => "",
            Self::Internal => "internal parser error",
            Self::LfExpected => "expected LF after CR",
            Self::UnexpectedContentLength => "unexpected Content-Length with Transfer-Encoding",
            Self::InvalidMethod => "invalid HTTP method or request line",
            Self::InvalidConstant => "invalid HTTP response line",
            Self::InvalidVersion => "invalid HTTP version",
            Self::InvalidHeaderToken => "invalid header token",
            Self::InvalidContentLength => "invalid Content-Length",
            Self::InvalidChunkSize => "invalid chunk size",
            Self::InvalidStatus => "invalid status code or reason phrase",
            Self::InvalidEofState => "unexpected EOF",
            Self::InvalidTransferEncoding => "invalid Transfer-Encoding",
            Self::CrExpected => "expected CR",
            Self::HeaderOverflow => "header size exceeds limit",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyPlan {
    None,
    Length(u64),
    Chunked,
    Eof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Start,
    StartLf,
    Head,
    AwaitHeadersAction(BodyPlan),
    BodyLength { remaining: u64 },
    BodyEof,
    ChunkSize,
    ChunkData { remaining: u64 },
    ChunkDataCr,
    ChunkDataLf,
    ChunkTrailers,
    PendingComplete,
    Upgraded,
    Error(ErrorCode),
}

/// Compact writer emitting native-endian `u32` event words into a caller-provided buffer.
struct TapeWriter<'a> {
    out: &'a mut [u8],
    cap: usize,
    len: usize,
}

impl<'a> TapeWriter<'a> {
    fn new(out: &'a mut [u8]) -> Self {
        let cap = out.len() / 4;
        Self {
            out,
            cap,
            len: TAPE_HEADER_WORDS.min(cap),
        }
    }

    const fn remaining(&self) -> usize {
        self.cap.saturating_sub(self.len)
    }

    const fn has_events(&self) -> bool {
        self.len > TAPE_HEADER_WORDS
    }

    #[inline]
    fn write_at(&mut self, slot: usize, value: u32) {
        let offset = slot * 4;
        self.out[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
    }

    #[inline]
    fn push(&mut self, value: u32) {
        let slot = self.len;
        self.write_at(slot, value);
        self.len = slot + 1;
    }

    fn finish(mut self, next_offset: usize, status: u32, extra: u32) -> u32 {
        if self.cap >= TAPE_HEADER_WORDS {
            let next_u32 = u32::try_from(next_offset).unwrap_or(u32::MAX);
            let end_word = if status == STATUS_GROW_OUT {
                extra
            } else {
                u32::try_from(self.len).unwrap_or(u32::MAX)
            };
            self.write_at(0, next_u32);
            self.write_at(1, end_word);
            self.write_at(2, status);
            self.write_at(3, extra);
        }
        status
    }
}

/// RFC 9110 `tchar` lookup table for HTTP token validation (methods, header names, TE tokens).
const TOKEN_TABLE: [bool; 256] = {
    let mut table = [false; 256];
    let bytes = b"!#$%&'*+-.^_`|~0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
    let mut i = 0;
    while i < bytes.len() {
        table[bytes[i] as usize] = true;
        i += 1;
    }
    table
};

#[inline]
const fn is_token_byte(byte: u8) -> bool {
    TOKEN_TABLE[byte as usize]
}

#[inline]
const fn is_header_value_byte(byte: u8) -> bool {
    byte == b'\t' || (byte >= 0x20 && byte != 0x7f)
}

#[inline]
fn trim_ows(mut value: &[u8]) -> &[u8] {
    while let Some(&first) = value.first() {
        if first == b' ' || first == b'\t' {
            value = &value[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = value.last() {
        if last == b' ' || last == b'\t' {
            value = &value[..value.len() - 1];
        } else {
            break;
        }
    }
    value
}

#[inline]
fn slice_bounds(base: usize, slice: &[u8]) -> Option<(u32, u32)> {
    if slice.is_empty() {
        return Some((0, 0));
    }
    let start = (slice.as_ptr() as usize).checked_sub(base)?;
    let end = start.checked_add(slice.len())?;
    Some((u32::try_from(start).ok()?, u32::try_from(end).ok()?))
}

fn parse_decimal_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.is_empty() {
        return None;
    }
    let mut total = 0u64;
    for &byte in bytes {
        if !byte.is_ascii_digit() {
            return None;
        }
        total = total.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
        if total > MAX_SAFE_INTEGER {
            return None;
        }
    }
    Some(total)
}

fn parse_content_length_header(value: &[u8], existing: &mut Option<u64>) -> Result<(), ErrorCode> {
    for part in value.split(|&byte| byte == b',') {
        let trimmed = trim_ows(part);
        let parsed = parse_decimal_u64(trimmed).ok_or(ErrorCode::InvalidContentLength)?;
        if let Some(prev) = *existing {
            if prev != parsed {
                return Err(ErrorCode::InvalidContentLength);
            }
        } else {
            *existing = Some(parsed);
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct HeaderFlags {
    bits: u8,
    content_length: Option<u64>,
}

impl HeaderFlags {
    const HAS_CONNECTION: u8 = 1 << 0;
    const CONN_CLOSE: u8 = 1 << 1;
    const CONN_KEEP_ALIVE: u8 = 1 << 2;
    const CONN_UPGRADE: u8 = 1 << 3;
    const HAS_UPGRADE: u8 = 1 << 4;
    const HAS_TE: u8 = 1 << 5;
    const TE_SEEN_CHUNKED: u8 = 1 << 6;
    const TE_LAST_CHUNKED: u8 = 1 << 7;

    const fn has(&self, mask: u8) -> bool {
        (self.bits & mask) != 0
    }

    fn parse_connection(&mut self, value: &[u8]) {
        self.bits |= Self::HAS_CONNECTION;
        for part in value.split(|&byte| byte == b',') {
            let token = trim_ows(part);
            if token.eq_ignore_ascii_case(b"close") {
                self.bits |= Self::CONN_CLOSE;
            } else if token.eq_ignore_ascii_case(b"keep-alive") {
                self.bits |= Self::CONN_KEEP_ALIVE;
            } else if token.eq_ignore_ascii_case(b"upgrade") {
                self.bits |= Self::CONN_UPGRADE;
            }
        }
    }

    fn parse_transfer_encoding(&mut self, value: &[u8]) -> Result<(), ErrorCode> {
        self.bits |= Self::HAS_TE;
        for part in value.split(|&byte| byte == b',') {
            let token = trim_ows(part);
            if token.is_empty() || !token.iter().copied().all(is_token_byte) {
                return Err(ErrorCode::InvalidTransferEncoding);
            }
            if self.has(Self::TE_SEEN_CHUNKED) {
                // RFC 9112 §6.3: chunked MUST only appear once and MUST be the final coding.
                return Err(ErrorCode::InvalidTransferEncoding);
            }
            if token.eq_ignore_ascii_case(b"chunked") {
                self.bits |= Self::TE_SEEN_CHUNKED | Self::TE_LAST_CHUNKED;
            } else {
                self.bits &= !Self::TE_LAST_CHUNKED;
            }
        }
        Ok(())
    }
}

/// Finds the number of bytes from `suffix` required to complete an HTTP header block
/// terminated by strict `\r\n\r\n` across the `prefix | suffix` seam.
fn find_head_end(prefix: &[u8], suffix: &[u8]) -> Option<usize> {
    let mut state: u8 = if prefix.ends_with(b"\r\n\r") {
        3
    } else if prefix.ends_with(b"\r\n") {
        2
    } else {
        u8::from(prefix.ends_with(b"\r"))
    };
    for (index, &byte) in suffix.iter().enumerate() {
        state = match (state, byte) {
            (3, b'\n') => return Some(index + 1),
            (1, b'\n') => 2,
            (2, b'\r') => 3,
            (_, b'\r') => 1,
            _ => 0,
        };
    }
    None
}

fn has_bare_lf(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .enumerate()
        .any(|(idx, &byte)| byte == b'\n' && (idx == 0 || bytes[idx - 1] != b'\r'))
}

const fn map_httparse_error(err: httparse::Error, parser_type: ParserType) -> ErrorCode {
    match err {
        httparse::Error::HeaderName
        | httparse::Error::HeaderValue
        | httparse::Error::TooManyHeaders => ErrorCode::InvalidHeaderToken,
        httparse::Error::NewLine => ErrorCode::LfExpected,
        httparse::Error::Status => ErrorCode::InvalidStatus,
        httparse::Error::Token => match parser_type {
            ParserType::Request => ErrorCode::InvalidMethod,
            ParserType::Response => ErrorCode::InvalidConstant,
        },
        httparse::Error::Version => ErrorCode::InvalidVersion,
    }
}

fn parse_chunk_size_line(line: &[u8]) -> Result<u64, ErrorCode> {
    let (hex_raw, ext) = line
        .iter()
        .position(|&byte| byte == b';')
        .map_or((line, None), |semi| {
            (&line[..semi], Some(&line[semi + 1..]))
        });
    if let Some(ext_bytes) = ext {
        for &byte in ext_bytes {
            if byte == b'\r' {
                return Err(ErrorCode::LfExpected);
            }
            if !is_header_value_byte(byte) {
                return Err(ErrorCode::InvalidChunkSize);
            }
        }
    }
    // Reject leading whitespace, signs, or empty size; allow optional trailing OWS before `;`/CRLF.
    let mut hex_end = hex_raw.len();
    while hex_end > 0 && matches!(hex_raw[hex_end - 1], b' ' | b'\t') {
        hex_end -= 1;
    }
    let hex_part = &hex_raw[..hex_end];
    if hex_part.is_empty() {
        return Err(ErrorCode::InvalidChunkSize);
    }
    let mut size = 0u64;
    for &byte in hex_part {
        let digit = match byte {
            b'0'..=b'9' => u64::from(byte - b'0'),
            b'a'..=b'f' => u64::from(byte - b'a' + 10),
            b'A'..=b'F' => u64::from(byte - b'A' + 10),
            b'\r' => return Err(ErrorCode::LfExpected),
            _ => return Err(ErrorCode::InvalidChunkSize),
        };
        size = size
            .checked_mul(16)
            .and_then(|value| value.checked_add(digit))
            .ok_or(ErrorCode::InvalidChunkSize)?;
        if size > MAX_SAFE_INTEGER {
            return Err(ErrorCode::InvalidChunkSize);
        }
    }
    Ok(size)
}

fn parse_trailer_line(line: &[u8]) -> Result<(u32, u32, u32, u32), ErrorCode> {
    let colon = line
        .iter()
        .position(|&byte| byte == b':')
        .ok_or(ErrorCode::InvalidHeaderToken)?;
    if colon == 0 {
        return Err(ErrorCode::InvalidHeaderToken);
    }
    let name = &line[..colon];
    if !name.iter().copied().all(is_token_byte) {
        return Err(ErrorCode::InvalidHeaderToken);
    }
    let raw_val = &line[colon + 1..];
    let val = trim_ows(raw_val);
    if !val.iter().copied().all(is_header_value_byte) {
        return Err(ErrorCode::InvalidHeaderToken);
    }
    let base = line.as_ptr() as usize;
    let (ns, ne) = slice_bounds(base, name).ok_or(ErrorCode::Internal)?;
    let (vs, ve) = slice_bounds(base, val).ok_or(ErrorCode::Internal)?;
    Ok((ns, ne, vs, ve))
}

struct HeaderBounds {
    stack: [(u32, u32, u32, u32); MAX_STACK_HEADERS],
    stack_len: usize,
    heap: Vec<(u32, u32, u32, u32)>,
}

impl HeaderBounds {
    const fn new() -> Self {
        Self {
            stack: [(0, 0, 0, 0); MAX_STACK_HEADERS],
            stack_len: 0,
            heap: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.stack_len = 0;
        self.heap.clear();
    }

    fn push(&mut self, entry: (u32, u32, u32, u32)) {
        if self.heap.is_empty() && self.stack_len < MAX_STACK_HEADERS {
            self.stack[self.stack_len] = entry;
            self.stack_len += 1;
        } else {
            if self.heap.is_empty() {
                self.heap.extend_from_slice(&self.stack[..self.stack_len]);
            }
            self.heap.push(entry);
        }
    }

    fn as_slice(&self) -> &[(u32, u32, u32, u32)] {
        if self.heap.is_empty() {
            &self.stack[..self.stack_len]
        } else {
            self.heap.as_slice()
        }
    }

    const fn len(&self) -> usize {
        if self.heap.is_empty() {
            self.stack_len
        } else {
            self.heap.len()
        }
    }

    const fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Copy)]
struct StartLineMeta {
    consumed: usize,
    minor: u8,
    status_code: u16,
    method: (u32, u32),
    url_or_reason: (u32, u32),
    is_connect: bool,
}

#[derive(Clone, Copy)]
struct ParsedHeadMeta {
    consumed: usize,
    minor: u8,
    status_code: u16,
    method: (u32, u32),
    url_or_reason: (u32, u32),
    upgrade: bool,
    keep_alive: bool,
    body_plan: BodyPlan,
}

fn extract_response_reason(slice: &[u8], consumed: usize) -> Result<(u32, u32), ErrorCode> {
    let line_end = slice[..consumed]
        .iter()
        .position(|&byte| byte == b'\n')
        .map_or(consumed, |lf| {
            if lf > 0 && slice[lf - 1] == b'\r' {
                lf - 1
            } else {
                lf
            }
        });
    if line_end < 12 {
        return Err(ErrorCode::InvalidStatus);
    }
    if line_end == 12 {
        return Ok((0, 0));
    }
    if slice[12] != b' ' {
        return Err(ErrorCode::InvalidStatus);
    }
    let reason = &slice[13..line_end];
    if !reason.iter().copied().all(is_header_value_byte) {
        return Err(ErrorCode::InvalidStatus);
    }
    let base = slice.as_ptr() as usize;
    slice_bounds(base, reason).ok_or(ErrorCode::Internal)
}

fn validate_and_build_head(
    parser_type: ParserType,
    slice: &[u8],
    start_line: StartLineMeta,
    raw_headers: &[httparse::Header<'_>],
    headers: &mut HeaderBounds,
) -> Result<ParsedHeadMeta, ErrorCode> {
    let base = slice.as_ptr() as usize;
    let mut flags = HeaderFlags::default();

    for header in raw_headers {
        let name = header.name.as_bytes();
        if name.is_empty() || !name.iter().copied().all(is_token_byte) {
            return Err(ErrorCode::InvalidHeaderToken);
        }
        let value = trim_ows(header.value);
        if !value.iter().copied().all(is_header_value_byte) {
            return Err(ErrorCode::InvalidHeaderToken);
        }
        match name.len() {
            7 if name.eq_ignore_ascii_case(b"upgrade") => {
                flags.bits |= HeaderFlags::HAS_UPGRADE;
            }
            10 if name.eq_ignore_ascii_case(b"connection") => {
                flags.parse_connection(value);
            }
            14 if name.eq_ignore_ascii_case(b"content-length") => {
                parse_content_length_header(value, &mut flags.content_length)?;
            }
            17 if name.eq_ignore_ascii_case(b"transfer-encoding") => {
                flags.parse_transfer_encoding(value)?;
            }
            _ => {}
        }
        let (ns, ne) = slice_bounds(base, name).ok_or(ErrorCode::Internal)?;
        let (vs, ve) = slice_bounds(base, value).ok_or(ErrorCode::Internal)?;
        headers.push((ns, ne, vs, ve));
    }

    let has_te = flags.has(HeaderFlags::HAS_TE);
    let te_chunked = flags.has(HeaderFlags::TE_LAST_CHUNKED);
    if has_te && flags.content_length.is_some() {
        return Err(ErrorCode::UnexpectedContentLength);
    }
    if parser_type == ParserType::Request && has_te && (!te_chunked || start_line.minor == 0) {
        return Err(ErrorCode::InvalidTransferEncoding);
    }

    let upgraded = flags.has(HeaderFlags::HAS_UPGRADE) && flags.has(HeaderFlags::CONN_UPGRADE);
    let upgrade = match parser_type {
        ParserType::Request => start_line.is_connect || upgraded,
        ParserType::Response => start_line.status_code == 101 || upgraded,
    };

    let http11 = start_line.minor >= 1;
    let keep_alive = if parser_type == ParserType::Response && has_te && !te_chunked {
        false
    } else if !flags.has(HeaderFlags::HAS_CONNECTION) {
        http11
    } else if http11 {
        !flags.has(HeaderFlags::CONN_CLOSE)
    } else {
        flags.has(HeaderFlags::CONN_KEEP_ALIVE)
    };

    let body_plan = if parser_type == ParserType::Response
        && ((100..200).contains(&start_line.status_code)
            || start_line.status_code == 204
            || start_line.status_code == 304)
    {
        BodyPlan::None
    } else if has_te {
        if te_chunked {
            BodyPlan::Chunked
        } else {
            BodyPlan::Eof
        }
    } else if let Some(cl) = flags.content_length {
        if cl == 0 {
            BodyPlan::None
        } else {
            BodyPlan::Length(cl)
        }
    } else if parser_type == ParserType::Request {
        BodyPlan::None
    } else {
        BodyPlan::Eof
    };

    Ok(ParsedHeadMeta {
        consumed: start_line.consumed,
        minor: start_line.minor,
        status_code: start_line.status_code,
        method: start_line.method,
        url_or_reason: start_line.url_or_reason,
        upgrade,
        keep_alive,
        body_plan,
    })
}

enum HeadAttempt {
    Partial,
    Complete(ParsedHeadMeta),
    Err(ErrorCode),
}

fn try_parse_head_into<'a>(
    parser_type: ParserType,
    slice: &'a [u8],
    storage: &mut [httparse::Header<'a>],
    headers: &mut HeaderBounds,
) -> Result<HeadAttempt, httparse::Error> {
    let base = slice.as_ptr() as usize;
    match parser_type {
        ParserType::Request => {
            let mut request = httparse::Request::new(storage);
            let consumed = match request.parse(slice)? {
                httparse::Status::Complete(n) => n,
                httparse::Status::Partial => return Ok(HeadAttempt::Partial),
            };
            let (Some(minor), Some(method_str), Some(path_str)) =
                (request.version, request.method, request.path)
            else {
                return Ok(HeadAttempt::Err(ErrorCode::InvalidMethod));
            };
            let method_bytes = method_str.as_bytes();
            if method_bytes.is_empty()
                || !std::ptr::eq(method_bytes.as_ptr(), slice.as_ptr())
                || !method_bytes.iter().copied().all(is_token_byte)
            {
                return Ok(HeadAttempt::Err(ErrorCode::InvalidMethod));
            }
            let Some(method_bounds) = slice_bounds(base, method_bytes) else {
                return Ok(HeadAttempt::Err(ErrorCode::Internal));
            };
            let Some(url_bounds) = slice_bounds(base, path_str.as_bytes()) else {
                return Ok(HeadAttempt::Err(ErrorCode::Internal));
            };
            let start_line = StartLineMeta {
                consumed,
                minor,
                status_code: 0,
                method: method_bounds,
                url_or_reason: url_bounds,
                is_connect: method_bytes == b"CONNECT",
            };
            match validate_and_build_head(parser_type, slice, start_line, request.headers, headers)
            {
                Ok(head) => Ok(HeadAttempt::Complete(head)),
                Err(code) => Ok(HeadAttempt::Err(code)),
            }
        }
        ParserType::Response => {
            let mut response = httparse::Response::new(storage);
            let consumed = match response.parse(slice)? {
                httparse::Status::Complete(n) => n,
                httparse::Status::Partial => return Ok(HeadAttempt::Partial),
            };
            let (Some(minor), Some(code)) = (response.version, response.code) else {
                return Ok(HeadAttempt::Err(ErrorCode::InvalidStatus));
            };
            let reason_bounds = match extract_response_reason(slice, consumed) {
                Ok(bounds) => bounds,
                Err(err) => return Ok(HeadAttempt::Err(err)),
            };
            let start_line = StartLineMeta {
                consumed,
                minor,
                status_code: code,
                method: (0, 0),
                url_or_reason: reason_bounds,
                is_connect: false,
            };
            match validate_and_build_head(parser_type, slice, start_line, response.headers, headers)
            {
                Ok(head) => Ok(HeadAttempt::Complete(head)),
                Err(err) => Ok(HeadAttempt::Err(err)),
            }
        }
    }
}

fn parse_head_slice(
    parser_type: ParserType,
    slice: &[u8],
    max_header_size: Option<usize>,
    headers: &mut HeaderBounds,
) -> HeadAttempt {
    // Limit the probe slice to `max_header_size + 1` bytes so oversized heads are
    // rejected immediately without scanning megabytes of body or garbage.
    let probe = max_header_size.map_or(slice, |limit| {
        let cap = limit.saturating_add(1);
        if slice.len() > cap {
            &slice[..cap]
        } else {
            slice
        }
    });

    let mut stack = [httparse::EMPTY_HEADER; MAX_STACK_HEADERS];
    let attempt = match try_parse_head_into(parser_type, probe, &mut stack, headers) {
        Ok(res) => res,
        Err(httparse::Error::TooManyHeaders) => {
            let mut cap = 256usize;
            loop {
                headers.clear();
                let mut dynamic = vec![httparse::EMPTY_HEADER; cap];
                match try_parse_head_into(parser_type, probe, &mut dynamic, headers) {
                    Ok(res) => break res,
                    Err(httparse::Error::TooManyHeaders) if cap < MAX_DYNAMIC_HEADERS => {
                        cap = (cap * 2).min(MAX_DYNAMIC_HEADERS);
                    }
                    Err(err) => break HeadAttempt::Err(map_httparse_error(err, parser_type)),
                }
            }
        }
        Err(err) => HeadAttempt::Err(map_httparse_error(err, parser_type)),
    };

    match attempt {
        HeadAttempt::Complete(head) => {
            if has_bare_lf(&probe[..head.consumed]) {
                HeadAttempt::Err(ErrorCode::CrExpected)
            } else if max_header_size.is_some_and(|limit| head.consumed > limit) {
                HeadAttempt::Err(ErrorCode::HeaderOverflow)
            } else {
                HeadAttempt::Complete(head)
            }
        }
        HeadAttempt::Partial => {
            if has_bare_lf(probe) {
                HeadAttempt::Err(ErrorCode::CrExpected)
            } else if max_header_size.is_some_and(|limit| slice.len() > limit) {
                HeadAttempt::Err(ErrorCode::HeaderOverflow)
            } else {
                HeadAttempt::Partial
            }
        }
        HeadAttempt::Err(code) => HeadAttempt::Err(code),
    }
}

/// Incremental HTTP/1.1 parser state machine.
#[derive(Debug)]
pub(super) struct HttpParser {
    parser_type: ParserType,
    max_header_size: Option<usize>,
    phase: Phase,
    flags: u8,
    pending_buf: Vec<u8>,
    exposed_buf: Vec<u8>,
    trailer_bytes: usize,
    error_reason: Option<String>,
}

impl HttpParser {
    const FLAG_PAUSED: u8 = 1 << 0;
    const FLAG_MESSAGE_BEGAN: u8 = 1 << 1;
    const FLAG_PENDING_HEAD_COMPLETE: u8 = 1 << 2;

    pub(super) const fn new(parser_type: ParserType, max_header_size: Option<usize>) -> Self {
        Self {
            parser_type,
            max_header_size,
            phase: Phase::Start,
            flags: 0,
            pending_buf: Vec::new(),
            exposed_buf: Vec::new(),
            trailer_bytes: 0,
            error_reason: None,
        }
    }

    pub(super) fn reset(&mut self, parser_type: ParserType, max_header_size: Option<usize>) {
        self.parser_type = parser_type;
        self.max_header_size = max_header_size;
        self.phase = Phase::Start;
        self.flags = 0;
        self.pending_buf.clear();
        self.exposed_buf.clear();
        self.trailer_bytes = 0;
        self.error_reason = None;
    }

    const fn is_paused(&self) -> bool {
        (self.flags & Self::FLAG_PAUSED) != 0
    }

    const fn message_began(&self) -> bool {
        (self.flags & Self::FLAG_MESSAGE_BEGAN) != 0
    }

    const fn pending_head_complete(&self) -> bool {
        (self.flags & Self::FLAG_PENDING_HEAD_COMPLETE) != 0
    }

    pub(super) fn buffered(&self) -> &[u8] {
        &self.exposed_buf
    }

    pub(super) const fn error_reason(&self) -> &str {
        if let Some(reason) = &self.error_reason {
            return reason.as_str();
        }
        match self.phase {
            Phase::Error(code) => code.default_reason(),
            _ => "",
        }
    }

    fn fail(&mut self, code: ErrorCode, custom_reason: Option<String>) -> u32 {
        self.phase = Phase::Error(code);
        self.flags &= !(Self::FLAG_PAUSED | Self::FLAG_PENDING_HEAD_COMPLETE);
        self.error_reason = custom_reason;
        code.as_u32()
    }

    fn fail_overflow(&mut self) -> u32 {
        let reason = self
            .max_header_size
            .map(|limit| format!("header size exceeds {limit} bytes"));
        self.fail(ErrorCode::HeaderOverflow, reason)
    }

    pub(super) fn pause(&mut self, state_tag: u32, remaining: u64) {
        if matches!(self.phase, Phase::Error(_) | Phase::Upgraded) {
            return;
        }
        self.flags |= Self::FLAG_PAUSED;
        match state_tag {
            PAUSE_START => {
                self.phase = Phase::Start;
                self.flags &= !(Self::FLAG_MESSAGE_BEGAN | Self::FLAG_PENDING_HEAD_COMPLETE);
                self.pending_buf.clear();
                self.trailer_bytes = 0;
            }
            PAUSE_BODY_LENGTH => {
                self.phase = Phase::BodyLength { remaining };
                self.pending_buf.clear();
            }
            PAUSE_CHUNK_DATA => {
                self.phase = Phase::ChunkData { remaining };
                self.pending_buf.clear();
            }
            PAUSE_CHUNK_CR => {
                self.phase = Phase::ChunkDataCr;
                self.pending_buf.clear();
            }
            PAUSE_BODY_EOF => {
                self.phase = Phase::BodyEof;
                self.pending_buf.clear();
            }
            // `PAUSE_KEEP_CURRENT` and unknown tags keep the current phase intact.
            _ => {}
        }
    }

    pub(super) const fn resume(&mut self) -> u32 {
        if let Phase::Error(code) = self.phase {
            code.as_u32()
        } else {
            self.flags &= !Self::FLAG_PAUSED;
            ErrorCode::Ok.as_u32()
        }
    }

    pub(super) fn finish(&mut self) -> u32 {
        if self.is_paused() {
            return STATUS_PAUSED;
        }
        match self.phase {
            Phase::Start | Phase::Upgraded => FINISH_OK,
            Phase::BodyEof | Phase::PendingComplete | Phase::BodyLength { remaining: 0 } => {
                self.phase = Phase::Start;
                self.flags &= !(Self::FLAG_MESSAGE_BEGAN | Self::FLAG_PENDING_HEAD_COMPLETE);
                self.pending_buf.clear();
                self.trailer_bytes = 0;
                FINISH_COMPLETE
            }
            Phase::Error(code) => code.as_u32(),
            _ => self.fail(ErrorCode::InvalidEofState, None),
        }
    }

    /// Advances the incremental parser on `input[offset..]` and writes events into `out`.
    pub(super) fn execute(
        &mut self,
        input: &[u8],
        offset: usize,
        headers_action: i32,
        out: &mut [u8],
    ) -> u32 {
        let mut tape = TapeWriter::new(out);
        let mut pos = offset.min(input.len());

        if self.is_paused() {
            return tape.finish(pos, STATUS_PAUSED, 0);
        }

        loop {
            match self.phase {
                Phase::Error(code) => return tape.finish(pos, code.as_u32(), 0),
                Phase::Upgraded => return tape.finish(pos, STATUS_PAUSED_UPGRADE, 0),
                Phase::AwaitHeadersAction(plan) => {
                    if let Some(status) =
                        self.apply_headers_action(plan, headers_action, pos, input.len(), &mut tape)
                    {
                        return tape.finish(pos, status, 0);
                    }
                }
                Phase::PendingComplete | Phase::BodyLength { remaining: 0 } => {
                    if tape.remaining() < 2 {
                        return tape.finish(pos, STATUS_MORE, 0);
                    }
                    self.emit_message_complete(pos, &mut tape);
                    if pos < input.len() {
                        return tape.finish(pos, STATUS_MORE, 0);
                    }
                    return tape.finish(pos, STATUS_OK, 0);
                }
                Phase::Start | Phase::StartLf => {
                    if let Some(status) = self.step_start(input, &mut pos) {
                        return tape.finish(pos, status, 0);
                    }
                }
                Phase::Head => {
                    let (status, extra) = self.step_head(input, &mut pos, &mut tape);
                    return tape.finish(pos, status, extra);
                }
                Phase::BodyLength { remaining } => {
                    if let Some(status) =
                        self.step_body_length(input, &mut pos, remaining, &mut tape)
                    {
                        return tape.finish(pos, status, 0);
                    }
                }
                Phase::BodyEof => {
                    if pos >= input.len() {
                        return tape.finish(pos, STATUS_OK, 0);
                    }
                    if tape.remaining() < 6 {
                        return tape.finish(pos, STATUS_MORE, 0);
                    }
                    emit_body_event(pos, input.len(), PAUSE_BODY_EOF, 0, &mut tape);
                    pos = input.len();
                    return tape.finish(pos, STATUS_OK, 0);
                }
                Phase::ChunkSize => {
                    if pos >= input.len() {
                        return tape.finish(pos, STATUS_OK, 0);
                    }
                    if let Some(code) = self.step_chunk_size(input, &mut pos) {
                        return tape.finish(pos, code, 0);
                    }
                }
                Phase::ChunkData { remaining } => {
                    if let Some(status) =
                        self.step_chunk_data(input, &mut pos, remaining, &mut tape)
                    {
                        return tape.finish(pos, status, 0);
                    }
                }
                Phase::ChunkDataCr | Phase::ChunkDataLf => {
                    if let Some(status) = self.step_chunk_crlf(input, &mut pos) {
                        return tape.finish(pos, status, 0);
                    }
                }
                Phase::ChunkTrailers => {
                    if pos >= input.len() {
                        return tape.finish(pos, STATUS_OK, 0);
                    }
                    if let Some(status) = self.step_chunk_trailers(input, &mut pos, &mut tape) {
                        return tape.finish(pos, status, 0);
                    }
                }
            }
        }
    }

    fn step_start(&mut self, input: &[u8], pos: &mut usize) -> Option<u32> {
        if *pos >= input.len() {
            return Some(STATUS_OK);
        }
        match self.phase {
            Phase::Start => match input[*pos] {
                b'\r' => {
                    *pos += 1;
                    self.phase = Phase::StartLf;
                }
                b'\n' => {
                    return Some(self.fail(ErrorCode::CrExpected, None));
                }
                _ => {
                    self.flags &= !(Self::FLAG_MESSAGE_BEGAN | Self::FLAG_PENDING_HEAD_COMPLETE);
                    self.trailer_bytes = 0;
                    self.phase = Phase::Head;
                }
            },
            Phase::StartLf => {
                if input[*pos] == b'\n' {
                    *pos += 1;
                    self.phase = Phase::Start;
                } else {
                    return Some(self.fail(ErrorCode::LfExpected, None));
                }
            }
            _ => {}
        }
        None
    }

    fn step_body_length(
        &mut self,
        input: &[u8],
        pos: &mut usize,
        remaining: u64,
        tape: &mut TapeWriter<'_>,
    ) -> Option<u32> {
        if *pos >= input.len() {
            return Some(STATUS_OK);
        }
        if tape.remaining() < 6 {
            return Some(STATUS_MORE);
        }
        let avail = (input.len() - *pos) as u64;
        let count = usize::try_from(remaining.min(avail)).unwrap_or(input.len() - *pos);
        let next_rem = remaining - count as u64;
        emit_body_event(*pos, *pos + count, PAUSE_BODY_LENGTH, next_rem, tape);
        *pos += count;
        self.phase = Phase::BodyLength {
            remaining: next_rem,
        };
        None
    }

    fn step_chunk_data(
        &mut self,
        input: &[u8],
        pos: &mut usize,
        remaining: u64,
        tape: &mut TapeWriter<'_>,
    ) -> Option<u32> {
        if *pos >= input.len() {
            return Some(STATUS_OK);
        }
        if tape.remaining() < 6 {
            return Some(STATUS_MORE);
        }
        let avail = (input.len() - *pos) as u64;
        let count = usize::try_from(remaining.min(avail)).unwrap_or(input.len() - *pos);
        let next_rem = remaining - count as u64;
        let pause_state = if next_rem == 0 {
            PAUSE_CHUNK_CR
        } else {
            PAUSE_CHUNK_DATA
        };
        emit_body_event(*pos, *pos + count, pause_state, next_rem, tape);
        *pos += count;
        self.phase = if next_rem == 0 {
            Phase::ChunkDataCr
        } else {
            Phase::ChunkData {
                remaining: next_rem,
            }
        };
        None
    }

    fn step_chunk_crlf(&mut self, input: &[u8], pos: &mut usize) -> Option<u32> {
        if *pos >= input.len() {
            return Some(STATUS_OK);
        }
        match self.phase {
            Phase::ChunkDataCr => {
                if input[*pos] != b'\r' {
                    return Some(self.fail(ErrorCode::CrExpected, None));
                }
                *pos += 1;
                self.phase = Phase::ChunkDataLf;
            }
            Phase::ChunkDataLf => {
                if input[*pos] != b'\n' {
                    return Some(self.fail(ErrorCode::LfExpected, None));
                }
                *pos += 1;
                self.phase = Phase::ChunkSize;
            }
            _ => {}
        }
        None
    }

    fn emit_message_complete(&mut self, pos: usize, tape: &mut TapeWriter<'_>) {
        tape.push(EV_MESSAGE_COMPLETE);
        tape.push(u32::try_from(pos).unwrap_or(u32::MAX));
        self.phase = Phase::Start;
        self.flags &= !(Self::FLAG_MESSAGE_BEGAN | Self::FLAG_PENDING_HEAD_COMPLETE);
        self.trailer_bytes = 0;
    }

    fn apply_headers_action(
        &mut self,
        plan: BodyPlan,
        action: i32,
        pos: usize,
        input_len: usize,
        tape: &mut TapeWriter<'_>,
    ) -> Option<u32> {
        if action < 0 {
            return Some(self.fail(ErrorCode::InvalidHeaderToken, None));
        }
        if action == 2 {
            self.phase = Phase::Upgraded;
            return Some(STATUS_PAUSED_UPGRADE);
        }
        if action == 1 {
            if tape.remaining() < 2 {
                return Some(STATUS_MORE);
            }
            self.emit_message_complete(pos, tape);
            return Some(if pos < input_len {
                STATUS_MORE
            } else {
                STATUS_OK
            });
        }
        let next_phase = match plan {
            BodyPlan::None => Phase::PendingComplete,
            BodyPlan::Length(remaining) => Phase::BodyLength { remaining },
            BodyPlan::Chunked => Phase::ChunkSize,
            BodyPlan::Eof => Phase::BodyEof,
        };
        self.phase = next_phase;
        if u32::try_from(action).ok() == Some(STATUS_PAUSED) {
            self.flags |= Self::FLAG_PAUSED;
            return Some(STATUS_PAUSED);
        }
        None
    }

    fn step_head(
        &mut self,
        input: &[u8],
        pos: &mut usize,
        tape: &mut TapeWriter<'_>,
    ) -> (u32, u32) {
        if self.pending_head_complete() {
            return self.finish_buffered_head(tape);
        }
        if *pos >= input.len() {
            return (STATUS_OK, 0);
        }

        if self.pending_buf.is_empty() {
            let slice = &input[*pos..];
            let mut headers = HeaderBounds::new();
            match parse_head_slice(self.parser_type, slice, self.max_header_size, &mut headers) {
                HeadAttempt::Complete(head) => {
                    let needed = self.head_tape_words(&headers);
                    if tape.remaining() < needed {
                        return if tape.has_events() {
                            (STATUS_MORE, 0)
                        } else {
                            let total =
                                u32::try_from(TAPE_HEADER_WORDS + needed).unwrap_or(u32::MAX);
                            (STATUS_GROW_OUT, total)
                        };
                    }
                    let base_offset = u32::try_from(*pos).unwrap_or(u32::MAX);
                    *pos += head.consumed;
                    self.emit_parsed_head(head, &headers, SRC_CHUNK, base_offset, tape);
                    (STATUS_HEADERS_COMPLETE, 0)
                }
                HeadAttempt::Partial => {
                    if !self.message_began() {
                        if tape.remaining() < 1 {
                            return (STATUS_MORE, 0);
                        }
                        tape.push(EV_MESSAGE_BEGIN);
                        self.flags |= Self::FLAG_MESSAGE_BEGAN;
                    }
                    self.pending_buf.extend_from_slice(slice);
                    *pos = input.len();
                    (STATUS_OK, 0)
                }
                HeadAttempt::Err(ErrorCode::HeaderOverflow) => (self.fail_overflow(), 0),
                HeadAttempt::Err(code) => (self.fail(code, None), 0),
            }
        } else {
            let suffix = &input[*pos..];
            let max_scan = self.max_header_size.map_or(suffix.len(), |limit| {
                limit
                    .saturating_add(1)
                    .saturating_sub(self.pending_buf.len())
                    .min(suffix.len())
            });
            if let Some(count) = find_head_end(&self.pending_buf, &suffix[..max_scan]) {
                if self
                    .max_header_size
                    .is_some_and(|limit| self.pending_buf.len() + count > limit)
                {
                    return (self.fail_overflow(), 0);
                }
                self.pending_buf.extend_from_slice(&suffix[..count]);
                *pos += count;
                self.flags |= Self::FLAG_PENDING_HEAD_COMPLETE;
                self.finish_buffered_head(tape)
            } else {
                if self
                    .max_header_size
                    .is_some_and(|limit| self.pending_buf.len() + suffix.len() > limit)
                {
                    return (self.fail_overflow(), 0);
                }
                self.pending_buf.extend_from_slice(suffix);
                *pos = input.len();
                let mut headers = HeaderBounds::new();
                match parse_head_slice(
                    self.parser_type,
                    &self.pending_buf,
                    self.max_header_size,
                    &mut headers,
                ) {
                    HeadAttempt::Partial => (STATUS_OK, 0),
                    HeadAttempt::Complete(_) => {
                        self.flags |= Self::FLAG_PENDING_HEAD_COMPLETE;
                        self.finish_buffered_head(tape)
                    }
                    HeadAttempt::Err(ErrorCode::HeaderOverflow) => (self.fail_overflow(), 0),
                    HeadAttempt::Err(code) => (self.fail(code, None), 0),
                }
            }
        }
    }

    fn finish_buffered_head(&mut self, tape: &mut TapeWriter<'_>) -> (u32, u32) {
        let mut headers = HeaderBounds::new();
        match parse_head_slice(
            self.parser_type,
            &self.pending_buf,
            self.max_header_size,
            &mut headers,
        ) {
            HeadAttempt::Complete(head) => {
                let needed = self.head_tape_words(&headers);
                if tape.remaining() < needed {
                    return if tape.has_events() {
                        (STATUS_MORE, 0)
                    } else {
                        let total = u32::try_from(TAPE_HEADER_WORDS + needed).unwrap_or(u32::MAX);
                        (STATUS_GROW_OUT, total)
                    };
                }
                std::mem::swap(&mut self.exposed_buf, &mut self.pending_buf);
                self.pending_buf.clear();
                self.flags &= !Self::FLAG_PENDING_HEAD_COMPLETE;
                self.emit_parsed_head(head, &headers, SRC_BUFFERED, 0, tape);
                (STATUS_HEADERS_COMPLETE, 0)
            }
            HeadAttempt::Partial => {
                self.flags &= !Self::FLAG_PENDING_HEAD_COMPLETE;
                (STATUS_OK, 0)
            }
            HeadAttempt::Err(ErrorCode::HeaderOverflow) => (self.fail_overflow(), 0),
            HeadAttempt::Err(code) => (self.fail(code, None), 0),
        }
    }

    const fn head_tape_words(&self, headers: &HeaderBounds) -> usize {
        let begin_words = if self.message_began() { 0 } else { 1 };
        let line_words = match self.parser_type {
            ParserType::Request => 6,
            ParserType::Response => 5,
        };
        let header_words = if headers.is_empty() {
            0
        } else {
            3 + headers.len() * 4
        };
        begin_words + line_words + header_words + 4
    }

    fn emit_parsed_head(
        &mut self,
        head: ParsedHeadMeta,
        headers: &HeaderBounds,
        src: u32,
        base_offset: u32,
        tape: &mut TapeWriter<'_>,
    ) {
        if !self.message_began() {
            tape.push(EV_MESSAGE_BEGIN);
            self.flags |= Self::FLAG_MESSAGE_BEGAN;
        }
        match self.parser_type {
            ParserType::Request => {
                tape.push(EV_REQUEST_LINE);
                tape.push(src);
                tape.push(base_offset + head.method.0);
                tape.push(base_offset + head.method.1);
                tape.push(base_offset + head.url_or_reason.0);
                tape.push(base_offset + head.url_or_reason.1);
            }
            ParserType::Response => {
                tape.push(EV_STATUS_LINE);
                tape.push(src);
                tape.push(u32::from(head.status_code));
                if head.url_or_reason.1 > head.url_or_reason.0 {
                    tape.push(base_offset + head.url_or_reason.0);
                    tape.push(base_offset + head.url_or_reason.1);
                } else {
                    tape.push(0);
                    tape.push(0);
                }
            }
        }
        if !headers.is_empty() {
            let entries = headers.as_slice();
            tape.push(EV_HEADERS_BLOCK);
            tape.push(src);
            tape.push(u32::try_from(entries.len()).unwrap_or(u32::MAX));
            for &(ns, ne, vs, ve) in entries {
                tape.push(base_offset + ns);
                tape.push(base_offset + ne);
                if ve > vs {
                    tape.push(base_offset + vs);
                    tape.push(base_offset + ve);
                } else {
                    tape.push(0);
                    tape.push(0);
                }
            }
        }
        let version_packed = (1u32 << 8) | u32::from(head.minor);
        let mut flags = 0u32;
        if head.upgrade {
            flags |= HEADERS_FLAG_UPGRADE;
        }
        if head.keep_alive {
            flags |= HEADERS_FLAG_KEEP_ALIVE;
        }
        tape.push(EV_HEADERS_COMPLETE);
        tape.push(u32::from(head.status_code));
        tape.push(version_packed);
        tape.push(flags);

        self.phase = Phase::AwaitHeadersAction(head.body_plan);
    }

    fn step_chunk_size(&mut self, input: &[u8], pos: &mut usize) -> Option<u32> {
        let rest = &input[*pos..];
        let lf_pos = rest.iter().position(|&byte| byte == b'\n');

        if self.pending_buf.is_empty() {
            let Some(rel_lf) = lf_pos else {
                if rest.len() > MAX_CHUNK_LINE_LEN {
                    return Some(self.fail(ErrorCode::InvalidChunkSize, None));
                }
                if rest.len() > 1 && rest[..rest.len() - 1].contains(&b'\r') {
                    return Some(self.fail(ErrorCode::LfExpected, None));
                }
                self.pending_buf.extend_from_slice(rest);
                *pos = input.len();
                return Some(STATUS_OK);
            };
            if rel_lf > MAX_CHUNK_LINE_LEN {
                return Some(self.fail(ErrorCode::InvalidChunkSize, None));
            }
            if rel_lf == 0 || rest[rel_lf - 1] != b'\r' {
                return Some(self.fail(ErrorCode::CrExpected, None));
            }
            let size = match parse_chunk_size_line(&rest[..rel_lf - 1]) {
                Ok(n) => n,
                Err(code) => return Some(self.fail(code, None)),
            };
            *pos += rel_lf + 1;
            self.phase = if size == 0 {
                Phase::ChunkTrailers
            } else {
                Phase::ChunkData { remaining: size }
            };
            return None;
        }

        let Some(rel_lf) = lf_pos else {
            if self.pending_buf.len() + rest.len() > MAX_CHUNK_LINE_LEN {
                return Some(self.fail(ErrorCode::InvalidChunkSize, None));
            }
            self.pending_buf.extend_from_slice(rest);
            if self.pending_buf.len() > 1
                && self.pending_buf[..self.pending_buf.len() - 1].contains(&b'\r')
            {
                return Some(self.fail(ErrorCode::LfExpected, None));
            }
            *pos = input.len();
            return Some(STATUS_OK);
        };

        if self.pending_buf.len() + rel_lf > MAX_CHUNK_LINE_LEN {
            return Some(self.fail(ErrorCode::InvalidChunkSize, None));
        }
        self.pending_buf.extend_from_slice(&rest[..=rel_lf]);
        *pos += rel_lf + 1;
        let len = self.pending_buf.len();
        if len < 2 || self.pending_buf[len - 2] != b'\r' {
            return Some(self.fail(ErrorCode::CrExpected, None));
        }
        let size = match parse_chunk_size_line(&self.pending_buf[..len - 2]) {
            Ok(n) => n,
            Err(code) => return Some(self.fail(code, None)),
        };
        self.pending_buf.clear();
        self.phase = if size == 0 {
            Phase::ChunkTrailers
        } else {
            Phase::ChunkData { remaining: size }
        };
        None
    }

    fn step_chunk_trailers(
        &mut self,
        input: &[u8],
        pos: &mut usize,
        tape: &mut TapeWriter<'_>,
    ) -> Option<u32> {
        let rest = &input[*pos..];
        let lf_pos = rest.iter().position(|&byte| byte == b'\n');

        if !self.pending_buf.is_empty() {
            return self.step_chunk_trailers_buffered(input, rest, lf_pos, pos, tape);
        }

        let Some(rel_lf) = lf_pos else {
            if self
                .max_header_size
                .is_some_and(|limit| self.trailer_bytes + rest.len() > limit)
            {
                return Some(self.fail_overflow());
            }
            if rest.len() > 1 && rest[..rest.len() - 1].contains(&b'\r') {
                return Some(self.fail(ErrorCode::LfExpected, None));
            }
            self.pending_buf.extend_from_slice(rest);
            *pos = input.len();
            return Some(STATUS_OK);
        };
        let raw_len = rel_lf + 1;
        if self
            .max_header_size
            .is_some_and(|limit| self.trailer_bytes + raw_len > limit)
        {
            return Some(self.fail_overflow());
        }
        if rel_lf == 0 || rest[rel_lf - 1] != b'\r' {
            return Some(self.fail(ErrorCode::CrExpected, None));
        }
        let line = &rest[..rel_lf - 1];
        if line.is_empty() {
            if tape.remaining() < 2 {
                return Some(STATUS_MORE);
            }
            *pos += raw_len;
            self.emit_message_complete(*pos, tape);
            return Some(if *pos < input.len() {
                STATUS_MORE
            } else {
                STATUS_OK
            });
        }
        if tape.remaining() < 6 {
            return Some(STATUS_MORE);
        }
        let (ns, ne, vs, ve) = match parse_trailer_line(line) {
            Ok(bounds) => bounds,
            Err(code) => return Some(self.fail(code, None)),
        };
        let base = u32::try_from(*pos).unwrap_or(u32::MAX);
        self.trailer_bytes += raw_len;
        *pos += raw_len;
        emit_trailer_event(SRC_CHUNK, base, ns, ne, vs, ve, tape);
        None
    }

    fn step_chunk_trailers_buffered(
        &mut self,
        input: &[u8],
        rest: &[u8],
        lf_pos: Option<usize>,
        pos: &mut usize,
        tape: &mut TapeWriter<'_>,
    ) -> Option<u32> {
        let Some(rel_lf) = lf_pos else {
            if self.max_header_size.is_some_and(|limit| {
                self.trailer_bytes + self.pending_buf.len() + rest.len() > limit
            }) {
                return Some(self.fail_overflow());
            }
            self.pending_buf.extend_from_slice(rest);
            if self.pending_buf.len() > 1
                && self.pending_buf[..self.pending_buf.len() - 1].contains(&b'\r')
            {
                return Some(self.fail(ErrorCode::LfExpected, None));
            }
            *pos = input.len();
            return Some(STATUS_OK);
        };

        if tape.remaining() < 6 {
            return Some(STATUS_MORE);
        }
        let raw_len = self.pending_buf.len() + rel_lf + 1;
        if self
            .max_header_size
            .is_some_and(|limit| self.trailer_bytes + raw_len > limit)
        {
            return Some(self.fail_overflow());
        }
        self.pending_buf.extend_from_slice(&rest[..=rel_lf]);
        *pos += rel_lf + 1;
        let len = self.pending_buf.len();
        if len < 2 || self.pending_buf[len - 2] != b'\r' {
            return Some(self.fail(ErrorCode::CrExpected, None));
        }
        self.trailer_bytes += len;
        let line_len = len - 2;
        if line_len == 0 {
            self.pending_buf.clear();
            self.emit_message_complete(*pos, tape);
            return Some(if *pos < input.len() {
                STATUS_MORE
            } else {
                STATUS_OK
            });
        }
        let (ns, ne, vs, ve) = match parse_trailer_line(&self.pending_buf[..line_len]) {
            Ok(bounds) => bounds,
            Err(code) => return Some(self.fail(code, None)),
        };
        std::mem::swap(&mut self.exposed_buf, &mut self.pending_buf);
        self.pending_buf.clear();
        emit_trailer_event(SRC_BUFFERED, 0, ns, ne, vs, ve, tape);
        None
    }
}

fn emit_body_event(
    start: usize,
    end: usize,
    pause_state: u32,
    remaining: u64,
    tape: &mut TapeWriter<'_>,
) {
    tape.push(EV_BODY);
    tape.push(u32::try_from(start).unwrap_or(u32::MAX));
    tape.push(u32::try_from(end).unwrap_or(u32::MAX));
    tape.push(pause_state);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "explicit low/high u32 split for u64 remaining byte count"
    )]
    tape.push(remaining as u32);
    tape.push((remaining >> 32) as u32);
}

fn emit_trailer_event(
    src: u32,
    base: u32,
    ns: u32,
    ne: u32,
    vs: u32,
    ve: u32,
    tape: &mut TapeWriter<'_>,
) {
    tape.push(EV_TRAILER);
    tape.push(src);
    tape.push(base + ns);
    tape.push(base + ne);
    if ve > vs {
        tape.push(base + vs);
        tape.push(base + ve);
    } else {
        tape.push(0);
        tape.push(0);
    }
}
