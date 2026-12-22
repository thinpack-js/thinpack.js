//! Pure-Rust WHATWG `TextDecoder` support for the four built-in encodings:
//! `utf-8`, `utf-16le`, `utf-16be`, and `windows-1252`. Legacy single-byte, CJK,
//! and ISO-2022-JP encodings live behind the lazy `encoding` capability.

const MAX_LABEL_LEN: usize = 17;
const UTF8_BOM: [u8; 3] = [0xef, 0xbb, 0xbf];
const UTF16LE_BOM: [u8; 2] = [0xff, 0xfe];
const UTF16BE_BOM: [u8; 2] = [0xfe, 0xff];

/// Windows-1252 mappings for bytes `0x80..=0x9F` (64 bytes total).
const WINDOWS_1252_80_9F: [u16; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039,
    0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BuiltinEncoding {
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
}

impl BuiltinEncoding {
    pub(crate) fn from_label(label: &str) -> Option<Self> {
        let trimmed = label
            .trim_matches(|ch| matches!(ch, '\t' | '\n' | '\x0c' | '\r' | ' '))
            .as_bytes();
        if trimmed.len() > MAX_LABEL_LEN || !trimmed.is_ascii() {
            return None;
        }
        let mut buf = [0u8; MAX_LABEL_LEN];
        let lower = &mut buf[..trimmed.len()];
        lower.copy_from_slice(trimmed);
        lower.make_ascii_lowercase();
        match &*lower {
            b"unicode-1-1-utf-8" | b"unicode11utf8" | b"unicode20utf8" | b"utf-8" | b"utf8"
            | b"x-unicode20utf8" => Some(Self::Utf8),
            b"csunicode" | b"iso-10646-ucs-2" | b"ucs-2" | b"unicode" | b"unicodefeff"
            | b"utf-16" | b"utf-16le" => Some(Self::Utf16Le),
            b"unicodefffe" | b"utf-16be" => Some(Self::Utf16Be),
            b"ansi_x3.4-1968" | b"ascii" | b"cp1252" | b"cp819" | b"csisolatin1" | b"ibm819"
            | b"iso-8859-1" | b"iso-ir-100" | b"iso8859-1" | b"iso88591" | b"iso_8859-1"
            | b"iso_8859-1:1987" | b"l1" | b"latin1" | b"us-ascii" | b"windows-1252"
            | b"x-cp1252" => Some(Self::Windows1252),
            _ => None,
        }
    }

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Utf8 => "utf-8",
            Self::Utf16Le => "utf-16le",
            Self::Utf16Be => "utf-16be",
            Self::Windows1252 => "windows-1252",
        }
    }
}

#[derive(Debug)]
pub(crate) enum BuiltinDecoder {
    Utf8 {
        pending: [u8; 3],
        pending_len: u8,
        bom_pending: bool,
    },
    Utf16 {
        big_endian: bool,
        lead_byte: Option<u8>,
        pending_high: Option<u16>,
        bom_pending: bool,
    },
    Windows1252,
}

impl BuiltinDecoder {
    pub(crate) const fn new(encoding: BuiltinEncoding, ignore_bom: bool) -> Self {
        match encoding {
            BuiltinEncoding::Utf8 => Self::Utf8 {
                pending: [0; 3],
                pending_len: 0,
                bom_pending: !ignore_bom,
            },
            BuiltinEncoding::Utf16Le => Self::Utf16 {
                big_endian: false,
                lead_byte: None,
                pending_high: None,
                bom_pending: !ignore_bom,
            },
            BuiltinEncoding::Utf16Be => Self::Utf16 {
                big_endian: true,
                lead_byte: None,
                pending_high: None,
                bom_pending: !ignore_bom,
            },
            BuiltinEncoding::Windows1252 => Self::Windows1252,
        }
    }

