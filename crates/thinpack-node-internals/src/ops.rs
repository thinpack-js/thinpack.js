//! Ops backing the buffer binding.
//!
//! Node implements these primitives in C++ (`node_buffer.cc` for the encodings,
//! `CHECK`-backed loops elsewhere). In JS each of them costs one `charCodeAt` or
//! one typed-array store per unit, which on `QuickJS` is two orders of magnitude
//! slower than the same loop in Rust: encoding a 200 `KiB` buffer to hex took
//! 50 ms against Node's 0.1 ms, and `Buffer.compare` took 14 ms against 0.05 ms.
//!
//! Strings crossing the op boundary are already lossily decoded from WTF-8:
//! unpaired UTF-16 surrogates become U+FFFD, matching Node's UTF-8 encoder. The
//! `ucs2` reads and writes stay in JS because they consume raw UTF-16 code units
//! verbatim.

// `op2` parses every attribute on an op fn as an op attribute: unknown ones are a
// compile error and `allow` is dropped, so a lint attribute has to sit at module
// scope.
#![expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "a buffer index fits in an `i32`: a larger buffer cannot be allocated, and Node reports these as JS numbers"
)]

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::IpNet;
use thinpack_engine::ResourceId;
use thinpack_ops::rquickjs::qjs;
use thinpack_ops::{
    FromQjs, IntoQjs, JsError, JsStrGuard, OpDecl, OpState, op2, qjs_arg, qjs_uint8_array_slice,
};

use crate::encoding_builtin::{BuiltinDecoder, BuiltinEncoding};

pub(crate) const OPS: &[OpDecl] = &[
    op_binding_ascii_slice(),
    op_binding_base64_decode(),
    op_binding_base64_slice(),
    op_binding_base64_write(),
    op_binding_class_id(),
    op_binding_compare(),
    op_binding_errnos(),
    op_binding_fs_flags(),
    op_binding_hex_decode(),
    op_binding_hex_slice(),
    op_binding_hex_write(),
    op_binding_index_of(),
    op_binding_index_of_byte(),
    op_binding_is_latin1(),
    op_binding_is_ascii(),
    op_binding_is_utf8(),
    op_binding_latin1_slice(),
    op_binding_latin1_write(),
    op_binding_string_length_utf8(),
    op_binding_swap(),
    op_binding_utf8_decode(),
    op_binding_utf8_encode(),
    op_binding_utf8_length(),
    op_binding_utf8_slice(),
    op_binding_utf8_write(),
    op_binding_utf8_write_into(),
    op_binding_signals(),
    op_net_blocklist_add_address(),
    op_net_blocklist_add_range(),
    op_net_blocklist_add_subnet(),
    op_net_blocklist_check(),
    op_net_blocklist_clear(),
    op_net_blocklist_close(),
    op_net_blocklist_create(),
    op_net_blocklist_remove_address(),
    op_net_blocklist_remove_range(),
    op_net_blocklist_remove_subnet(),
    op_net_blocklist_rules(),
    op_net_canonical_ip(),
    op_net_compare_ip(),
    op_net_is_ip(),
    op_text_decoder_close(),
    op_text_decoder_decode(),
    op_text_decoder_decode_once(),
    op_text_decoder_label(),
    op_thinpack_virtual_root(),
];

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
const BASE64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const BASE64_INVALID: u8 = 0xff;
const BASE64_DECODE: [u8; 256] = {
    let mut table = [BASE64_INVALID; 256];
    let mut i = 0u8;
    while i < 26 {
        table[(b'A' + i) as usize] = i;
        table[(b'a' + i) as usize] = i + 26;
        i += 1;
    }
    let mut digit = 0u8;
    while digit < 10 {
        table[(b'0' + digit) as usize] = digit + 52;
        digit += 1;
    }
    table[b'+' as usize] = 62;
    table[b'-' as usize] = 62;
    table[b'/' as usize] = 63;
    table[b'_' as usize] = 63;
    table
};
const INLINE_COPY_BYTES_LIMIT: usize = 256;
const STACK_ENCODE_LIMIT: usize = 8192;

fn clamp_range(len: usize, start: usize, end: usize) -> (usize, usize) {
    let start = start.min(len);
    (start, end.clamp(start, len))
}

fn latin1_write(target: &mut [u8], value: &str) -> usize {
    if value.is_ascii() {
        let written = value.len().min(target.len());
        target[..written].copy_from_slice(&value.as_bytes()[..written]);
        return written;
    }
    let mut written = 0;
    for unit in value.encode_utf16() {
        if written == target.len() {
            break;
        }
        target[written] = unit as u8;
        written += 1;
    }
    written
}

fn utf8_write(target: &mut [u8], value: &str) -> usize {
    let written = value.floor_char_boundary(target.len());
    target[..written].copy_from_slice(&value.as_bytes()[..written]);
    written
}

fn utf8_write_into(target: &mut [u8], value: &str) -> (u32, u32) {
    let end = value.floor_char_boundary(target.len());
    let prefix = &value[..end];
    target[..end].copy_from_slice(prefix.as_bytes());
    let read = if prefix.is_ascii() {
        end
    } else {
        prefix.encode_utf16().count()
    };
    (read as u32, end as u32)
}

fn index_of(
    haystack: &[u8],
    needle: &[u8],
    from: usize,
    last: usize,
    step: usize,
    forward: bool,
) -> i32 {
    let step = step.max(1);
    let from = from.min(haystack.len());
    let Some((&first, rest)) = needle.split_first() else {
        return -1;
    };
    if forward {
        let end = last.saturating_add(needle.len()).min(haystack.len());
        let Some(search) = haystack.get(from..end) else {
            return -1;
        };
        if step == 1 {
            let found = if rest.is_empty() {
                memchr::memchr(first, search)
            } else {
                memchr::memmem::find(search, needle)
            };
            return found.map_or(-1, |index| (from + index) as i32);
        }
        return search
            .windows(needle.len())
            .step_by(step)
            .position(|window| window[0] == first && window[1..] == *rest)
            .map_or(-1, |index| (from + index * step) as i32);
    }

    let Some(last_start) = haystack.len().checked_sub(needle.len()) else {
        return -1;
    };
    let skipped_steps = from.saturating_sub(last_start).div_ceil(step);
    let Some(start) = from.checked_sub(skipped_steps * step) else {
        return -1;
    };
    let search = &haystack[..start + needle.len()];
    if step == 1 {
        let found = if rest.is_empty() {
            memchr::memrchr(first, search)
        } else {
            memchr::memmem::rfind(search, needle)
        };
        return found.map_or(-1, |index| index as i32);
    }
    search
        .windows(needle.len())
        .rev()
        .step_by(step)
        .position(|window| window[0] == first && window[1..] == *rest)
        .map_or(-1, |index| (start - index * step) as i32)
}

fn index_of_byte(haystack: &[u8], value: u32, from: usize, last: usize, forward: bool) -> i32 {
    let Ok(needle) = u8::try_from(value) else {
        return -1;
    };
    let last = last.min(haystack.len());
    let from = from.min(haystack.len());
    if forward {
        return haystack
            .get(from..last)
            .and_then(|search| memchr::memchr(needle, search))
            .map_or(-1, |offset| (from + offset) as i32);
    }

    let end = from.saturating_add(1).min(last);
    memchr::memrchr(needle, &haystack[..end]).map_or(-1, |position| position as i32)
}

fn ascii_slice(bytes: &[u8]) -> String {
    let out: Vec<u8> = if bytes.is_ascii() {
        bytes.to_vec()
    } else {
        bytes.iter().map(|&byte| byte & 0x7f).collect()
    };
    String::from_utf8(out).expect("masked bytes are valid ASCII")
}

