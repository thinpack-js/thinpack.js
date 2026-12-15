use std::io::{self, Read as _};

static BLOB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/builtins.br"));
static INDEX: &[(&str, usize, usize)] = include!(concat!(env!("OUT_DIR"), "/builtin_index.rs"));

pub(crate) fn names() -> String {
    INDEX.iter().map(|entry| entry.0).collect::<Vec<_>>().join("\0")
}

pub(crate) fn find(name: &str) -> Option<&'static [u8]> {
    let position = INDEX.binary_search_by_key(&name, |entry| entry.0).ok()?;
    let (_, start, end) = INDEX[position];
    Some(&BLOB[start..end])
}

pub(crate) fn decode(compressed: &[u8]) -> io::Result<String> {
    let mut source = String::new();
    brotli_decompressor::Decompressor::new(compressed, 4096).read_to_string(&mut source)?;
    Ok(source)
}

#[test]
fn all_builtin_sources_round_trip() {
    let original: std::collections::BTreeMap<String, String> =
        serde_json::from_str(include_str!("public-modules.json")).unwrap();
    assert_eq!(INDEX.len(), original.len());
    for (name, expected) in original {
        assert_eq!(decode(find(&name).unwrap()).unwrap(), expected, "{name}");
    }
}
