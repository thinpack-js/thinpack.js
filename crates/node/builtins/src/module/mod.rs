use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:module",
        thinpack_js::js!("module/module.js"),
    )];

    Extension {
        name: "thinpack_node_module",
        deps: &["thinpack_loader", "thinpack_node_internals"],
        js_files: Cow::Borrowed(thinpack_loader::hooks_js()),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
