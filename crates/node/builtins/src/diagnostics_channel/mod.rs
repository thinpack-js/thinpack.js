use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:diagnostics_channel",
            thinpack_js::js!("diagnostics_channel/node-diagnostics-channel.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/binding/diagnostics_channel",
            thinpack_js::js!("diagnostics_channel/binding_diagnostics_channel.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_diagnostics_channel",
        deps: &["thinpack_node_internals"],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
