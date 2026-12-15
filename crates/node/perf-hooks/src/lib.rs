use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

mod ops;

use crate::ops::OPS;

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node-perf-globals",
        thinpack_js::js_script!("perf_globals.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:perf_hooks",
        thinpack_js::js!("perf_hooks.js"),
    )];

    Extension {
        name: "thinpack_node_perf_hooks",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(OPS),
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
