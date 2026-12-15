use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:events",
            thinpack_js::js!("events/node-events.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/events/symbols",
            thinpack_js::js!("events/events_symbols.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fixed_queue",
            thinpack_js::js!("events/fixed_queue.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_events",
        deps: &["thinpack_node_internals"],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