fn latin1_encode_into(bytes: &[u8], out: &mut [u8]) -> usize {
    let mut len = 0;
    for &byte in bytes {
        if byte < 0x80 {
            out[len] = byte;
            len += 1;
        } else {
            out[len] = 0xc0 | (byte >> 6);
            out[len + 1] = 0x80 | (byte & 0x3f);
            len += 2;
        }
    }
    len
}

fn latin1_slice(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        return String::from_utf8(bytes.to_vec()).expect("ASCII bytes are valid UTF-8");
    }
    let non_ascii = bytes.iter().filter(|&&byte| byte >= 0x80).count();
    let mut out = vec![0u8; bytes.len() + non_ascii];
    let len = latin1_encode_into(bytes, &mut out);
    out.truncate(len);
    String::from_utf8(out).expect("Latin-1 UTF-8 encoding is valid")
}

fn hex_encode_into(bytes: &[u8], out: &mut [u8]) {
    for (index, &byte) in bytes.iter().enumerate() {
        out[index * 2] = HEX_DIGITS[usize::from(byte >> 4)];
        out[index * 2 + 1] = HEX_DIGITS[usize::from(byte & 0x0f)];
    }
}

fn hex_slice(bytes: &[u8]) -> String {
    let mut out = vec![0u8; bytes.len() * 2];
    hex_encode_into(bytes, &mut out);
    String::from_utf8(out).expect("hex digits are valid ASCII")
}

fn hex_decode_into(value: &str, max_bytes: usize, mut emit: impl FnMut(u8)) {
    for pair in value.as_bytes().as_chunks::<2>().0.iter().take(max_bytes) {
        let (Some(high), Some(low)) = (hex_value(pair[0]), hex_value(pair[1])) else {
            break;
        };
        emit((high << 4) | low);
    }
}

fn hex_decode(value: &str, max_bytes: Option<usize>) -> Vec<u8> {
    let limit = (value.len() / 2).min(max_bytes.unwrap_or(usize::MAX));
    let mut out = Vec::with_capacity(limit);
    hex_decode_into(value, limit, |byte| out.push(byte));
    out
}

fn hex_write(target: &mut [u8], value: &str) -> usize {
    let mut written = 0;
    hex_decode_into(value, target.len(), |byte| {
        target[written] = byte;
        written += 1;
    });
    written
}

fn string_length_utf8(bytes: &[u8]) -> usize {
    if bytes.is_ascii() {
        return bytes.len();
    }
    let mut length = 0;
    for chunk in bytes.utf8_chunks() {
        let valid = chunk.valid();
        length += if valid.is_ascii() {
            valid.len()
        } else {
            valid.chars().map(char::len_utf16).sum()
        };
        if !chunk.invalid().is_empty() {
            length += 1;
        }
    }
    length
}

const fn base64_encoded_len(len: usize, url: bool) -> usize {
    if url {
        (len / 3) * 4
            + match len % 3 {
                0 => 0,
                1 => 2,
                _ => 3,
            }
    } else {
        len.div_ceil(3) * 4
    }
}

fn base64_encode_into(bytes: &[u8], out: &mut [u8], url: bool) {
    let table = if url { BASE64_URL } else { BASE64_STD };
    let (chunks, rem) = bytes.as_chunks::<3>();
    let (head, tail) = out.split_at_mut(chunks.len() * 4);
    let (out_chunks, _) = head.as_chunks_mut::<4>();
    for (src, dst) in chunks.iter().zip(out_chunks.iter_mut()) {
        let bits = (usize::from(src[0]) << 16) | (usize::from(src[1]) << 8) | usize::from(src[2]);
        dst[0] = table[(bits >> 18) & 0x3f];
        dst[1] = table[(bits >> 12) & 0x3f];
        dst[2] = table[(bits >> 6) & 0x3f];
        dst[3] = table[bits & 0x3f];
    }
    match rem {
        [a] => {
            let bits = usize::from(*a);
            tail[0] = table[bits >> 2];
            tail[1] = table[(bits & 0x03) << 4];
            if !url {
                tail[2] = b'=';
                tail[3] = b'=';
            }
        }
        [a, b] => {
            let bits = (usize::from(*a) << 8) | usize::from(*b);
            tail[0] = table[bits >> 10];
            tail[1] = table[(bits >> 4) & 0x3f];
            tail[2] = table[(bits & 0x0f) << 2];
            if !url {
                tail[3] = b'=';
            }
        }
        _ => {}
    }
}

#[cfg(test)]
fn base64_slice(bytes: &[u8], url: bool) -> String {
    let mut out = vec![0u8; base64_encoded_len(bytes.len(), url)];
    base64_encode_into(bytes, &mut out, url);
    String::from_utf8(out).expect("base64 output is valid ASCII")
}

fn ascii_bytes_into_qjs(
    ctx: &thinpack_ops::rquickjs::Ctx<'_>,
    bytes: &[u8],
) -> Result<qjs::JSValue, JsError> {
    let len = qjs::size_t::try_from(bytes.len())
        .map_err(|_| JsError::range_error("string length exceeds platform size_t"))?;
    // SAFETY: `ctx` is live and `bytes` contains `len` valid ASCII/UTF-8 bytes.
    let raw = unsafe { qjs::JS_NewStringLen(ctx.as_raw().as_ptr(), bytes.as_ptr().cast(), len) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(raw) } {
        return Err(JsError::generic("failed to allocate JavaScript string"));
    }
    Ok(raw)
}

fn base64_decode_into_slice(input: &[u8], out: &mut [u8]) -> usize {
    if out.is_empty() {
        return 0;
    }
    let mut index = 0;
    let mut written = 0;
    while index + 4 <= input.len() && written + 3 <= out.len() {
        let d0 = BASE64_DECODE[usize::from(input[index])];
        let d1 = BASE64_DECODE[usize::from(input[index + 1])];
        let d2 = BASE64_DECODE[usize::from(input[index + 2])];
        let d3 = BASE64_DECODE[usize::from(input[index + 3])];
        if (d0 | d1 | d2 | d3) & 0x80 != 0 {
            break;
        }
        let bits =
            (u32::from(d0) << 18) | (u32::from(d1) << 12) | (u32::from(d2) << 6) | u32::from(d3);
        out[written] = (bits >> 16) as u8;
        out[written + 1] = (bits >> 8) as u8;
        out[written + 2] = bits as u8;
        written += 3;
        index += 4;
    }
    if written == out.len() {
        return written;
    }
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in &input[index..] {
        if byte == b'=' {
            break;
        }
        let digit = BASE64_DECODE[usize::from(byte)];
        if digit == BASE64_INVALID {
            continue;
        }
        accumulator = ((accumulator << 6) | u32::from(digit)) & 0x00ff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out[written] = ((accumulator >> bits) & 0xff) as u8;
            written += 1;
            if written == out.len() {
                break;
            }
        }
    }
    written
}

fn base64_decode(value: &str, max_bytes: Option<usize>) -> Vec<u8> {
    let limit = max_bytes.unwrap_or(usize::MAX);
    let capacity = (value.len().saturating_mul(3) / 4).min(limit);
    let mut out = vec![0u8; capacity];
    let written = base64_decode_into_slice(value.as_bytes(), &mut out);
    out.truncate(written);
    out
}

fn base64_write(target: &mut [u8], value: &str) -> usize {
    base64_decode_into_slice(value.as_bytes(), target)
}

