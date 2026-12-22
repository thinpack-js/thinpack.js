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

use base64ct::{Base64, Base64UrlUnpadded, Encoding as _};
use encoding_rs::{CoderResult, Decoder, DecoderResult, Encoding, REPLACEMENT};
use ipnet::IpNet;
use thinpack_engine::ResourceId;
use thinpack_ops::{OpDecl, OpState, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_binding_ascii_slice(),
    op_binding_base64_decode(),
    op_binding_base64_slice(),
    op_binding_base64_write(),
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
    op_net_blocklist_check(),
    op_net_canonical_ip(),
    op_net_compare_ip(),
    op_net_is_ip(),
    op_net_normalize_subnet(),
    op_text_decoder_close(),
    op_text_decoder_decode(),
    op_text_decoder_decode_once(),
    op_text_decoder_label(),
];

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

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

fn latin1_slice(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        return String::from_utf8(bytes.to_vec()).expect("ASCII bytes are valid UTF-8");
    }
    let non_ascii = bytes.iter().filter(|&&byte| byte >= 0x80).count();
    let mut out = Vec::with_capacity(bytes.len() + non_ascii);
    for &byte in bytes {
        if byte < 0x80 {
            out.push(byte);
        } else {
            out.push(0xc0 | (byte >> 6));
            out.push(0x80 | (byte & 0x3f));
        }
    }
    String::from_utf8(out).expect("Latin-1 UTF-8 encoding is valid")
}

fn hex_slice(bytes: &[u8]) -> String {
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX_DIGITS[usize::from(byte >> 4)]);
        out.push(HEX_DIGITS[usize::from(byte & 0x0f)]);
    }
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

fn base64_slice(bytes: &[u8], url: bool) -> String {
    if url {
        Base64UrlUnpadded::encode_string(bytes)
    } else {
        Base64::encode_string(bytes)
    }
}

fn base64_decode_into(value: &str, limit: usize, mut emit: impl FnMut(u8)) {
    if limit == 0 {
        return;
    }
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    let mut written = 0;
    for &byte in value.as_bytes() {
        if byte == b'=' {
            break;
        }
        let Some(digit) = base64_value(byte) else {
            continue;
        };
        accumulator = ((accumulator << 6) | u32::from(digit)) & 0x00ff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            emit(((accumulator >> bits) & 0xff) as u8);
            written += 1;
            if written == limit {
                break;
            }
        }
    }
}

fn base64_decode(value: &str, max_bytes: Option<usize>) -> Vec<u8> {
    let limit = max_bytes.unwrap_or(usize::MAX);
    let mut out = Vec::with_capacity((value.len().saturating_mul(3) / 4).min(limit));
    base64_decode_into(value, limit, |byte| out.push(byte));
    out
}

fn base64_write(target: &mut [u8], value: &str) -> usize {
    let mut written = 0;
    base64_decode_into(value, target.len(), |byte| {
        target[written] = byte;
        written += 1;
    });
    written
}

/// `Buffer#write` with `latin1` or `ascii`: Node writes the low byte of every
/// UTF-16 code unit, so `\u20ac` becomes `0xac`. The JS side sends only
/// well-formed strings here and slices `target` to the active write window.
#[op2]
#[number]
pub(crate) fn op_binding_latin1_write(#[buffer] target: &mut [u8], #[string] value: &str) -> usize {
    latin1_write(target, value)
}

