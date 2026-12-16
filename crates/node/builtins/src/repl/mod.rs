use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:repl",
        thinpack_js::js!("repl/repl.js"),
    )];

    Extension {
        name: "thinpack_node_repl",
        deps: &[
            "thinpack_node_internals",
            "thinpack_node_events",
            "thinpack_node_readline",
        ],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
