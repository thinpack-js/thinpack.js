use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

pub(crate) fn init() -> Extension {
    const JS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node-bootstrap",
        thinpack_js::js_script!("bootstrap/startup.js"),
    )];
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
            "node:thinpack/internal/locks",
            thinpack_js::js!("bootstrap/locks.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_fallback",
            thinpack_js::js!("bootstrap/intl_fallback.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_cldr",
            thinpack_js::js!("bootstrap/intl_cldr.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_display_names",
            thinpack_js::js!("bootstrap/intl_display_names.js"),
        ),
    ];

    let mut extension = Extension {
        name: "thinpack_bootstrap",
        js_files: Cow::Borrowed(JS),
        lazy_loaded_js_files: Cow::Borrowed(LAZY),
        ops: Cow::Borrowed(crate::intl::OPS),
        ..Default::default()
    };
    for &op in crate::navigator::OPS {
        extension.ops.to_mut().push(op);
    }
    extension
}