/// `Buffer#write` with `latin1` or `ascii`: Node writes the low byte of every
/// UTF-16 code unit, so `\u20ac` becomes `0xac`. The JS side sends only
/// well-formed strings here and slices `target` to the active write window.
#[op2]
#[number]
pub(crate) fn op_binding_latin1_write(#[buffer] target: &mut [u8], #[string] value: &str) -> usize {
    latin1_write(target, value)
}

/// Returns the `QuickJS` internal `JSClassID` for objects or `0` for non-objects.
pub(crate) const fn op_binding_class_id() -> OpDecl {
    OpDecl::direct_sync("op_binding_class_id", |_ctx, args| {
        let raw = qjs_arg(args, 0);
        // SAFETY: `JS_VALUE_GET_NORM_TAG` and `JS_GetClassID` only inspect value tags/headers.
        let id = unsafe {
            if qjs::JS_VALUE_GET_NORM_TAG(raw) == qjs::JS_TAG_OBJECT {
                qjs::JS_GetClassID(raw)
            } else {
                0
            }
        };
        Ok(qjs::JS_MKVAL(qjs::JS_TAG_INT, id.cast_signed()))
    })
}

/// Encodes `value` directly to UTF-8 bytes, replacing unpaired surrogates with U+FFFD.
/// Borrows valid UTF-8 strings zero-copy and copies short payloads straight into `QuickJS`.
pub(crate) const fn op_binding_utf8_encode() -> OpDecl {
    OpDecl::direct_sync("op_binding_utf8_encode", |ctx, args| {
        let value = JsStrGuard::from_qjs(ctx, qjs_arg(args, 0))?;
        let bytes = value.as_str().as_bytes();
        if bytes.len() <= INLINE_COPY_BYTES_LIMIT {
            let ctx_ptr = ctx.as_raw().as_ptr();
            let raw_len = qjs::size_t::try_from(bytes.len())
                .map_err(|_| JsError::range_error("byte buffer length exceeds platform size_t"))?;
            let ptr = if raw_len == 0 {
                std::ptr::null()
            } else {
                bytes.as_ptr()
            };
            // SAFETY: `ctx_ptr` is live, and `ptr` is either null for `raw_len == 0`
            // or points to `raw_len` initialized bytes for the duration of the copy.
            let raw = unsafe { qjs::JS_NewUint8ArrayCopy(ctx_ptr, ptr, raw_len) };
            // SAFETY: `JS_IsException` only inspects the value tag.
            if unsafe { qjs::JS_IsException(raw) } {
                if ctx.has_exception() {
                    let _ = ctx.catch();
                }
                return Err(JsError::generic("failed to allocate Uint8Array"));
            }
            return Ok(raw);
        }
        bytes.to_vec().into_qjs(ctx)
    })
}

/// Bytes `value` occupies once encoded, counting unpaired surrogates as U+FFFD.
#[op2]
#[number]
pub(crate) const fn op_binding_utf8_length(#[string] value: &str) -> usize {
    value.len()
}

/// Encodes `value` into `target`, never past `target.len()` bytes, and
/// returns the bytes written. A character that does not fit is not split.
#[op2]
#[number]
pub(crate) fn op_binding_utf8_write(#[buffer] target: &mut [u8], #[string] value: &str) -> usize {
    utf8_write(target, value)
}

/// Encodes into `target` and writes the UTF-16 units read and bytes written as
/// two native-endian `u32` values into `out`.
#[op2]
pub(crate) fn op_binding_utf8_write_into(
    #[buffer] target: &mut [u8],
    #[string] value: &str,
    #[buffer] out: &mut [u8],
) {
    assert!(
        out.len() >= 8,
        "encodeInto output buffer must hold two u32s"
    );
    let (read, written) = utf8_write_into(target, value);
    out[..4].copy_from_slice(&read.to_ne_bytes());
    out[4..8].copy_from_slice(&written.to_ne_bytes());
}

/// Decodes `bytes` as UTF-8 directly into a `QuickJS` string without an intermediate
/// Rust `String` allocation on valid UTF-8. When `fatal` is true, returns `null` on invalid UTF-8.
pub(crate) const fn op_binding_utf8_decode() -> OpDecl {
    OpDecl::direct_sync("op_binding_utf8_decode", |ctx, args| {
        let bytes = qjs_uint8_array_slice(ctx, qjs_arg(args, 0))?;
        let fatal = bool::from_qjs(ctx, qjs_arg(args, 1))?;
        let slice = bytes.as_slice();
        match std::str::from_utf8(slice) {
            Ok(text) => text.into_qjs(ctx),
            Err(_) if fatal => Ok(qjs::JS_NULL),
            Err(_) => String::from_utf8_lossy(slice).as_ref().into_qjs(ctx),
        }
    })
}

/// Decodes `bytes[start..end]` as UTF-8 directly into a `QuickJS` string without an
/// intermediate Rust `String` allocation on valid UTF-8.
pub(crate) const fn op_binding_utf8_slice() -> OpDecl {
    OpDecl::direct_sync("op_binding_utf8_slice", |ctx, args| {
        let bytes = qjs_uint8_array_slice(ctx, qjs_arg(args, 0))?;
        let start = usize::from_qjs(ctx, qjs_arg(args, 1))?;
        let end = usize::from_qjs(ctx, qjs_arg(args, 2))?;
        let slice = bytes.as_slice();
        let (start, end) = clamp_range(slice.len(), start, end);
        let window = &slice[start..end];
        std::str::from_utf8(window).map_or_else(
            |_| String::from_utf8_lossy(window).as_ref().into_qjs(ctx),
            |text| text.into_qjs(ctx),
        )
    })
}

