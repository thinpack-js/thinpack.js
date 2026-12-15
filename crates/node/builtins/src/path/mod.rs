use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed("node:path", thinpack_js::js!("path/node-path.js")),
        ExtensionFileSource::new(
            "node:path/posix",
            "module.exports = require('node:path').posix;\n",
        ),
        ExtensionFileSource::new(
            "node:path/win32",
            "module.exports = require('node:path').win32;\n",
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/path/glob",
            thinpack_js::js!("path/glob_pattern.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_path",
        deps: &["thinpack_node_internals", "thinpack_glob"],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
