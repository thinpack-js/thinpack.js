mod ops;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:dgram",
        thinpack_js::js!("dgram.js"),
    )];

    Extension {
        name: "thinpack_node_dgram",
        deps: &[
            "thinpack_node_internals",
            "thinpack_node_events",
            "thinpack_node_diagnostics_channel",
        ],
        ops: Cow::Borrowed(ops::OPS),
        op_state_fn: Some(Box::new(|state| {
            state.put(ops::DgramSockets::default());
        })),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
