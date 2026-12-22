use encoding_rs::{CoderResult, Decoder, DecoderResult, Encoding, REPLACEMENT};
use thinpack_engine::ResourceId;
use thinpack_ops::{OpDecl, OpState, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_legacy_decoder_close(),
    op_legacy_decoder_decode(),
    op_legacy_decoder_label(),
];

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
fn op_legacy_decoder_label(#[string] label: &str) -> Option<String> {
    lookup_encoding(label).map(|encoding| encoding.name().to_ascii_lowercase())
}

/// Decodes `bytes` using `encoding_rs`. Non-streaming calls avoid allocating an
/// `OpState` slot; streaming calls keep a `Decoder` resource alive until `!stream`
/// or a fatal decoding error.
#[op2]
#[serde]
fn op_legacy_decoder_decode(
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

/// Releases an active streaming legacy `TextDecoder` resource when JS resets
/// after a non-decoding error (such as an invalid input argument).
#[op2]
fn op_legacy_decoder_close(state: &mut OpState, #[smi] handle: u32) {
    let _ = state.remove_resource(ResourceId(handle));
}

#[cfg(test)]
mod tests {
    use super::{decode_bytes, lookup_encoding, new_decoder};

    #[test]
    fn text_decoder_resolves_labels_and_rejects_unsupported() {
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
}
