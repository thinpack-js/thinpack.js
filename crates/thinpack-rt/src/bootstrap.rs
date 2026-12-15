use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

pub(crate) fn init() -> Extension {
    const JS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "thinpack:node-dom-exception",
            thinpack_js::js_script!("bootstrap/dom_exception.js"),
        ),
        ExtensionFileSource::new_compressed(
            "thinpack:node-structured-clone",
            thinpack_js::js_script!("bootstrap/structured_clone.js"),
        ),
        ExtensionFileSource::new_compressed(
            "thinpack:node-globals",
            thinpack_js::js_script!("bootstrap/node_globals.js"),
        ),
        ExtensionFileSource::new_compressed(
            "thinpack:node-report-error",
            thinpack_js::js_script!("bootstrap/report_error.js"),
        ),
        ExtensionFileSource::new_compressed(
            "thinpack:node-event-abort-globals",
            thinpack_js::js_script!("bootstrap/event_abort_globals.js"),
        ),
        ExtensionFileSource::new_compressed(
            "thinpack:node-encoding-globals",
            thinpack_js::js_script!("bootstrap/encoding_globals.js"),
        ),
        ExtensionFileSource::new_compressed(
            "thinpack:node-intl-globals",
            thinpack_js::js_script!("bootstrap/intl_globals.js"),
        ),
    ];
    const LAZY: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/event_impl",
            thinpack_js::js!("bootstrap/event_globals.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/abort_impl",
            thinpack_js::js!("bootstrap/abort_controller.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_fallback",
            thinpack_js::js!("bootstrap/intl_fallback.js"),
        ),
    ];

    Extension {
        name: "thinpack_bootstrap",
        js_files: Cow::Borrowed(JS),
        lazy_loaded_js_files: Cow::Borrowed(LAZY),
        ..Default::default()
    }
}
