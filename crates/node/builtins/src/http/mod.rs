use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed("node:http", thinpack_js::js!("http/http.js")),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/llhttp",
            thinpack_js::js!("http/llhttp.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/llhttp-wasm",
            thinpack_js::js!("http/vendor/llhttp-wasm.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_http",
        deps: &[
            "thinpack_node_internals",
            "thinpack_node_stream",
            "thinpack_node_net",
        ],
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