    pub(crate) fn decode(&mut self, bytes: &[u8], fatal: bool, last: bool) -> Option<String> {
        match self {
            Self::Utf8 {
                pending,
                pending_len,
                bom_pending,
            } => decode_utf8(pending, pending_len, bom_pending, bytes, fatal, last),
            Self::Utf16 {
                big_endian,
                lead_byte,
                pending_high,
                bom_pending,
            } => decode_utf16(
                *big_endian,
                lead_byte,
                pending_high,
                bom_pending,
                bytes,
                fatal,
                last,
            ),
            Self::Windows1252 => Some(decode_windows_1252(bytes)),
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "incomplete UTF-8 sequences and BOM prefixes are at most 3 bytes long"
)]
fn strip_utf8_bom<'a>(
    pending: &mut [u8; 3],
    pending_len: &mut u8,
    bom_pending: &mut bool,
    mut bytes: &'a [u8],
    last: bool,
) -> Option<&'a [u8]> {
    if !*bom_pending {
        return Some(bytes);
    }
    if *pending_len == 0 && bytes.len() >= UTF8_BOM.len() {
        *bom_pending = false;
        return Some(bytes.strip_prefix(&UTF8_BOM).unwrap_or(bytes));
    }
    let start = usize::from(*pending_len);
    let take = bytes.len().min(UTF8_BOM.len() - start);
    pending[start..start + take].copy_from_slice(&bytes[..take]);
    let len = start + take;
    *pending_len = len as u8;
    bytes = &bytes[take..];

    if pending[..len] != UTF8_BOM[..len] {
        *bom_pending = false;
    } else if len == UTF8_BOM.len() {
        *pending_len = 0;
        *bom_pending = false;
    } else if !last {
        return None;
    } else {
        *bom_pending = false;
    }
    Some(bytes)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "incomplete UTF-8 sequences are at most 3 bytes long"
)]
fn decode_utf8_pending<'a>(
    pending: &mut [u8; 3],
    pending_len: &mut u8,
    bytes: &'a [u8],
    out: &mut String,
    fatal: bool,
    last: bool,
) -> Option<(bool, &'a [u8])> {
    let old_pending = usize::from(*pending_len);
    if old_pending == 0 {
        return Some((false, bytes));
    }
    let take = bytes.len().min(3);
    let mut head = [0u8; 6];
    head[..old_pending].copy_from_slice(&pending[..old_pending]);
    head[old_pending..old_pending + take].copy_from_slice(&bytes[..take]);
    let head = &head[..old_pending + take];

    let mut offset = 0;
    while offset < old_pending {
        match std::str::from_utf8(&head[offset..]) {
            Ok(valid) => {
                out.push_str(valid);
                offset = head.len();
                break;
            }
            Err(err) => {
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    let valid = std::str::from_utf8(&head[offset..offset + valid_len])
                        .expect("prefix up to valid_up_to is valid UTF-8");
                    out.push_str(valid);
                }
                offset += valid_len;
                if offset >= old_pending {
                    break;
                }
                if let Some(invalid_len) = err.error_len() {
                    if fatal {
                        return None;
                    }
                    out.push('\u{FFFD}');
                    offset += invalid_len;
                } else {
                    if last {
                        if fatal {
                            return None;
                        }
                        out.push('\u{FFFD}');
                        *pending_len = 0;
                    } else {
                        let tail = &head[offset..];
                        pending[..tail.len()].copy_from_slice(tail);
                        *pending_len = tail.len() as u8;
                    }
                    return Some((true, &[]));
                }
            }
        }
    }
    *pending_len = 0;
    Some((false, &bytes[offset.saturating_sub(old_pending)..]))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "incomplete UTF-8 sequences are at most 3 bytes long"
)]
fn decode_utf8(
    pending: &mut [u8; 3],
    pending_len: &mut u8,
    bom_pending: &mut bool,
    bytes: &[u8],
    fatal: bool,
    last: bool,
) -> Option<String> {
    let Some(bytes) = strip_utf8_bom(pending, pending_len, bom_pending, bytes, last) else {
        return Some(String::new());
    };
    let mut out = String::new();
    let (finished, mut rest) =
        decode_utf8_pending(pending, pending_len, bytes, &mut out, fatal, last)?;
    if finished {
        return Some(out);
    }
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                out.push_str(valid);
                break;
            }
            Err(err) => {
                if out.is_empty() {
                    out.reserve(rest.len());
                }
                let valid_len = err.valid_up_to();
                if valid_len > 0 {
                    let valid = std::str::from_utf8(&rest[..valid_len])
                        .expect("prefix up to valid_up_to is valid UTF-8");
                    out.push_str(valid);
                }
                rest = &rest[valid_len..];
                if let Some(invalid_len) = err.error_len() {
                    if fatal {
                        return None;
                    }
                    out.push('\u{FFFD}');
                    rest = &rest[invalid_len..];
                } else {
                    if last {
                        if fatal {
                            return None;
                        }
                        out.push('\u{FFFD}');
                    } else {
                        pending[..rest.len()].copy_from_slice(rest);
                        *pending_len = rest.len() as u8;
                    }
                    break;
                }
            }
        }
    }
    Some(out)
}