/// `Buffer.compare` ordering: the first differing byte decides, then the length.
#[op2]
pub(crate) fn op_binding_compare(#[buffer] left: &[u8], #[buffer] right: &[u8]) -> i32 {
    match left.cmp(right) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// First position of `needle` at `from, from + step, ..` up to and including
/// `last` when `forward` is set, otherwise at `from, from - step, ..` down to
/// zero. The JS side clamps `from` to `last` before walking backwards, because
/// `Buffer#indexOf` searches before the start offset when `from` is past the end.
#[op2]
pub(crate) fn op_binding_index_of(
    #[buffer] haystack: &[u8],
    #[buffer] needle: &[u8],
    #[number] from: usize,
    #[number] last: usize,
    #[number] step: usize,
    forward: bool,
) -> i32 {
    index_of(haystack, needle, from, last, step, forward)
}

/// First position of `value` (a byte) at `from, from + 1, ..` below `last` when
/// `forward` is set, otherwise the last one at or below `from` that is also below
/// `last`. Same clamping contract as [`op_binding_index_of`].
#[op2]
pub(crate) fn op_binding_index_of_byte(
    #[buffer] haystack: &[u8],
    #[smi] value: u32,
    #[number] from: usize,
    #[number] last: usize,
    forward: bool,
) -> i32 {
    index_of_byte(haystack, value, from, last, forward)
}

/// `Buffer#swap16`/`32`/`64`: reverse the bytes inside every `size`-byte group.
#[op2]
pub(crate) fn op_binding_swap(#[buffer] bytes: &mut [u8], #[number] size: usize) {
    if size < 2 {
        return;
    }
    for group in bytes.chunks_exact_mut(size) {
        group.reverse();
    }
}

#[op2]
pub(crate) const fn op_binding_is_ascii(#[buffer] bytes: &[u8]) -> bool {
    bytes.is_ascii()
}

#[op2]
pub(crate) const fn op_binding_is_utf8(#[buffer] bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
}

/// `Buffer#toString('ascii')` directly into `QuickJS` without heap allocation for ASCII/small slices.
pub(crate) const fn op_binding_ascii_slice() -> OpDecl {
    OpDecl::direct_sync("op_binding_ascii_slice", |ctx, args| {
        let bytes = qjs_uint8_array_slice(ctx, qjs_arg(args, 0))?;
        let slice = bytes.as_slice();
        if slice.is_ascii() {
            return std::str::from_utf8(slice)
                .expect("ASCII bytes are valid UTF-8")
                .into_qjs(ctx);
        }
        if slice.len() <= STACK_ENCODE_LIMIT {
            let mut buf = [0u8; STACK_ENCODE_LIMIT];
            for (dst, &byte) in buf.iter_mut().zip(slice) {
                *dst = byte & 0x7f;
            }
            return std::str::from_utf8(&buf[..slice.len()])
                .expect("masked bytes are valid ASCII")
                .into_qjs(ctx);
        }
        ascii_slice(slice).into_qjs(ctx)
    })
}

/// `Buffer#toString('latin1')` directly into `QuickJS` without heap allocation for ASCII/small slices.
pub(crate) const fn op_binding_latin1_slice() -> OpDecl {
    OpDecl::direct_sync("op_binding_latin1_slice", |ctx, args| {
        let bytes = qjs_uint8_array_slice(ctx, qjs_arg(args, 0))?;
        let slice = bytes.as_slice();
        if slice.is_ascii() {
            return std::str::from_utf8(slice)
                .expect("ASCII bytes are valid UTF-8")
                .into_qjs(ctx);
        }
        if slice.len() <= STACK_ENCODE_LIMIT / 2 {
            let mut buf = [0u8; STACK_ENCODE_LIMIT];
            let len = latin1_encode_into(slice, &mut buf);
            return std::str::from_utf8(&buf[..len])
                .expect("Latin-1 UTF-8 encoding is valid")
                .into_qjs(ctx);
        }
        latin1_slice(slice).into_qjs(ctx)
    })
}

/// `Buffer#toString('hex')` directly into `QuickJS` without heap allocation for small slices.
pub(crate) const fn op_binding_hex_slice() -> OpDecl {
    OpDecl::direct_sync("op_binding_hex_slice", |ctx, args| {
        let bytes = qjs_uint8_array_slice(ctx, qjs_arg(args, 0))?;
        let slice = bytes.as_slice();
        if slice.len() <= STACK_ENCODE_LIMIT / 2 {
            let mut buf = [0u8; STACK_ENCODE_LIMIT];
            hex_encode_into(slice, &mut buf);
            return std::str::from_utf8(&buf[..slice.len() * 2])
                .expect("hex digits are valid ASCII")
                .into_qjs(ctx);
        }
        hex_slice(slice).into_qjs(ctx)
    })
}

/// Decodes a hex string up to the first pair that is not two hex digits, the way
/// `Buffer#write` and `Buffer.fill` consume their input.
#[op2]
#[buffer]
pub(crate) fn op_binding_hex_decode(
    #[string] value: &str,
    #[number] max_bytes: Option<usize>,
) -> Vec<u8> {
    hex_decode(value, max_bytes)
}

/// Decodes a hex string directly into `target` and returns the bytes written.
#[op2]
#[number]
pub(crate) fn op_binding_hex_write(#[buffer] target: &mut [u8], #[string] value: &str) -> usize {
    hex_write(target, value)
}

/// `Buffer.isLatin1`: every code unit is representable in Latin-1.
#[op2]
pub(crate) fn op_binding_is_latin1(#[string] value: &str) -> bool {
    if value.is_ascii() {
        return true;
    }
    value.chars().all(|character| u32::from(character) <= 0xff)
}

/// `Buffer#stringLength(input, 'utf8')`: the UTF-16 length of the decoded bytes.
#[op2]
#[number]
pub(crate) fn op_binding_string_length_utf8(#[buffer] bytes: &[u8]) -> usize {
    string_length_utf8(bytes)
}

const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// `Buffer#toString('base64')` and `Buffer#toString('base64url')` via a 64-byte lookup table.
pub(crate) const fn op_binding_base64_slice() -> OpDecl {
    OpDecl::direct_sync("op_binding_base64_slice", |ctx, args| {
        let bytes = qjs_uint8_array_slice(ctx, qjs_arg(args, 0))?;
        let url = bool::from_qjs(ctx, qjs_arg(args, 1))?;
        let slice = bytes.as_slice();
        let encoded_len = base64_encoded_len(slice.len(), url);
        if encoded_len <= STACK_ENCODE_LIMIT {
            let mut buf = [0u8; STACK_ENCODE_LIMIT];
            base64_encode_into(slice, &mut buf[..encoded_len], url);
            return ascii_bytes_into_qjs(ctx, &buf[..encoded_len]);
        }
        let mut out = vec![0u8; encoded_len];
        base64_encode_into(slice, &mut out, url);
        ascii_bytes_into_qjs(ctx, &out)
    })
}

/// Decodes base64 leniently: characters outside the alphabet are skipped, `=`
/// ends the input, and a trailing group of fewer than eight bits is dropped.
#[op2]
#[buffer]
pub(crate) fn op_binding_base64_decode(
    #[string] value: &str,
    #[number] max_bytes: Option<usize>,
) -> Vec<u8> {
    base64_decode(value, max_bytes)
}

/// Decodes base64 leniently directly into `target` and returns the bytes written.
#[op2]
#[number]
pub(crate) fn op_binding_base64_write(#[buffer] target: &mut [u8], #[string] value: &str) -> usize {
    base64_write(target, value)
}

/// The host's signal names and numbers, one `NAME=NUMBER` per line. Node derives
/// `os.constants.signals` from the platform's headers; the value is read from
/// `libc` so macOS and Linux do not share the Linux numbering.
#[op2]
#[string]
pub(crate) fn op_binding_signals() -> String {
    format_constants(&signals())
}

#[cfg(unix)]
fn signals() -> Vec<(&'static str, i32)> {
    let mut signals = vec![
        ("SIGHUP", libc::SIGHUP),
        ("SIGINT", libc::SIGINT),
        ("SIGQUIT", libc::SIGQUIT),
        ("SIGILL", libc::SIGILL),
        ("SIGTRAP", libc::SIGTRAP),
        ("SIGABRT", libc::SIGABRT),
        ("SIGIOT", libc::SIGABRT),
        ("SIGBUS", libc::SIGBUS),
        ("SIGFPE", libc::SIGFPE),
        ("SIGKILL", libc::SIGKILL),
        ("SIGUSR1", libc::SIGUSR1),
        ("SIGSEGV", libc::SIGSEGV),
        ("SIGUSR2", libc::SIGUSR2),
        ("SIGPIPE", libc::SIGPIPE),
        ("SIGALRM", libc::SIGALRM),
        ("SIGTERM", libc::SIGTERM),
        ("SIGCHLD", libc::SIGCHLD),
        ("SIGCONT", libc::SIGCONT),
        ("SIGSTOP", libc::SIGSTOP),
        ("SIGTSTP", libc::SIGTSTP),
        ("SIGTTIN", libc::SIGTTIN),
        ("SIGTTOU", libc::SIGTTOU),
        ("SIGURG", libc::SIGURG),
        ("SIGXCPU", libc::SIGXCPU),
        ("SIGXFSZ", libc::SIGXFSZ),
        ("SIGVTALRM", libc::SIGVTALRM),
        ("SIGPROF", libc::SIGPROF),
        ("SIGWINCH", libc::SIGWINCH),
        ("SIGIO", libc::SIGIO),
        ("SIGSYS", libc::SIGSYS),
    ];
    #[cfg(target_os = "linux")]
    signals.extend([
        ("SIGSTKFLT", libc::SIGSTKFLT),
        ("SIGPOLL", libc::SIGPOLL),
        ("SIGPWR", libc::SIGPWR),
    ]);
    #[cfg(target_vendor = "apple")]
    signals.extend([("SIGEMT", libc::SIGEMT), ("SIGINFO", libc::SIGINFO)]);
    signals
}

#[cfg(windows)]
fn signals() -> Vec<(&'static str, i32)> {
    vec![
        ("SIGHUP", 1),
        ("SIGINT", 2),
        ("SIGQUIT", 3),
        ("SIGILL", 4),
        ("SIGTRAP", 5),
        ("SIGABRT", 22),
        ("SIGBUS", 7),
        ("SIGFPE", 8),
        ("SIGSEGV", 11),
        ("SIGTERM", 15),
        ("SIGBREAK", 21),
    ]
}

macro_rules! errno_entries {
    ($($name:ident $(= $windows:literal)?),* $(,)?) => {
        [$((stringify!($name), {
            #[cfg(unix)]
            { libc::$name }
            $(#[cfg(windows)]
            { $windows })?
        })),*]
    };
}

/// The host's errno numbers, one `NAME=NUMBER` per line.
#[op2]
#[string]
pub(crate) fn op_binding_errnos() -> String {
    format_constants(&errnos())
}

#[op2]
#[string]
pub(crate) fn op_thinpack_virtual_root() -> String {
    thinpack_resolve::VIRTUAL_ROOT.to_owned()
}

#[rustfmt::skip]
fn errnos() -> Vec<(&'static str, i32)> {
    // The explicit values are from Microsoft's Universal C Runtime.
    let mut entries = Vec::from(errno_entries![
        EPERM = 1, ENOENT = 2, ESRCH = 3, EINTR = 4, EIO = 5, ENXIO = 6, E2BIG = 7, ENOEXEC = 8,
        EBADF = 9, ECHILD = 10, EAGAIN = 11, EWOULDBLOCK = 140, ENOMEM = 12, EACCES = 13,
        EFAULT = 14, EBUSY = 16, EEXIST = 17, EXDEV = 18, ENODEV = 19, ENOTDIR = 20, EISDIR = 21,
        EINVAL = 22, ENFILE = 23, EMFILE = 24, ENOTTY = 25, ETXTBSY = 139, EFBIG = 27,
        ENOSPC = 28, ESPIPE = 29, EROFS = 30, EMLINK = 31, EPIPE = 32, EDOM = 33, ERANGE = 34,
        EDEADLK = 36, ENAMETOOLONG = 38, ENOLCK = 39, ENOSYS = 40, ENOTEMPTY = 41, ELOOP = 114,
        ENOMSG = 122, EIDRM = 111, ENOSTR = 125, ENODATA = 120, ETIME = 137, ENOSR = 124,
        ENOLINK = 121, EPROTO = 134, EBADMSG = 104, EOVERFLOW = 132, EILSEQ = 42, ENOTSOCK = 128,
        EDESTADDRREQ = 109, EMSGSIZE = 115, EPROTOTYPE = 136, ENOPROTOOPT = 123,
        EPROTONOSUPPORT = 135, EOPNOTSUPP = 130, ENOTSUP = 129, EAFNOSUPPORT = 102,
        EADDRINUSE = 100, EADDRNOTAVAIL = 101, ENETDOWN = 116, ENETUNREACH = 118, ENETRESET = 117,
        ECONNABORTED = 106, ECONNRESET = 108, ENOBUFS = 119, EISCONN = 113, ENOTCONN = 126,
        ETIMEDOUT = 138, ECONNREFUSED = 107, EHOSTUNREACH = 110, EALREADY = 103,
        EINPROGRESS = 112, ECANCELED = 105, EOWNERDEAD = 133, ENOTRECOVERABLE = 127,
    ]);
    extend_platform_errnos(&mut entries);
    entries
}

#[rustfmt::skip]
fn extend_platform_errnos(entries: &mut Vec<(&'static str, i32)>) {
    #[cfg(unix)]
    entries.extend(errno_entries![
        ENOTBLK, EREMOTE, EMULTIHOP, EUSERS, ESOCKTNOSUPPORT, EPFNOSUPPORT, ESHUTDOWN,
        ETOOMANYREFS, EHOSTDOWN, ESTALE, EDQUOT,
    ]);
    #[cfg(target_os = "linux")]
    entries.extend(errno_entries![
        ECHRNG, EL2NSYNC, EL3HLT, EL3RST, ELNRNG, EUNATCH, ENOCSI, EL2HLT, EBADE, EBADR, EXFULL,
        ENOANO, EBADRQC, EBADSLT, EBFONT, ENONET, ENOPKG, EADV, ESRMNT, ECOMM, EDOTDOT, ENOTUNIQ,
        EBADFD, EREMCHG, ELIBACC, ELIBBAD, ELIBSCN, ELIBMAX, ELIBEXEC, EUCLEAN, ENOTNAM, ENAVAIL,
        EISNAM, EREMOTEIO, ENOMEDIUM, EMEDIUMTYPE, ENOKEY, EKEYEXPIRED, EKEYREVOKED, EKEYREJECTED,
        ERFKILL, EHWPOISON,
    ]);
    #[cfg(all(target_os = "linux", any(target_env = "gnu", target_env = "musl")))]
    entries.extend(errno_entries![EDEADLOCK, ERESTART, ESTRPIPE]);
    #[cfg(target_vendor = "apple")]
    entries.push(("EDEADLOCK", libc::EDEADLK));
    #[cfg(windows)]
    entries.push(("EDEADLOCK", 36));
}

/// The host's `fs.constants.O_*` open flags, one `NAME=NUMBER` per line.
#[op2]
#[string]
pub(crate) fn op_binding_fs_flags() -> String {
    format_constants(&fs_flags())
}

#[cfg(unix)]
fn fs_flags() -> Vec<(&'static str, i32)> {
    vec![
        ("O_RDONLY", libc::O_RDONLY),
        ("O_WRONLY", libc::O_WRONLY),
        ("O_RDWR", libc::O_RDWR),
        ("O_CREAT", libc::O_CREAT),
        ("O_EXCL", libc::O_EXCL),
        ("O_NOCTTY", libc::O_NOCTTY),
        ("O_TRUNC", libc::O_TRUNC),
        ("O_APPEND", libc::O_APPEND),
        ("O_DIRECTORY", libc::O_DIRECTORY),
        ("O_NOFOLLOW", libc::O_NOFOLLOW),
        ("O_SYNC", libc::O_SYNC),
        ("O_DSYNC", libc::O_DSYNC),
        ("O_NONBLOCK", libc::O_NONBLOCK),
        #[cfg(target_os = "linux")]
        ("O_NOATIME", libc::O_NOATIME),
        #[cfg(target_os = "linux")]
        ("O_DIRECT", libc::O_DIRECT),
    ]
}

#[cfg(windows)]
fn fs_flags() -> Vec<(&'static str, i32)> {
    // Universal C Runtime `<fcntl.h>` values matching Node's `fs.constants`.
    vec![
        ("O_RDONLY", 0),
        ("O_WRONLY", 1),
        ("O_RDWR", 2),
        ("O_CREAT", 0x0100),
        ("O_EXCL", 0x0400),
        ("O_TRUNC", 0x0200),
        ("O_APPEND", 0x0008),
    ]
}

fn format_constants(entries: &[(&'static str, i32)]) -> String {
    let capacity = entries.iter().map(|(name, _)| name.len() + 6).sum();
    let mut out = String::with_capacity(capacity);
    for (index, &(name, number)) in entries.iter().enumerate() {
        if index != 0 {
            out.push('\n');
        }
        let _ = write!(out, "{name}={number}");
    }
    out
}

/// Resolves a built-in WHATWG `TextDecoder` label (`utf-8`, `utf-16le`,
/// `utf-16be`, or `windows-1252`) to its lowercase canonical name.
#[op2]
#[string]
pub(crate) fn op_text_decoder_label(#[string] label: &str) -> Option<String> {
    BuiltinEncoding::from_label(label).map(|encoding| encoding.name().to_owned())
}

/// Fast non-streaming decode for a built-in encoding returning the decoded
/// string directly without serde tuple allocation, `OpState` access, or an
/// intermediate Rust `String` on valid UTF-8 / ASCII Windows-1252.
pub(crate) const fn op_text_decoder_decode_once() -> OpDecl {
    OpDecl::direct_sync("op_text_decoder_decode_once", |ctx, args| {
        let encoding = JsStrGuard::from_qjs(ctx, qjs_arg(args, 0))?;
        let bytes = qjs_uint8_array_slice(ctx, qjs_arg(args, 1))?;
        let fatal = bool::from_qjs(ctx, qjs_arg(args, 2))?;
        let ignore_bom = bool::from_qjs(ctx, qjs_arg(args, 3))?;
        let Some(enc) = BuiltinEncoding::from_label(encoding.as_str()) else {
            return Ok(qjs::JS_NULL);
        };
        let slice = bytes.as_slice();
        match enc {
            BuiltinEncoding::Utf8 => {
                let body = if ignore_bom {
                    slice
                } else {
                    slice.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(slice)
                };
                match std::str::from_utf8(body) {
                    Ok(text) => text.into_qjs(ctx),
                    Err(_) if fatal => Ok(qjs::JS_NULL),
                    Err(_) => String::from_utf8_lossy(body).as_ref().into_qjs(ctx),
                }
            }
            BuiltinEncoding::Windows1252 if slice.is_ascii() => std::str::from_utf8(slice)
                .expect("ASCII bytes are valid UTF-8")
                .into_qjs(ctx),
            BuiltinEncoding::Utf16Le | BuiltinEncoding::Utf16Be | BuiltinEncoding::Windows1252 => {
                let mut decoder = BuiltinDecoder::new(enc, ignore_bom);
                decoder
                    .decode(slice, fatal, true)
                    .map_or(Ok(qjs::JS_NULL), |text| text.into_qjs(ctx))
            }
        }
    })
}

/// Decodes `bytes` for a built-in encoding without `encoding_rs`. Non-streaming
/// calls avoid allocating an `OpState` slot; streaming calls keep a
/// `BuiltinDecoder` resource alive until `!stream` or a fatal decoding error.
#[op2]
#[serde]
pub(crate) fn op_text_decoder_decode(
    state: &mut OpState,
    #[string] encoding: &str,
    handle: Option<u32>,
    #[buffer] bytes: &[u8],
    fatal: bool,
    ignore_bom: bool,
    stream: bool,
) -> Option<(Option<u32>, String)> {
    let last = !stream;
    if let Some(id) = handle {
        let resource_id = ResourceId(id);
        let decoded = if stream {
            let decoder = state.get_resource_mut::<BuiltinDecoder>(resource_id)?;
            decoder.decode(bytes, fatal, false)
        } else {
            let mut decoder = state.take_resource::<BuiltinDecoder>(resource_id)?;
            decoder.decode(bytes, fatal, true)
        };
        let Some(text) = decoded else {
            if stream {
                let _ = state.remove_resource(resource_id);
            }
            return None;
        };
        return Some((stream.then_some(id), text));
    }

    let enc = BuiltinEncoding::from_label(encoding)?;
    let mut decoder = BuiltinDecoder::new(enc, ignore_bom);
    let text = decoder.decode(bytes, fatal, last)?;
    let next_handle = stream.then(|| state.insert_resource(decoder).0);
    Some((next_handle, text))
}

/// Releases an active streaming `TextDecoder` resource when JS resets after a
/// non-decoding error (such as an invalid input argument).
#[op2]
pub(crate) fn op_text_decoder_close(state: &mut OpState, #[smi] handle: u32) {
    let _ = state.remove_resource(ResourceId(handle));
}

fn parse_ipv6_with_zone(input: &str) -> Option<Ipv6Addr> {
    let addr = match input.split_once('%') {
        Some((addr, zone)) => {
            if zone.is_empty()
                || !zone
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b':'))
            {
                return None;
            }
            addr
        }
        None => input,
    };
    addr.parse::<Ipv6Addr>().ok()
}

fn parse_ip(input: &str, ipv6: bool) -> Option<IpAddr> {
    if ipv6 {
        parse_ipv6_with_zone(input).map(IpAddr::V6)
    } else {
        input.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
    }
}

fn ip_version(input: &str) -> u8 {
    if input.parse::<Ipv4Addr>().is_ok() {
        4
    } else if parse_ipv6_with_zone(input).is_some() {
        6
    } else {
        0
    }
}

fn matches_range(addr: IpAddr, start: IpAddr, end: IpAddr) -> bool {
    match (addr, start, end) {
        (IpAddr::V4(ip), IpAddr::V4(s), IpAddr::V4(e)) => ip >= s && ip <= e,
        (IpAddr::V6(ip), IpAddr::V6(s), IpAddr::V6(e)) => ip >= s && ip <= e,
        (IpAddr::V6(ip), IpAddr::V4(s), IpAddr::V4(e)) => ip
            .to_ipv4_mapped()
            .is_some_and(|mapped| mapped >= s && mapped <= e),
        (IpAddr::V4(ip), IpAddr::V6(s), IpAddr::V6(e)) => {
            let mapped = ip.to_ipv6_mapped();
            mapped >= s && mapped <= e
        }
        _ => false,
    }
}

fn matches_subnet(addr: IpAddr, net: IpNet) -> bool {
    match (addr, net) {
        (IpAddr::V4(ip), IpNet::V4(subnet)) => subnet.contains(&ip),
        (IpAddr::V6(ip), IpNet::V6(subnet)) => subnet.contains(&ip),
        (IpAddr::V6(ip), IpNet::V4(subnet)) => ip
            .to_ipv4_mapped()
            .is_some_and(|mapped| subnet.contains(&mapped)),
        (IpAddr::V4(ip), IpNet::V6(subnet)) => subnet.contains(&ip.to_ipv6_mapped()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockListRule {
    Address(IpAddr),
    Range(IpAddr, IpAddr),
    Subnet(IpNet),
}

impl BlockListRule {
    fn format_text(self) -> String {
        match self {
            Self::Address(IpAddr::V4(ip)) => format!("Address: IPv4 {ip}"),
            Self::Address(IpAddr::V6(ip)) => format!("Address: IPv6 {ip}"),
            Self::Range(IpAddr::V4(start), IpAddr::V4(end)) => {
                format!("Range: IPv4 {start}-{end}")
            }
            Self::Range(IpAddr::V6(start), IpAddr::V6(end)) => {
                format!("Range: IPv6 {start}-{end}")
            }
            Self::Range(start, end) => format!("Range: IPv6 {start}-{end}"),
            Self::Subnet(IpNet::V4(net)) => format!("Subnet: IPv4 {net}"),
            Self::Subnet(IpNet::V6(net)) => format!("Subnet: IPv6 {net}"),
        }
    }

    fn matches(self, addr: IpAddr) -> bool {
        match self {
            Self::Address(target) => matches_range(addr, target, target),
            Self::Range(start, end) => matches_range(addr, start, end),
            Self::Subnet(subnet) => matches_subnet(addr, subnet),
        }
    }
}

const fn canonical_v6(addr: IpAddr) -> Ipv6Addr {
    match addr {
        IpAddr::V4(ip) => ip.to_ipv6_mapped(),
        IpAddr::V6(ip) => ip,
    }
}

#[derive(Debug, Default)]
struct BlockListResource {
    rules: Vec<BlockListRule>,
}

impl BlockListResource {
    fn add_address(&mut self, addr: IpAddr) -> u32 {
        let key = canonical_v6(addr);
        self.rules
            .retain(|rule| !matches!(*rule, BlockListRule::Address(ip) if canonical_v6(ip) == key));
        self.rules.push(BlockListRule::Address(addr));
        self.rules.len() as u32
    }

    fn add_range(&mut self, start: IpAddr, end: IpAddr) -> u32 {
        self.rules.push(BlockListRule::Range(start, end));
        self.rules.len() as u32
    }

    fn add_subnet(&mut self, net: IpNet) -> u32 {
        self.rules.push(BlockListRule::Subnet(net));
        self.rules.len() as u32
    }

    fn remove_address(&mut self, addr: IpAddr) -> u32 {
        let key = canonical_v6(addr);
        self.rules
            .retain(|rule| !matches!(*rule, BlockListRule::Address(ip) if canonical_v6(ip) == key));
        self.rules.len() as u32
    }

    fn remove_range(&mut self, start: IpAddr, end: IpAddr) -> u32 {
        self.rules
            .retain(|rule| *rule != BlockListRule::Range(start, end));
        self.rules.len() as u32
    }

    fn remove_subnet(&mut self, net: IpNet) -> u32 {
        self.rules
            .retain(|rule| *rule != BlockListRule::Subnet(net));
        self.rules.len() as u32
    }

    fn clear(&mut self) {
        self.rules.clear();
    }

    fn matches(&self, addr: IpAddr) -> bool {
        self.rules.iter().any(|rule| rule.matches(addr))
    }

    fn format_rules(&self) -> Vec<String> {
        self.rules
            .iter()
            .rev()
            .map(|rule| rule.format_text())
            .collect()
    }
}

/// Returns `4` for IPv4, `6` for IPv6 (with optional Node zone ID), or `0`.
#[op2]
pub(crate) fn op_net_is_ip(#[string] value: &str) -> u8 {
    ip_version(value)
}

/// Parses and formats an IPv4 or IPv6 address (stripping any zone ID) into its
/// canonical RFC 5952 string representation.
#[op2]
#[string]
pub(crate) fn op_net_canonical_ip(#[string] value: &str, ipv6: bool) -> Option<String> {
    parse_ip(value, ipv6).map(|addr| addr.to_string())
}

/// Compares two canonical IP addresses of the same family (`-1`, `0`, or `1`).
#[op2]
pub(crate) fn op_net_compare_ip(#[string] left: &str, #[string] right: &str, ipv6: bool) -> i32 {
    let (Some(left), Some(right)) = (parse_ip(left, ipv6), parse_ip(right, ipv6)) else {
        return 0;
    };
    match left.cmp(&right) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[op2]
pub(crate) fn op_net_blocklist_create(state: &mut OpState) -> u32 {
    state.insert_resource(BlockListResource::default()).0
}

#[op2]
pub(crate) fn op_net_blocklist_close(state: &mut OpState, #[smi] handle: u32) {
    let _ = state.remove_resource(ResourceId(handle));
}

#[op2]
pub(crate) fn op_net_blocklist_add_address(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] address: &str,
    ipv6: bool,
) -> u32 {
    let Some(addr) = parse_ip(address, ipv6) else {
        return 0;
    };
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map_or(0, |list| list.add_address(addr))
}

#[op2]
pub(crate) fn op_net_blocklist_add_range(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] start: &str,
    #[string] end: &str,
    ipv6: bool,
) -> u32 {
    let (Some(start), Some(end)) = (parse_ip(start, ipv6), parse_ip(end, ipv6)) else {
        return 0;
    };
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map_or(0, |list| list.add_range(start, end))
}

#[op2]
pub(crate) fn op_net_blocklist_add_subnet(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] network: &str,
    #[smi] prefix: u8,
    ipv6: bool,
) -> Option<u32> {
    let addr = parse_ip(network, ipv6)?;
    let net = IpNet::new(addr, prefix).ok()?.trunc();
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map(|list| list.add_subnet(net))
}

#[op2]
pub(crate) fn op_net_blocklist_remove_address(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] address: &str,
    ipv6: bool,
) -> u32 {
    let Some(addr) = parse_ip(address, ipv6) else {
        return 0;
    };
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map_or(0, |list| list.remove_address(addr))
}

#[op2]
pub(crate) fn op_net_blocklist_remove_range(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] start: &str,
    #[string] end: &str,
    ipv6: bool,
) -> u32 {
    let (Some(start), Some(end)) = (parse_ip(start, ipv6), parse_ip(end, ipv6)) else {
        return 0;
    };
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map_or(0, |list| list.remove_range(start, end))
}

#[op2]
pub(crate) fn op_net_blocklist_remove_subnet(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] network: &str,
    #[smi] prefix: u8,
    ipv6: bool,
) -> Option<u32> {
    let addr = parse_ip(network, ipv6)?;
    let net = IpNet::new(addr, prefix).ok()?.trunc();
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map(|list| list.remove_subnet(net))
}

