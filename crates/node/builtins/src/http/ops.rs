use thinpack_ops::{OpDecl, op2};

pub(super) const OPS: &[OpDecl] = &[
    op_http_parse_head(),
    op_http_websocket_mask(),
    op_http_websocket_unmask(),
];

const MAX_FAST_HEADERS: usize = 64;
const META_SLOTS: usize = 9;
const MAX_SAFE_INTEGER: u64 = (1u64 << 53) - 1;

const FLAG_HAS_CONNECTION: u32 = 1 << 0;
const FLAG_CONN_CLOSE: u32 = 1 << 1;
const FLAG_CONN_KEEP_ALIVE: u32 = 1 << 2;
const FLAG_CONN_UPGRADE: u32 = 1 << 3;
const FLAG_HAS_UPGRADE: u32 = 1 << 4;
const FLAG_IS_CHUNKED: u32 = 1 << 5;
const FLAG_HAS_CONTENT_LENGTH: u32 = 1 << 6;

#[inline]
fn write_u32(out: &mut [u8], slot: usize, value: u32) {
    let byte_offset = slot * 4;
    out[byte_offset..byte_offset + 4].copy_from_slice(&value.to_ne_bytes());
}

#[inline]
const fn is_valid_header_value_byte(byte: u8) -> bool {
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

fn has_ascii_token(value: &[u8], expected_lower: &[u8]) -> bool {
    for part in value.split(|&byte| byte == b',') {
        let token = trim_ows(part);
        if token.eq_ignore_ascii_case(expected_lower) {
            return true;
        }
    }
    false
}

fn parse_simple_content_length(value: &[u8]) -> Option<u64> {
    if value.is_empty() {
        return None;
    }
    let mut total = 0u64;
    for &byte in value {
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

#[inline]
fn slice_bounds(base: usize, slice: &[u8]) -> Option<(u32, u32)> {
    if slice.is_empty() {
        return Some((0, 0));
    }
    let start = (slice.as_ptr() as usize).checked_sub(base)?;
    let end = start.checked_add(slice.len())?;
    Some((u32::try_from(start).ok()?, u32::try_from(end).ok()?))
}

fn encode_headers(
    base: usize,
    headers: &[httparse::Header<'_>],
    out: &mut [u8],
) -> Option<(u32, u32, u64)> {
    let max_headers = (out.len() / 4).saturating_sub(META_SLOTS) / 4;
    if headers.len() > max_headers {
        return None;
    }
    let mut flags = 0u32;
    let mut content_length = 0u64;
    for (index, header) in headers.iter().enumerate() {
        if header.name.is_empty() {
            return None;
        }
        let value = trim_ows(header.value);
        if !value.iter().copied().all(is_valid_header_value_byte) {
            return None;
        }
        let name_bytes = header.name.as_bytes();
        match name_bytes.len() {
            7 if name_bytes.eq_ignore_ascii_case(b"upgrade") => {
                flags |= FLAG_HAS_UPGRADE;
            }
            10 if name_bytes.eq_ignore_ascii_case(b"connection") => {
                flags |= FLAG_HAS_CONNECTION;
                if has_ascii_token(value, b"close") {
                    flags |= FLAG_CONN_CLOSE;
                }
                if has_ascii_token(value, b"keep-alive") {
                    flags |= FLAG_CONN_KEEP_ALIVE;
                }
                if has_ascii_token(value, b"upgrade") {
                    flags |= FLAG_CONN_UPGRADE;
                }
            }
            14 if name_bytes.eq_ignore_ascii_case(b"content-length") => {
                // Fall back to JS parser on duplicate or comma-separated Content-Length
                // so exact Node validation rules apply.
                if flags & FLAG_HAS_CONTENT_LENGTH != 0 {
                    return None;
                }
                content_length = parse_simple_content_length(value)?;
                flags |= FLAG_HAS_CONTENT_LENGTH;
            }
            17 if name_bytes.eq_ignore_ascii_case(b"transfer-encoding")
                && has_ascii_token(value, b"chunked") =>
            {
                flags |= FLAG_IS_CHUNKED;
            }
            _ => {}
        }
        let (ns, ne) = slice_bounds(base, name_bytes)?;
        let (vs, ve) = slice_bounds(base, value)?;
        let slot = META_SLOTS + index * 4;
        write_u32(out, slot, ns);
        write_u32(out, slot + 1, ne);
        write_u32(out, slot + 2, vs);
        write_u32(out, slot + 3, ve);
    }
    Some((u32::try_from(headers.len()).ok()?, flags, content_length))
}

fn response_reason_bounds(
    base: usize,
    slice: &[u8],
    consumed: usize,
    reason: Option<&str>,
) -> Option<(u32, u32)> {
    let reason_bytes = reason.map_or(&[][..], str::as_bytes);
    if !reason_bytes.is_empty() {
        return slice_bounds(base, reason_bytes);
    }
    // httparse 1.10 replaces non-ASCII reason phrases with Some("").
    // Fall back to llhttp.js whenever the status line carries any reason bytes.
    let line_end = slice[..consumed]
        .iter()
        .position(|&byte| byte == b'\r' || byte == b'\n')
        .unwrap_or(consumed);
    if line_end > 13 || (line_end == 13 && slice.get(12) != Some(&b' ')) {
        return None;
    }
    Some((0, 0))
}

/// Fast-path HTTP/1.x head parser backed by `httparse`.
///
/// Writes parsed metadata and `[nameStart, nameEnd, valStart, valEnd]` header byte offsets
/// into `out` (as native-endian `u32` words) and returns `1` on a complete, valid head.
/// Returns `0` for partial heads, malformed messages, or complex edge cases so `llhttp.js`
/// falls back to its incremental/error state machine with 100% Node parity.
#[op2]
fn op_http_parse_head(
    #[buffer] input: &[u8],
    offset: u32,
    is_response: bool,
    #[buffer] out: &mut [u8],
) -> u32 {
    let start = offset as usize;
    if start >= input.len() || out.len() < META_SLOTS * 4 {
        return 0;
    }
    let slice = &input[start..];
    let base = input.as_ptr() as usize;
    let mut header_storage = [httparse::EMPTY_HEADER; MAX_FAST_HEADERS];

    let (consumed_u32, version, slot2, slot3, slot4, header_count, flags, content_length) =
        if is_response {
            let mut response = httparse::Response::new(&mut header_storage);
            let Ok(httparse::Status::Complete(consumed)) = response.parse(slice) else {
                return 0;
            };
            let (Some(version), Some(code)) = (response.version, response.code) else {
                return 0;
            };
            let Ok(consumed_u32) = u32::try_from(consumed) else {
                return 0;
            };
            let Some((rs, re)) = response_reason_bounds(base, slice, consumed, response.reason)
            else {
                return 0;
            };
            let Some((header_count, flags, content_length)) =
                encode_headers(base, response.headers, out)
            else {
                return 0;
            };
            (
                consumed_u32,
                u32::from(version),
                u32::from(code),
                rs,
                re,
                header_count,
                flags,
                content_length,
            )
        } else {
            let mut request = httparse::Request::new(&mut header_storage);
            let Ok(httparse::Status::Complete(consumed)) = request.parse(slice) else {
                return 0;
            };
            let (Some(version), Some(method), Some(path)) =
                (request.version, request.method, request.path)
            else {
                return 0;
            };
            if !std::ptr::eq(method.as_ptr(), slice.as_ptr()) {
                return 0;
            }
            let Ok(consumed_u32) = u32::try_from(consumed) else {
                return 0;
            };
            let Ok(method_len) = u32::try_from(method.len()) else {
                return 0;
            };
            let Some((us, ue)) = slice_bounds(base, path.as_bytes()) else {
                return 0;
            };
            let Some((header_count, flags, content_length)) =
                encode_headers(base, request.headers, out)
            else {
                return 0;
            };
            (
                consumed_u32,
                u32::from(version),
                method_len,
                us,
                ue,
                header_count,
                flags,
                content_length,
            )
        };
    write_u32(out, 0, consumed_u32);
    write_u32(out, 1, version);
    write_u32(out, 2, slot2);
    write_u32(out, 3, slot3);
    write_u32(out, 4, slot4);
    write_u32(out, 5, header_count);
    write_u32(out, 6, flags);
    #[expect(
        clippy::cast_possible_truncation,
        reason = "explicit low/high u32 split"
    )]
    write_u32(out, 7, content_length as u32);
    write_u32(out, 8, (content_length >> 32) as u32);
    1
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
