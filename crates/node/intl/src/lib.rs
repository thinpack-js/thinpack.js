//! ECMA-402 `Intl` capability for `QuickJS`-NG.
//!
//! Registers the lazy `globalThis.Intl` getter, embedded CLDR/display-name
//! tables, and Jiff-backed IANA time-zone ops only when the `intl` capability
//! is linked.

mod ops;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/intl-globals",
        thinpack_js::js_script!("intl_globals.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_fallback",
            thinpack_js::js!("intl_fallback.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_cldr",
            thinpack_js::js!("intl_cldr.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/intl_display_names",
            thinpack_js::js!("intl_display_names.js"),
        ),
    ];

    Extension {
        name: "thinpack_node_intl",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(ops::OPS),
        js_files: Cow::Borrowed(STARTUP),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