/// Encodes `value` directly to UTF-8 bytes, replacing unpaired surrogates with U+FFFD.
#[op2]
#[buffer]
pub(crate) const fn op_binding_utf8_encode(#[string] value: String) -> Vec<u8> {
    value.into_bytes()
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

/// Decodes `bytes` as UTF-8. When `fatal` is true, returns `None` on invalid UTF-8
/// instead of substituting U+FFFD.
#[op2]
#[string]
pub(crate) fn op_binding_utf8_decode(#[buffer] bytes: &[u8], fatal: bool) -> Option<String> {
    if fatal {
        std::str::from_utf8(bytes).ok().map(str::to_owned)
    } else {
        Some(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Decodes `bytes[start..end]` as UTF-8, replacing malformed sequences with
/// U+FFFD the way `Buffer#toString` does.
#[op2]
#[string]
pub(crate) fn op_binding_utf8_slice(
    #[buffer] bytes: &[u8],
    #[number] start: usize,
    #[number] end: usize,
) -> String {
    let (start, end) = clamp_range(bytes.len(), start, end);
    String::from_utf8_lossy(&bytes[start..end]).into_owned()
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

/// `Buffer#toString('ascii')`.
#[op2]
#[string]
pub(crate) fn op_binding_ascii_slice(#[buffer] bytes: &[u8]) -> String {
    ascii_slice(bytes)
}

/// `Buffer#toString('latin1')`.
#[op2]
#[string]
pub(crate) fn op_binding_latin1_slice(#[buffer] bytes: &[u8]) -> String {
    latin1_slice(bytes)
}

/// `Buffer#toString('hex')`.
#[op2]
#[string]
pub(crate) fn op_binding_hex_slice(#[buffer] bytes: &[u8]) -> String {
    hex_slice(bytes)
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

/// `Buffer#toString('base64')` and `Buffer#toString('base64url')`.
#[op2]
#[string]
pub(crate) fn op_binding_base64_slice(#[buffer] bytes: &[u8], url: bool) -> String {
    base64_slice(bytes, url)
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

const fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    }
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
    let mut flags = vec![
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
    ];
    #[cfg(target_os = "linux")]
    flags.extend([("O_NOATIME", libc::O_NOATIME), ("O_DIRECT", libc::O_DIRECT)]);
    flags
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

fn lookup_encoding(label: &str) -> Option<&'static Encoding> {
    Encoding::for_label(label.as_bytes()).filter(|&encoding| encoding != REPLACEMENT)
}

fn new_decoder(encoding: &'static Encoding, ignore_bom: bool) -> Decoder {
    if ignore_bom {
        encoding.new_decoder_without_bom_handling()
    } else {
        encoding.new_decoder()
    }
}

fn decode_bytes(decoder: &mut Decoder, bytes: &[u8], fatal: bool, last: bool) -> Option<String> {
    let mut out = String::with_capacity(bytes.len().saturating_add(16));
    let mut offset = 0;
    loop {
        let (done, read) = if fatal {
            let (result, read) =
                decoder.decode_to_string_without_replacement(&bytes[offset..], &mut out, last);
            match result {
                DecoderResult::InputEmpty => (true, read),
                DecoderResult::OutputFull => (false, read),
                DecoderResult::Malformed(_, _) => return None,
            }
        } else {
            let (result, read, _) = decoder.decode_to_string(&bytes[offset..], &mut out, last);
            (matches!(result, CoderResult::InputEmpty), read)
        };
        offset += read;
        if done {
            return Some(out);
        }
        let extra = decoder
            .max_utf8_buffer_length(bytes.len() - offset)
            .unwrap_or(16)
            .max(16);
        out.reserve(extra);
    }
}

/// Resolves a WHATWG `TextDecoder` label to its lowercase canonical name,
/// rejecting the `replacement` encoding to match Node.
#[op2]
#[string]
pub(crate) fn op_text_decoder_label(#[string] label: &str) -> Option<String> {
    lookup_encoding(label).map(|encoding| encoding.name().to_ascii_lowercase())
}

/// Fast non-streaming decode returning the decoded string directly without
/// serde tuple allocation or `OpState` access.
#[op2]
#[string]
pub(crate) fn op_text_decoder_decode_once(
    #[string] encoding: &str,
    #[buffer] bytes: &[u8],
    fatal: bool,
    ignore_bom: bool,
) -> Option<String> {
    let enc = lookup_encoding(encoding)?;
    let mut decoder = new_decoder(enc, ignore_bom);
    decode_bytes(&mut decoder, bytes, fatal, true)
}

/// Decodes `bytes` using `encoding_rs`. Non-streaming calls avoid allocating an
/// `OpState` slot; streaming calls keep a `Decoder` resource alive until `!stream`
/// or a fatal decoding error.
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
            let decoder = state.get_resource_mut::<Decoder>(resource_id)?;
            decode_bytes(decoder, bytes, fatal, false)
        } else {
            let mut decoder = state.take_resource::<Decoder>(resource_id)?;
            decode_bytes(&mut decoder, bytes, fatal, true)
        };
        let Some(text) = decoded else {
            if stream {
                let _ = state.remove_resource(resource_id);
            }
            return None;
        };
        return Some((stream.then_some(id), text));
    }

    let enc = lookup_encoding(encoding)?;
    let mut decoder = new_decoder(enc, ignore_bom);
    let text = decode_bytes(&mut decoder, bytes, fatal, last)?;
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

fn matches_rule(addr: IpAddr, rule: &str) -> bool {
    if let Some(rest) = rule.strip_prefix("Address: ") {
        let Some((family, value)) = rest.split_once(' ') else {
            return false;
        };
        let Some(target) = parse_ip(value, family == "IPv6") else {
            return false;
        };
        return matches_range(addr, target, target);
    }
    if let Some(rest) = rule.strip_prefix("Range: ") {
        let Some((family, bounds)) = rest.split_once(' ') else {
            return false;
        };
        let Some((start, end)) = bounds.split_once('-') else {
            return false;
        };
        let ipv6 = family == "IPv6";
        let (Some(start), Some(end)) = (parse_ip(start, ipv6), parse_ip(end, ipv6)) else {
            return false;
        };
        return matches_range(addr, start, end);
    }
    if let Some(rest) = rule.strip_prefix("Subnet: ") {
        let Some((_, cidr)) = rest.split_once(' ') else {
            return false;
        };
        return cidr
            .parse::<IpNet>()
            .is_ok_and(|subnet| matches_subnet(addr, subnet));
    }
    false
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

/// Normalizes a subnet/CIDR network and prefix length into canonical `addr/prefix`.
#[op2]
#[string]
pub(crate) fn op_net_normalize_subnet(
    #[string] network: &str,
    #[smi] prefix: u8,
    ipv6: bool,
) -> Option<String> {
    let addr = parse_ip(network, ipv6)?;
    IpNet::new(addr, prefix)
        .ok()
        .map(|net| net.trunc().to_string())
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

/// Checks whether `address` matches any rule line in `BlockList#rules`.
#[op2]
pub(crate) fn op_net_blocklist_check(
    #[string] address: &str,
    ipv6: bool,
    #[serde] rules: Vec<String>,
) -> bool {
    let Some(addr) = parse_ip(address, ipv6) else {
        return false;
    };
    rules.into_iter().any(|rule| matches_rule(addr, &rule))
}

#[cfg(test)]
mod tests {
    use super::{
        ascii_slice, base64_decode, base64_slice, format_constants, hex_decode, hex_slice,
        index_of, index_of_byte, latin1_slice, latin1_write, string_length_utf8, utf8_write,
        utf8_write_into,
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
        assert_eq!(base64_decode("  \n SGVsbG8=", Some(2)), b"He");
        assert_eq!(base64_decode("SGVsbG8=", Some(0)), b"");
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
    fn format_constants_joins_with_newlines() {
        assert_eq!(format_constants(&[]), "");
        assert_eq!(format_constants(&[("A", 1), ("B", 22)]), "A=1\nB=22");
    }

    #[test]
    fn text_decoder_resolves_labels_and_rejects_unsupported() {
        use super::lookup_encoding;

        let aliases: &[(&str, &str)] = &[
            ("shift_jis", "shift_jis"),
            ("SHIFT-JIS", "shift_jis"),
            ("ms932", "shift_jis"),
            ("windows-31j", "shift_jis"),
            ("sjis", "shift_jis"),
            ("euc-jp", "euc-jp"),
            ("euc-kr", "euc-kr"),
            ("windows-949", "euc-kr"),
            ("gbk", "gbk"),
            ("gb2312", "gbk"),
            ("gb18030", "gb18030"),
            ("big5", "big5"),
            ("big5-hkscs", "big5"),
            ("iso-2022-jp", "iso-2022-jp"),
            ("csiso2022jp", "iso-2022-jp"),
            ("ibm866", "ibm866"),
            ("cp866", "ibm866"),
            ("koi8-r", "koi8-r"),
            ("koi8-u", "koi8-u"),
            ("macintosh", "macintosh"),
            ("x-mac-roman", "macintosh"),
            ("x-mac-cyrillic", "x-mac-cyrillic"),
            ("windows-874", "windows-874"),
            ("tis-620", "windows-874"),
            ("windows-1250", "windows-1250"),
            ("windows-1251", "windows-1251"),
            ("windows-1252", "windows-1252"),
            ("latin1", "windows-1252"),
            ("ascii", "windows-1252"),
            ("iso-8859-1", "windows-1252"),
            ("iso-8859-2", "iso-8859-2"),
            ("iso-8859-6", "iso-8859-6"),
            ("iso-8859-8-i", "iso-8859-8-i"),
            ("logical", "iso-8859-8-i"),
            ("x-user-defined", "x-user-defined"),
            ("utf-16be", "utf-16be"),
            ("unicodefffe", "utf-16be"),
            ("utf-16", "utf-16le"),
            ("ucs-2", "utf-16le"),
            ("unicode", "utf-16le"),
            ("  UTF-8\n", "utf-8"),
        ];
        for &(label, expected) in aliases {
            assert_eq!(
                lookup_encoding(label)
                    .map(|e| e.name().to_ascii_lowercase())
                    .as_deref(),
                Some(expected),
                "{label}"
            );
        }
        assert_eq!(lookup_encoding("replacement"), None);
        assert_eq!(lookup_encoding("iso-2022-cn"), None);
        assert_eq!(lookup_encoding("hz-gb-2312"), None);
        assert_eq!(lookup_encoding("utf-32"), None);
        assert_eq!(lookup_encoding("windo\u{212a}s-1252"), None);
    }

    type DecodeCase = (
        &'static str,
        &'static [u8],
        bool,
        bool,
        Option<&'static str>,
    );

    const DECODE_CASES: &[DecodeCase] = &[
        ("utf-8", &[0xef, 0xbb, 0xbf, 0x41], false, false, Some("A")),
        (
            "utf-8",
            &[0xef, 0xbb, 0xbf, 0x41],
            false,
            true,
            Some("\u{feff}A"),
        ),
        ("utf-8", &[0xc3, 0x28], true, false, None),
        (
            "windows-1252",
            &[0x80, 0x82, 0x91, 0x9f],
            false,
            false,
            Some("€‚‘Ÿ"),
        ),
        (
            "shift_jis",
            &[0x81, 0x7f],
            false,
            false,
            Some("\u{fffd}\u{007f}"),
        ),
        ("shift_jis", &[0x82, 0x40], false, false, Some("\u{fffd}@")),
        ("shift_jis", &[0x82, 0x40], true, false, None),
        ("euc-jp", &[0x8f, 0xa2, 0xaf], false, false, Some("˘")),
        ("big5", &[0x87, 0x40], false, false, Some("䏰")),
        ("euc-kr", &[0x81, 0x41], false, false, Some("갂")),
        (
            "gb18030",
            &[0xd6, 0xd0, 0xce, 0xc4, 0x94, 0x39, 0xfc, 0x36],
            false,
            false,
            Some("中文😀"),
        ),
        (
            "gb18030",
            &[0x84, 0x31, 0x95, 0x33],
            false,
            false,
            Some("\u{feff}"),
        ),
        (
            "gb18030",
            &[0x81, 0x30, 0x41],
            false,
            false,
            Some("\u{fffd}0A"),
        ),
        (
            "gb18030",
            &[0x90, 0x30, 0x81, 0x30],
            false,
            false,
            Some("\u{10000}"),
        ),
        (
            "iso-2022-jp",
            &[0x1b, 0x24, 0x4a],
            false,
            false,
            Some("\u{fffd}$J"),
        ),
        (
            "iso-2022-jp",
            &[
                0x1b, 0x24, 0x42, 0x24, 0x22, 0x24, 0x24, 0x24, 0x26, 0x1b, 0x28, 0x42,
            ],
            false,
            false,
            Some("あいう"),
        ),
        (
            "windows-874",
            &[0xc0, 0xd2, 0xc9, 0xd2, 0xe4, 0xb7, 0xc2],
            false,
            false,
            Some("ภาษาไทย"),
        ),
        (
            "windows-1255",
            &[0xf9, 0xec, 0xe5, 0xed],
            false,
            false,
            Some("שלום"),
        ),
        (
            "iso-8859-7",
            &[0xc5, 0xeb, 0xeb, 0xe7, 0xed, 0xe9, 0xea, 0xdc],
            false,
            false,
            Some("Ελληνικά"),
        ),
        (
            "koi8-r",
            &[0xf0, 0xd2, 0xc9, 0xd7, 0xc5, 0xd4],
            false,
            false,
            Some("Привет"),
        ),
        (
            "x-mac-cyrillic",
            &[0x8f, 0xf0, 0xe8, 0xe2, 0xe5, 0xf2],
            false,
            false,
            Some("Привет"),
        ),
        (
            "macintosh",
            &[0x63, 0x61, 0x66, 0x8e],
            false,
            false,
            Some("café"),
        ),
        (
            "ibm866",
            &[0x8f, 0xe0, 0xa8, 0xa2, 0xa5, 0xe2],
            false,
            false,
            Some("Привет"),
        ),
        (
            "x-user-defined",
            &[0x41, 0x80, 0xff],
            true,
            false,
            Some("A\u{f780}\u{f7ff}"),
        ),
        (
            "utf-16be",
            &[0xfe, 0xff, 0x00, 0x41],
            false,
            false,
            Some("A"),
        ),
        (
            "utf-16be",
            &[0xfe, 0xff, 0x00, 0x41],
            false,
            true,
            Some("\u{feff}A"),
        ),
        (
            "unicodefffe",
            &[0x00, 0x41, 0x00, 0x42],
            false,
            false,
            Some("AB"),
        ),
        ("euc-jp", &[0x8e, 0x41], true, false, None),
        ("euc-kr", &[0xff], true, false, None),
        ("big5", &[0x81, 0x7f], true, false, None),
        ("gbk", &[0xff], true, false, None),
        ("gb18030", &[0x81, 0x30, 0x81], true, false, None),
        ("iso-2022-jp", &[0x80], true, false, None),
        ("iso-8859-6", &[0xa1], true, false, None),
    ];

    #[test]
    fn text_decoder_decodes_legacy_and_streaming() {
        use super::{decode_bytes, lookup_encoding, new_decoder};

        let decode = |label: &str, bytes: &[u8], fatal: bool, ignore_bom: bool| {
            let mut dec = new_decoder(lookup_encoding(label).unwrap(), ignore_bom);
            decode_bytes(&mut dec, bytes, fatal, true)
        };
        for &(label, bytes, fatal, ignore_bom, expected) in DECODE_CASES {
            assert_eq!(
                decode(label, bytes, fatal, ignore_bom).as_deref(),
                expected,
                "{label} {bytes:02x?} fatal={fatal}"
            );
        }
    }

    #[test]
    fn text_decoder_streams_multibyte_sequences() {
        use super::{decode_bytes, lookup_encoding, new_decoder};

        let mut gb = new_decoder(lookup_encoding("gb18030").unwrap(), false);
        assert_eq!(
            decode_bytes(&mut gb, &[0x94], false, false).as_deref(),
            Some("")
        );
        assert_eq!(
            decode_bytes(&mut gb, &[0x39], false, false).as_deref(),
            Some("")
        );
        assert_eq!(
            decode_bytes(&mut gb, &[0xfc], false, false).as_deref(),
            Some("")
        );
        assert_eq!(
            decode_bytes(&mut gb, &[0x36], false, true).as_deref(),
            Some("😀")
        );

        let mut sjis = new_decoder(lookup_encoding("shift_jis").unwrap(), false);
        assert_eq!(
            decode_bytes(&mut sjis, &[0x82], true, false).as_deref(),
            Some("")
        );
        assert_eq!(decode_bytes(&mut sjis, &[], true, true), None);

        let mut iso = new_decoder(lookup_encoding("iso-2022-jp").unwrap(), false);
        assert_eq!(
            decode_bytes(&mut iso, &[0x1b, 0x24], false, false).as_deref(),
            Some("")
        );
        assert_eq!(
            decode_bytes(&mut iso, &[0x42, 0x24], false, false).as_deref(),
            Some("")
        );
        assert_eq!(
            decode_bytes(&mut iso, &[0x22, 0x1b, 0x28], false, false).as_deref(),
            Some("あ")
        );
        assert_eq!(
            decode_bytes(&mut iso, &[0x42], false, true).as_deref(),
            Some("")
        );
    }

    #[test]
    fn net_ip_and_blocklist_helpers_match_node() {
        use super::{ip_version, matches_rule, parse_ip};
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
        assert!(matches_rule(
            parse_ip("::ffff:10.1.2.3", true).unwrap(),
            "Subnet: IPv4 10.0.0.0/8"
        ));
        assert!(!matches_rule(
            parse_ip("10.1.2.3", false).unwrap(),
            "Subnet: IPv6 fc00::/7"
        ));
        assert!(matches_rule(
            parse_ip("1.2.3.4", false).unwrap(),
            "Address: IPv6 ::ffff:1.2.3.4"
        ));
        assert!(matches_rule(
            parse_ip("::ffff:1.2.3.4", true).unwrap(),
            "Range: IPv4 1.2.3.0-1.2.3.9"
        ));
        assert!(matches_rule(
            parse_ip("1.2.3.4", false).unwrap(),
            "Range: IPv6 ::ffff:1.2.3.0-::ffff:1.2.3.9"
        ));
    }
}
