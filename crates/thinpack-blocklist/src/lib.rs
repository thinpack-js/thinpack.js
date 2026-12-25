//! Shared `net.SocketAddress` and `net.BlockList` layer used by `node:net` and `node:dgram`.

mod ops;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
    "node:thinpack/internal/blocklist",
    thinpack_js::js!("blocklist.js"),
)];

#[must_use]
pub fn init() -> Extension {
    Extension {
        name: "thinpack_blocklist",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(ops::OPS),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
