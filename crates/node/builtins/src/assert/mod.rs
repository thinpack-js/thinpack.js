use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:assert",
            thinpack_js::js!("assert/node-assert.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:assert/strict",
            thinpack_js::js!("assert/node-assert-strict.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/assert/assertion_error",
            thinpack_js::js!("assert/node-internal-assertion-error.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/assert/utils",
            thinpack_js::js!("assert/node-internal-assert-utils.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/errors/error_source",
            thinpack_js::js!("assert/error_source.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_assert",
        deps: &["thinpack_node_internals", "thinpack_node_util"],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