#[op2]
pub(crate) fn op_net_blocklist_clear(state: &mut OpState, #[smi] handle: u32) {
    if let Some(list) = state.get_resource_mut::<BlockListResource>(ResourceId(handle)) {
        list.clear();
    }
}

#[op2]
#[serde]
pub(crate) fn op_net_blocklist_rules(state: &OpState, #[smi] handle: u32) -> Vec<String> {
    state
        .get_resource::<BlockListResource>(ResourceId(handle))
        .map_or_else(Vec::new, BlockListResource::format_rules)
}

/// Checks whether `address` matches any parsed rule stored in the `BlockList` resource.
#[op2]
pub(crate) fn op_net_blocklist_check(
    state: &OpState,
    #[smi] handle: u32,
    #[string] address: &str,
    ipv6: bool,
) -> bool {
    let Some(addr) = parse_ip(address, ipv6) else {
        return false;
    };
    state
        .get_resource::<BlockListResource>(ResourceId(handle))
        .is_some_and(|list| list.matches(addr))
}

#[cfg(test)]
mod tests {
    use super::{
        ascii_slice, base64_decode, base64_slice, base64_write, hex_decode, hex_slice, index_of,
        index_of_byte, latin1_slice, latin1_write, string_length_utf8, utf8_write, utf8_write_into,
    };

