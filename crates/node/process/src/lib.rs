mod ops;
pub mod sysinfo;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

use crate::ops::OPS;

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/process",
        thinpack_js::js_script!("process.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:process",
        thinpack_js::js!("process_module.js"),
    )];

    Extension {
        name: "thinpack_node_process",
        deps: &["thinpack_io", "thinpack_node_internals"],
        ops: Cow::Borrowed(OPS),
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
