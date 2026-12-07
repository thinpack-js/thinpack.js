use std::borrow::Cow;

use deno_core::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/timers",
        thinpack_js::js!("timers/timers.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new(
            "node:timers",
            deno_core::ascii_str!(
                "const timers = globalThis.__thinpack_timers;\n\
                 module.exports = {\n\
                 \x20 setTimeout: timers.setTimeout,\n\
                 \x20 clearTimeout: timers.clearTimeout,\n\
                 \x20 setInterval: timers.setInterval,\n\
                 \x20 clearInterval: timers.clearInterval,\n\
                 \x20 setImmediate: timers.setImmediate,\n\
                 \x20 clearImmediate: timers.clearImmediate,\n\
                 };\n"
            ),
        ),
        ExtensionFileSource::new_compressed(
            "node:timers/promises",
            thinpack_js::js!("timers/promises.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/timers",
            thinpack_js::js!("timers/internal_timers.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/binding/timers",
            thinpack_js::js!("timers/binding_timers.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/watchdog",
            thinpack_js::js!("timers/watchdog.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_timers",
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
