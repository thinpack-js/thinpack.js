//! Legacy V8/NAN native-addon detection.
//!
//! Thinpack only implements the Node-API host bridge. A `.node` library built
//! against Node's legacy V8/NAN C++ API cannot resolve its host symbols at run
//! time, so packing rejects required addons and omits optional ones instead of
//! letting `dlopen` abort the artifact.

use std::fs::File;
use std::io;
use std::path::Path;

use object::{NameOrOrdinal, Object, ObjectSymbol, ReadCache, ReadRef};
use thinpack_resolve::FileSystem;

const NODE_MODULE_REGISTER: u8 = 0;
const NODE_MODULE_INIT: u8 = 1;
const V8_NAN_IMPORT: u8 = 2;

/// Returns a legacy V8/NAN symbol used by the native addon at `path`, if any.
///
/// When `is_host_fs` is true, reads only headers and symbol tables via
/// [`ReadCache`] instead of buffering the entire `.node` binary in memory.
pub(crate) fn legacy_marker_file(
    path: &Path,
    fs: &dyn FileSystem,
    is_host_fs: bool,
) -> io::Result<Option<String>> {
    if is_host_fs {
        let file = File::open(path)?;
        let cached = ReadCache::new(file);
        return Ok(object::File::parse(&cached)
            .ok()
            .and_then(|parsed| legacy_marker_from_object(&parsed)));
    }
    let bytes = fs.read(path)?;
    Ok(legacy_marker(&bytes))
}

/// Returns a legacy V8/NAN symbol used by the native addon bytes, if any.
///
/// Both statically linked and stripped shared libraries are inspected: ELF
/// dynamic symbols, Mach-O bind imports, PE import tables, and ordinary symbol
/// tables all feed the same marker check.
pub(crate) fn legacy_marker(bytes: &[u8]) -> Option<String> {
    let file = object::File::parse(bytes).ok()?;
    legacy_marker_from_object(&file)
}

fn legacy_marker_from_object<'a, R: ReadRef<'a>>(file: &object::File<'a, R>) -> Option<String> {
    let mut marker: Option<(u8, String)> = None;
    let mut consider = |name: &[u8]| {
        let Some((priority, symbol)) = classify(name) else {
            return;
        };
        let replace = marker.as_ref().is_none_or(|(best_priority, best_symbol)| {
            priority < *best_priority || (priority == *best_priority && symbol < *best_symbol)
        });
        if replace {
            marker = Some((priority, symbol));
        }
    };

    for symbol in file.symbols() {
        if let Ok(name) = symbol.name_bytes() {
            consider(name);
        }
    }
    for symbol in file.dynamic_symbols() {
        if let Ok(name) = symbol.name_bytes() {
            consider(name);
        }
    }
    if let Ok(imports) = file.imports() {
        for import in imports {
            let Ok(import) = import else {
                continue;
            };
            if let NameOrOrdinal::Name(name) = import.name() {
                consider(name);
            }
        }
    }
    if let Ok(exports) = file.exports() {
        for export in exports {
            let Ok(export) = export else {
                continue;
            };
            if let NameOrOrdinal::Name(name) = export.name() {
                consider(name);
            }
        }
    }

    marker.map(|(_, symbol)| symbol)
}

/// The actionable explanation shared by required-addon errors and optional
/// addon warnings.
pub(crate) fn diagnostic_message(symbol: &str) -> String {
    format!(
        "legacy V8/NAN native addon is not supported (uses unsupported symbol `{symbol}`); thinpack only loads Node-API addons. Use Node.js for this package, or replace the addon with a Node-API implementation or node:ffi"
    )
}

fn classify(name: &[u8]) -> Option<(u8, String)> {
    let mut bare = name.strip_prefix(b"__imp_").unwrap_or(name);
    while let Some(rest) = bare.strip_prefix(b"_") {
        bare = rest;
    }
    if bare == b"node_module_register" {
        return Some((NODE_MODULE_REGISTER, "node_module_register".to_owned()));
    }
    if bare.starts_with(b"node_register_module_v") {
        return Some((NODE_MODULE_INIT, String::from_utf8_lossy(bare).into_owned()));
    }
    if is_v8_nan_import(bare) {
        return Some((V8_NAN_IMPORT, String::from_utf8_lossy(bare).into_owned()));
    }
    None
}

fn is_v8_nan_import(symbol: &[u8]) -> bool {
    if symbol.starts_with(b"Z") {
        return contains_itanium_namespace(symbol, b"v8")
            || contains_itanium_namespace(symbol, b"Nan")
            || contains_itanium_namespace(symbol, b"node");
    }
    if symbol.starts_with(b"?") {
        return contains_subslice(symbol, b"@v8@@")
            || contains_subslice(symbol, b"@Nan@@")
            || contains_subslice(symbol, b"@node@@");
    }
    false
}

/// Itanium C++ ABI nested names encode a namespace as `N` followed by optional
/// CV/ref qualifiers and the length-prefixed identifier.
fn contains_itanium_namespace(symbol: &[u8], name: &[u8]) -> bool {
    let Ok(length) = u8::try_from(name.len()) else {
        return false;
    };
    if length >= 10 {
        return false;
    }
    let length = b'0' + length;
    for (index, &byte) in symbol.iter().enumerate() {
        if byte != b'N' {
            continue;
        }
        let mut cursor = index + 1;
        while matches!(symbol.get(cursor), Some(b'K' | b'V' | b'r' | b'R')) {
            cursor += 1;
        }
        if symbol.get(cursor) != Some(&length) {
            continue;
        }
        let start = cursor + 1;
        if symbol.get(start..start + name.len()) == Some(name) {
            return true;
        }
    }
    false
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}
