use std::borrow::Cow;

use deno_core::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed("node:util", thinpack_js::js!("util/node-util.js")),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/util/inspect/impl",
            thinpack_js::js!("util/node-internal-util-inspect.js"),
        ),
        ExtensionFileSource::new(
            "node:util/types",
            deno_core::ascii_str!(
                "module.exports = require('node:thinpack/internal/util/types');\n"
            ),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/mime",
            thinpack_js::js!("util/mime.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/util/parse_args/parse_args",
            thinpack_js::js!("util/parse_args.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/util/parse_args/utils",
            thinpack_js::js!("util/parse_args_utils.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/util/throttle",
            thinpack_js::js!("util/throttle.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/util/debounce",
            thinpack_js::js!("util/debounce.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/util/diff",
            thinpack_js::js!("util/util_diff.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/util/trace_sigint",
            thinpack_js::js!("util/util_trace_sigint.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/bootstrap/realm",
            thinpack_js::js!("util/bootstrap_realm.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_util",
        deps: &["thinpack_node_internals"],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
