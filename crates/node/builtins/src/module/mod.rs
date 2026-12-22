mod ops;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

use self::ops::OPS;

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:module",
        thinpack_js::js!("module/module.js"),
    )];

    Extension {
        name: "thinpack_node_module",
        deps: &["thinpack_loader", "thinpack_node_internals"],
        ops: Cow::Borrowed(OPS),
        js_files: Cow::Borrowed(thinpack_loader::hooks_js()),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
