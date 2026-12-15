use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

/// Builds the `node:vm` extension.
#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:vm",
        thinpack_js::js!("vm.js"),
    )];

    Extension {
        name: "thinpack_node_vm",
        deps: &["thinpack_node_internals"],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
