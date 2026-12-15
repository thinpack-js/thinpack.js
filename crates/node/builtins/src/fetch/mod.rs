use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/fetch-globals",
        thinpack_js::js_script!("fetch/fetch_globals.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/undici",
            thinpack_js::js!("fetch/vendor/undici.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/undici/websocket",
            thinpack_js::js!("fetch/vendor/undici_websocket.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/undici/h1",
            thinpack_js::js!("fetch/vendor/undici_h1.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/undici/h2",
            thinpack_js::js!("fetch/vendor/undici_h2.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_fetch",
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