    #[test]
    fn utf8_write_respects_char_boundaries() {
        let mut buf = [0u8; 6];
        assert_eq!(utf8_write(&mut buf[..2], "a€b"), 1);
        assert_eq!(&buf[..1], b"a");
        assert_eq!(utf8_write(&mut buf[..4], "a€b"), 4);
        assert_eq!(&buf[..4], "a€".as_bytes());

        let mut dst = [0u8; 5];
        assert_eq!(utf8_write_into(&mut dst, "a😀b"), (3, 5));
        assert_eq!(&dst, "a😀".as_bytes());
        assert_eq!(utf8_write_into(&mut dst[..3], "a😀b"), (1, 1));
        assert_eq!(utf8_write_into(&mut dst, "hello"), (5, 5));
    }

    #[test]
    fn latin1_write_handles_ascii_and_utf16() {
        let mut buf = [0u8; 4];
        assert_eq!(latin1_write(&mut buf, "abcdef"), 4);
        assert_eq!(&buf, b"abcd");

        let mut unicode = [0u8; 3];
        assert_eq!(latin1_write(&mut unicode, "A€B"), 3);
        assert_eq!(&unicode, &[b'A', 0xac, b'B']);
    }

    #[test]
    fn slice_encoders_match_expected_output() {
        assert_eq!(ascii_slice(b"abc"), "abc");
        assert_eq!(ascii_slice(&[0xc1, 0x80, 0xff]), "A\0\x7f");

        assert_eq!(latin1_slice(b"hello"), "hello");
        assert_eq!(
            latin1_slice(&[0x41, 0x80, 0xbf, 0xc0, 0xff]),
            "A\u{0080}\u{00bf}\u{00c0}\u{00ff}"
        );

        assert_eq!(hex_slice(&[0x00, 0xde, 0xad, 0xbe, 0xef]), "00deadbeef");

        assert_eq!(base64_slice(b"", false), "");
        assert_eq!(base64_slice(b"f", false), "Zg==");
        assert_eq!(base64_slice(b"fo", false), "Zm8=");
        assert_eq!(base64_slice(b"foo", false), "Zm9v");
        assert_eq!(base64_slice(&[0xfb, 0xff], false), "+/8=");
        assert_eq!(base64_slice(&[0xfb, 0xff], true), "-_8");
    }