fn decode_utf16(
    big_endian: bool,
    lead_byte: &mut Option<u8>,
    pending_high: &mut Option<u16>,
    bom_pending: &mut bool,
    mut bytes: &[u8],
    fatal: bool,
    last: bool,
) -> Option<String> {
    let bom = if big_endian { UTF16BE_BOM } else { UTF16LE_BOM };
    if *bom_pending {
        if lead_byte.is_none() && bytes.len() >= bom.len() {
            *bom_pending = false;
            if bytes.starts_with(&bom) {
                bytes = &bytes[bom.len()..];
            }
        } else {
            if lead_byte.is_none()
                && let Some((&first, rest)) = bytes.split_first()
            {
                *lead_byte = Some(first);
                bytes = rest;
            }
            if let Some(first) = *lead_byte {
                if let Some(&second) = bytes.first() {
                    *bom_pending = false;
                    if [first, second] == bom {
                        *lead_byte = None;
                        bytes = &bytes[1..];
                    }
                } else if !last {
                    return Some(String::new());
                } else {
                    *bom_pending = false;
                }
            } else {
                return Some(String::new());
            }
        }
    }

    let mut out = if bytes.is_empty() {
        String::new()
    } else {
        String::with_capacity(bytes.len())
    };
    let pair = |b0: u8, b1: u8| {
        if big_endian {
            u16::from_be_bytes([b0, b1])
        } else {
            u16::from_le_bytes([b0, b1])
        }
    };

    if let Some(first) = *lead_byte
        && let Some((&second, rest)) = bytes.split_first()
    {
        *lead_byte = None;
        if !push_utf16_unit(pair(first, second), pending_high, &mut out, fatal) {
            return None;
        }
        bytes = rest;
    }

    let (units, remainder) = bytes.as_chunks::<2>();
    for &[b0, b1] in units {
        if !push_utf16_unit(pair(b0, b1), pending_high, &mut out, fatal) {
            return None;
        }
    }
    if let [byte] = remainder {
        *lead_byte = Some(*byte);
    }

    if last {
        let had_surrogate = pending_high.take().is_some();
        let had_byte = lead_byte.take().is_some();
        if had_surrogate || had_byte {
            if fatal {
                return None;
            }
            out.push('\u{FFFD}');
        }
    }
    Some(out)
}

