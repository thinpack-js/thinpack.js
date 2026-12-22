use std::borrow::Cow;

use thinpack_engine::Extension;

use self::ops::OPS;

mod ops;

/// Ops for legacy WHATWG `TextDecoder` encodings backed by `encoding_rs`;
/// enabled as a separate capability so UTF-8, UTF-16, and windows-1252 callers
/// do not link its lookup tables.
#[must_use]
pub fn init() -> Extension {
    Extension {
        name: "thinpack_node_encoding",
        ops: Cow::Borrowed(OPS),
        ..Extension::default()
    }
}
