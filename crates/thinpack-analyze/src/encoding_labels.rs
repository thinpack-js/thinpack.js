const MAX_LABEL_LEN: usize = 17;

/// Whether `label` names a built-in `TextDecoder` encoding (`utf-8`,
/// `utf-16le`, `utf-16be`, or `windows-1252`) that needs no legacy
/// `encoding_rs` capability.
pub(crate) fn is_builtin_text_encoding(label: &str) -> bool {
    let trimmed = label
        .trim_matches(|ch| matches!(ch, '\t' | '\n' | '\x0c' | '\r' | ' '))
        .as_bytes();
    if trimmed.len() > MAX_LABEL_LEN || !trimmed.is_ascii() {
        return false;
    }
    let mut buf = [0u8; MAX_LABEL_LEN];
    let lower = &mut buf[..trimmed.len()];
    lower.copy_from_slice(trimmed);
    lower.make_ascii_lowercase();
    matches!(
        &*lower,
        b"unicode-1-1-utf-8"
            | b"unicode11utf8"
            | b"unicode20utf8"
            | b"utf-8"
            | b"utf8"
            | b"x-unicode20utf8"
            | b"csunicode"
            | b"iso-10646-ucs-2"
            | b"ucs-2"
            | b"unicode"
            | b"unicodefeff"
            | b"utf-16"
            | b"utf-16le"
            | b"unicodefffe"
            | b"utf-16be"
            | b"ansi_x3.4-1968"
            | b"ascii"
            | b"cp1252"
            | b"cp819"
            | b"csisolatin1"
            | b"ibm819"
            | b"iso-8859-1"
            | b"iso-ir-100"
            | b"iso8859-1"
            | b"iso88591"
            | b"iso_8859-1"
            | b"iso_8859-1:1987"
            | b"l1"
            | b"latin1"
            | b"us-ascii"
            | b"windows-1252"
            | b"x-cp1252"
    )
}