fn push_utf16_unit(
    unit: u16,
    pending_high: &mut Option<u16>,
    out: &mut String,
    fatal: bool,
) -> bool {
    if let Some(high) = pending_high.take() {
        if (0xdc00..=0xdfff).contains(&unit) {
            let scalar = 0x1_0000 + ((u32::from(high - 0xd800) << 10) | u32::from(unit - 0xdc00));
            out.push(char::from_u32(scalar).expect("surrogate pair yields a Unicode scalar"));
            return true;
        }
        if fatal {
            return false;
        }
        out.push('\u{FFFD}');
    }
    match unit {
        0xd800..=0xdbff => {
            *pending_high = Some(unit);
        }
        0xdc00..=0xdfff => {
            if fatal {
                return false;
            }
            out.push('\u{FFFD}');
        }
        _ => {
            out.push(char::from_u32(u32::from(unit)).expect("BMP code unit is a Unicode scalar"));
        }
    }
    true
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        return String::from_utf8(bytes.to_vec()).expect("ASCII bytes are valid UTF-8");
    }
    let mut out = Vec::with_capacity(bytes.len().saturating_mul(2));
    for &byte in bytes {
        if byte < 0x80 {
            out.push(byte);
        } else if byte >= 0xa0 {
            out.push(0xc0 | (byte >> 6));
            out.push(0x80 | (byte & 0x3f));
        } else {
            let code = WINDOWS_1252_80_9F[usize::from(byte - 0x80)];
            let ch =
                char::from_u32(u32::from(code)).expect("windows-1252 entry is a Unicode scalar");
            let mut buf = [0u8; 3];
            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
        }
    }
    String::from_utf8(out).expect("windows-1252 UTF-8 encoding is valid")
}

#[cfg(test)]
mod tests {
    use super::{BuiltinDecoder, BuiltinEncoding};

    fn decode(label: &str, bytes: &[u8], fatal: bool, ignore_bom: bool) -> Option<String> {
        let mut decoder = BuiltinDecoder::new(BuiltinEncoding::from_label(label)?, ignore_bom);
        decoder.decode(bytes, fatal, true)
    }

    #[test]
    fn resolves_builtin_labels_and_rejects_legacy_or_non_ascii() {
        let cases = [
            ("utf-8", "utf-8"),
            ("  UTF-8\n", "utf-8"),
            ("\tutf8\x0c", "utf-8"),
            ("unicode-1-1-utf-8", "utf-8"),
            ("x-unicode20utf8", "utf-8"),
            ("utf-16", "utf-16le"),
            ("utf-16le", "utf-16le"),
            ("ucs-2", "utf-16le"),
            ("iso-10646-ucs-2", "utf-16le"),
            ("unicode", "utf-16le"),
            ("unicodefeff", "utf-16le"),
            ("utf-16be", "utf-16be"),
            ("unicodefffe", "utf-16be"),
            ("windows-1252", "windows-1252"),
            ("latin1", "windows-1252"),
            ("ascii", "windows-1252"),
            ("us-ascii", "windows-1252"),
            ("iso-8859-1", "windows-1252"),
            ("iso_8859-1:1987", "windows-1252"),
            ("ansi_x3.4-1968", "windows-1252"),
            ("cp1252", "windows-1252"),
            ("x-cp1252", "windows-1252"),
        ];
        for (label, expected) in cases {
            assert_eq!(
                BuiltinEncoding::from_label(label).map(BuiltinEncoding::name),
                Some(expected),
                "{label}"
            );
        }
        for rejected in [
            "shift_jis",
            "gb18030",
            "windows-1251",
            "replacement",
            "utf-32",
            "windo\u{212a}s-1252",
            "\u{00a0}utf-8",
        ] {
            assert_eq!(BuiltinEncoding::from_label(rejected), None, "{rejected:?}");
        }
    }