    #[test]
    fn bounded_decoders_stop_at_max_bytes() {
        assert_eq!(hex_decode("41424344", None), b"ABCD");
        assert_eq!(hex_decode("41424344", Some(2)), b"AB");
        assert_eq!(hex_decode("41424344", Some(0)), b"");
        assert_eq!(hex_decode("41zz43", Some(4)), b"A");

        assert_eq!(base64_decode("SGVsbG8=", None), b"Hello");
        assert_eq!(base64_decode("SGVsbG8=", Some(2)), b"He");
        assert_eq!(base64_decode("SGVsbG8=", Some(3)), b"Hel");
        assert_eq!(base64_decode("  \n SGVsbG8=", Some(2)), b"He");
        assert_eq!(base64_decode("SGVsbG8=", Some(0)), b"");
        assert_eq!(base64_decode("SGVs\nbG8=", None), b"Hello");
        assert_eq!(base64_decode("SGVsbG8gV29ybGQh", Some(6)), b"Hello ");

        let mut buf3 = [0u8; 3];
        assert_eq!(base64_write(&mut buf3, "SGVsbG8="), 3);
        assert_eq!(&buf3, b"Hel");

        let payload: Vec<u8> = (0u32..4097).map(|i| ((i * 31 + 17) & 0xff) as u8).collect();
        for len in [0, 1, 2, 3, 4, 15, 16, 17, 4096, 4097] {
            let slice = &payload[..len];
            for url in [false, true] {
                let encoded = base64_slice(slice, url);
                assert_eq!(base64_decode(&encoded, None), slice);
            }
        }
    }

