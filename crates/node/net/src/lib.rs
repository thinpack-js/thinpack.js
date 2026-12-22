mod ops;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

pub use ops::{ListenerKind, TakeStreamError, TakenStream, stream_info, take_transport};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed("node:net", thinpack_js::js!("net.js")),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/net/address",
            thinpack_js::js!("net_address.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_net",
        deps: &["thinpack_node_internals", "thinpack_node_stream"],
        ops: Cow::Borrowed(ops::OPS),
        op_state_fn: Some(Box::new(|state| {
            state.put(std::rc::Rc::new(ops::NetState::default()));
        })),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