    #[test]
    fn decodes_utf8_bom_invalid_and_streaming() {
        assert_eq!(
            decode("utf-8", &[0xef, 0xbb, 0xbf, 0x41], false, false).as_deref(),
            Some("A")
        );
        assert_eq!(
            decode("utf-8", &[0xef, 0xbb, 0xbf, 0x41], false, true).as_deref(),
            Some("\u{feff}A")
        );
        assert_eq!(decode("utf-8", &[0xc3, 0x28], true, false), None);
        assert_eq!(
            decode("utf-8", &[0xc3, 0x28], false, false).as_deref(),
            Some("\u{fffd}(")
        );

        let mut split_bom = BuiltinDecoder::new(BuiltinEncoding::Utf8, false);
        assert_eq!(split_bom.decode(&[0xef], false, false).as_deref(), Some(""));
        assert_eq!(
            split_bom
                .decode(&[0xbb, 0xbf, 0x41], false, false)
                .as_deref(),
            Some("A")
        );
        assert_eq!(
            split_bom
                .decode(&[0xef, 0xbb, 0xbf], false, true)
                .as_deref(),
            Some("\u{feff}")
        );

        let mut broken_bom = BuiltinDecoder::new(BuiltinEncoding::Utf8, false);
        assert_eq!(
            broken_bom.decode(&[0xef, 0xbb], false, false).as_deref(),
            Some("")
        );
        assert_eq!(
            broken_bom.decode(&[0x41], false, true).as_deref(),
            Some("\u{fffd}A")
        );

        let mut emoji = BuiltinDecoder::new(BuiltinEncoding::Utf8, false);
        assert_eq!(emoji.decode(&[0xf0], true, false).as_deref(), Some(""));
        assert_eq!(
            emoji.decode(&[0x9f, 0x98], true, false).as_deref(),
            Some("")
        );
        assert_eq!(emoji.decode(&[0x80], true, true).as_deref(), Some("😀"));

        let mut trunc = BuiltinDecoder::new(BuiltinEncoding::Utf8, false);
        assert_eq!(
            trunc.decode(&[0xef, 0xbb], true, false).as_deref(),
            Some("")
        );
        assert_eq!(trunc.decode(&[], true, true), None);
    }

    #[test]
    fn decodes_utf16_bom_surrogates_and_streaming() {
        assert_eq!(
            decode("utf-16le", &[0xff, 0xfe, 0x41, 0x00], false, false).as_deref(),
            Some("A")
        );
        assert_eq!(
            decode("utf-16be", &[0xfe, 0xff, 0x00, 0x41], false, false).as_deref(),
            Some("A")
        );
        assert_eq!(
            decode("utf-16be", &[0xfe, 0xff, 0x00, 0x41], false, true).as_deref(),
            Some("\u{feff}A")
        );
        assert_eq!(
            decode("utf-16le", &[0x3d, 0xd8, 0x00, 0xde], true, false).as_deref(),
            Some("😀")
        );
        assert_eq!(
            decode(
                "utf-16le",
                &[0x00, 0xd8, 0x3d, 0xd8, 0x00, 0xde],
                false,
                false
            )
            .as_deref(),
            Some("\u{fffd}😀")
        );
        assert_eq!(decode("utf-16le", &[0x00, 0xd8], true, false), None);
        assert_eq!(decode("utf-16le", &[0x00, 0xdc], true, false), None);
        assert_eq!(decode("utf-16be", &[0x00], true, false), None);
        assert_eq!(
            decode("utf-16le", &[0x00, 0xd8, 0x41], false, false).as_deref(),
            Some("\u{fffd}")
        );

        let mut split = BuiltinDecoder::new(BuiltinEncoding::Utf16Be, false);
        assert_eq!(split.decode(&[0xfe], true, false).as_deref(), Some(""));
        assert_eq!(
            split.decode(&[0xff, 0xd8], true, false).as_deref(),
            Some("")
        );
        assert_eq!(
            split.decode(&[0x3d, 0xde], true, false).as_deref(),
            Some("")
        );
        assert_eq!(split.decode(&[0x00], true, true).as_deref(), Some("😀"));
    }

    #[test]
    fn decodes_windows_1252() {
        assert_eq!(
            decode("windows-1252", &[0x80, 0x82, 0x91, 0x9f], true, false).as_deref(),
            Some("€‚‘Ÿ")
        );
        assert_eq!(
            decode("latin1", b"caf\xe9", true, false).as_deref(),
            Some("café")
        );
    }
}
