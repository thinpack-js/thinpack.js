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

use thinpack_ops::{OpDecl, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_binding_ascii_slice(),
    op_binding_base64_decode(),
    op_binding_base64_slice(),
    op_binding_compare(),
    op_binding_errnos(),
    op_binding_hex_decode(),
    op_binding_hex_slice(),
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
];

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const BASE64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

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

fn hex_decode(value: &str, max_bytes: Option<usize>) -> Vec<u8> {
    let bytes = value.as_bytes();
    let limit = (bytes.len() / 2).min(max_bytes.unwrap_or(usize::MAX));
    let mut out = Vec::with_capacity(limit);
    for pair in bytes.as_chunks::<2>().0.iter().take(limit) {
        let (Some(high), Some(low)) = (hex_value(pair[0]), hex_value(pair[1])) else {
            break;
        };
        out.push((high << 4) | low);
    }
    out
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
    let digits = if url { BASE64_URL } else { BASE64 };
    let capacity = if url {
        (bytes.len() / 3) * 4
            + match bytes.len() % 3 {
                0 => 0,
                1 => 2,
                _ => 3,
            }
    } else {
        bytes.len().div_ceil(3) * 4
    };
    let mut out = Vec::with_capacity(capacity);
    let (chunks, remainder) = bytes.as_chunks::<3>();
    for &[first, second, third] in chunks {
        let triple = (u32::from(first) << 16) | (u32::from(second) << 8) | u32::from(third);
        out.push(digits[((triple >> 18) & 0x3f) as usize]);
        out.push(digits[((triple >> 12) & 0x3f) as usize]);
        out.push(digits[((triple >> 6) & 0x3f) as usize]);
        out.push(digits[(triple & 0x3f) as usize]);
    }
    match remainder {
        [first] => {
            let triple = u32::from(*first) << 16;
            out.push(digits[((triple >> 18) & 0x3f) as usize]);
            out.push(digits[((triple >> 12) & 0x3f) as usize]);
            if !url {
                out.push(b'=');
                out.push(b'=');
            }
        }
        [first, second] => {
            let triple = (u32::from(*first) << 16) | (u32::from(*second) << 8);
            out.push(digits[((triple >> 18) & 0x3f) as usize]);
            out.push(digits[((triple >> 12) & 0x3f) as usize]);
            out.push(digits[((triple >> 6) & 0x3f) as usize]);
            if !url {
                out.push(b'=');
            }
        }
        _ => {}
    }
    String::from_utf8(out).expect("base64 digits are valid ASCII")
}

fn base64_decode(value: &str, max_bytes: Option<usize>) -> Vec<u8> {
    let limit = max_bytes.unwrap_or(usize::MAX);
    if limit == 0 {
        return Vec::new();
    }
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity((bytes.len().saturating_mul(3) / 4).min(limit));
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in bytes {
        if byte == b'=' {
            break;
        }
        let Some(value) = base64_value(byte) else {
            continue;
        };
        accumulator = ((accumulator << 6) | u32::from(value)) & 0x00ff_ffff;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((accumulator >> bits) & 0xff) as u8);
            if out.len() == limit {
                break;
            }
        }
    }
    out
}

/// `Buffer#write` with `latin1` or `ascii`: Node writes the low byte of every
/// UTF-16 code unit, so `\u20ac` becomes `0xac`. The JS side sends only
/// well-formed strings here and slices `target` to the active write window.
#[op2(nofast)]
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
#[op2(nofast)]
#[number]
pub(crate) const fn op_binding_utf8_length(#[string] value: &str) -> usize {
    value.len()
}

/// Encodes `value` into `target`, never past `target.len()` bytes, and
/// returns the bytes written. A character that does not fit is not split.
#[op2(nofast)]
#[number]
pub(crate) fn op_binding_utf8_write(#[buffer] target: &mut [u8], #[string] value: &str) -> usize {
    utf8_write(target, value)
}

/// Encodes into the destination and returns the UTF-16 units read and bytes written.
#[op2]
#[serde]
pub(crate) fn op_binding_utf8_write_into(
    #[buffer] target: &mut [u8],
    #[string] value: &str,
) -> (u32, u32) {
    utf8_write_into(target, value)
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
#[op2(fast)]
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
#[op2(fast)]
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
#[op2(fast)]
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
#[op2(fast)]
pub(crate) fn op_binding_swap(#[buffer] bytes: &mut [u8], #[number] size: usize) {
    if size < 2 {
        return;
    }
    for group in bytes.chunks_exact_mut(size) {
        group.reverse();
    }
}

#[op2(fast)]
pub(crate) const fn op_binding_is_ascii(#[buffer] bytes: &[u8]) -> bool {
    bytes.is_ascii()
}

#[op2(fast)]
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

/// `Buffer.isLatin1`: every code unit is representable in Latin-1.
#[op2(fast)]
pub(crate) fn op_binding_is_latin1(#[string] value: &str) -> bool {
    if value.is_ascii() {
        return true;
    }
    value.chars().all(|character| u32::from(character) <= 0xff)
}

/// `Buffer#stringLength(input, 'utf8')`: the UTF-16 length of the decoded bytes.
#[op2(fast)]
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
}
