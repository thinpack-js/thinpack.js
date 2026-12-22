use std::borrow::Cow;

use thinpack_engine::Extension;

use self::ops::OPS;

mod ops;

/// Ops for `node:module`'s `stripTypeScriptTypes`; enabled as a separate
/// capability so SWC only links into runtimes that reference the API.
#[must_use]
pub fn init() -> Extension {
    Extension {
        name: "thinpack_node_ts_strip",
        ops: Cow::Borrowed(OPS),
        ..Extension::default()
    }
}