    #[test]
    fn string_length_utf8_matches_lossy_utf16_count() {
        let samples: &[&[u8]] = &[
            b"",
            b"plain ascii",
            "café € 😀".as_bytes(),
            &[0xff, b'a', 0xc3, 0x28, 0xf0, 0x9f, 0x98, 0x80, 0xe2, 0x82],
            &[0x80, 0x81, 0xc0, 0xaf],
        ];
        for &sample in samples {
            let expected = String::from_utf8_lossy(sample).encode_utf16().count();
            assert_eq!(string_length_utf8(sample), expected);
        }
    }

    #[test]
    fn index_of_and_byte_match_forward_and_backward() {
        let haystack = b"ababaXYZababa";
        assert_eq!(index_of(haystack, b"aba", 0, 10, 1, true), 0);
        assert_eq!(index_of(haystack, b"aba", 1, 10, 1, true), 2);
        assert_eq!(index_of(haystack, b"aba", 10, 10, 1, false), 10);
        assert_eq!(index_of(haystack, b"aba", 9, 10, 1, false), 8);
        assert_eq!(index_of(haystack, b"X", 0, 12, 1, true), 5);
        assert_eq!(index_of(haystack, b"a", 12, 12, 1, false), 12);

        // UCS-2 step=2 alignment
        let utf16 = b"a\0b\0a\0b\0";
        assert_eq!(index_of(utf16, b"b\0", 0, 6, 2, true), 2);
        assert_eq!(index_of(utf16, b"b\0", 6, 6, 2, false), 6);

        assert_eq!(index_of_byte(haystack, u32::from(b'a'), 1, 13, true), 2);
        assert_eq!(index_of_byte(haystack, u32::from(b'a'), 11, 13, false), 10);
        assert_eq!(index_of_byte(haystack, 256, 0, 13, true), -1);
    }

    #[test]
    fn net_ip_and_blocklist_helpers_match_node() {
        use super::{BlockListResource, ip_version, parse_ip};
        use ipnet::IpNet;

        assert_eq!(ip_version("127.0.0.1"), 4);
        assert_eq!(ip_version("01.2.3.4"), 0);
        assert_eq!(ip_version("::1"), 6);
        assert_eq!(ip_version("fe80::1%eth0"), 6);
        assert_eq!(ip_version("fe80::1%"), 0);
        assert_eq!(ip_version("fe80::1%a%b"), 0);
        assert_eq!(ip_version("bogus"), 0);

        assert_eq!(
            parse_ip("0:0:0:0:0:ffff:c000:0280", true)
                .map(|ip| ip.to_string())
                .as_deref(),
            Some("::ffff:192.0.2.128")
        );
        assert_eq!(
            parse_ip("fe80::1%eth0", true)
                .map(|ip| ip.to_string())
                .as_deref(),
            Some("fe80::1")
        );
        assert_eq!(
            "10.1.2.3/8".parse::<IpNet>().unwrap().trunc().to_string(),
            "10.0.0.0/8"
        );

        let mut list = BlockListResource::default();
        assert_eq!(list.add_subnet("10.0.0.0/8".parse().unwrap()), 1);
        assert!(list.matches(parse_ip("::ffff:10.1.2.3", true).unwrap()));
        assert_eq!(list.remove_subnet("10.0.0.0/8".parse().unwrap()), 0);

        assert_eq!(list.add_subnet("fc00::/7".parse().unwrap()), 1);
        assert!(!list.matches(parse_ip("10.1.2.3", false).unwrap()));
        list.clear();

        assert_eq!(
            list.add_address(parse_ip("::ffff:1.2.3.4", true).unwrap()),
            1
        );
        assert!(list.matches(parse_ip("1.2.3.4", false).unwrap()));
        // IPv4-mapped deduplication preserves the newest rule's family label.
        assert_eq!(list.add_address(parse_ip("1.2.3.4", false).unwrap()), 1);
        assert_eq!(list.format_rules(), ["Address: IPv4 1.2.3.4"]);
        assert_eq!(
            list.remove_address(parse_ip("::ffff:1.2.3.4", true).unwrap()),
            0
        );

        assert_eq!(
            list.add_range(
                parse_ip("1.2.3.0", false).unwrap(),
                parse_ip("1.2.3.9", false).unwrap(),
            ),
            1
        );
        assert!(list.matches(parse_ip("::ffff:1.2.3.4", true).unwrap()));
        list.clear();

        assert_eq!(
            list.add_range(
                parse_ip("::ffff:1.2.3.0", true).unwrap(),
                parse_ip("::ffff:1.2.3.9", true).unwrap(),
            ),
            1
        );
        assert!(list.matches(parse_ip("1.2.3.4", false).unwrap()));
    }
}
