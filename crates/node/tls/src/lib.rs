mod ops;

pub use ops::{AsyncReadWrite, ServerAcceptor, TakeError, take_connection};

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:tls",
        thinpack_js::js!("tls.js"),
    )];

    Extension {
        name: "thinpack_node_tls",
        deps: &[
            "thinpack_node_internals",
            "thinpack_node_stream",
            "thinpack_node_net",
        ],
        ops: Cow::Borrowed(ops::OPS),
        op_state_fn: Some(Box::new(|state| {
            state.put(std::sync::Arc::new(ops::TlsState::default()));
        })),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
