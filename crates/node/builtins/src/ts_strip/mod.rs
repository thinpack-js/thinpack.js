use std::borrow::Cow;

use thinpack_engine::Extension;

use self::ops::OPS;

mod ops;

/// Ops for `node:module`'s `stripTypeScriptTypes`; enabled as a separate
/// capability so OXC only links into runtimes that reference the API.
#[must_use]
pub fn init() -> Extension {
    thinpack_engine::install_ts_stripper(|source, path| {
        thinpack_ts_strip::strip(source.to_owned(), path.to_str())
            .map_err(|error| error.to_string())
    });
    Extension {
        name: "thinpack_node_ts_strip",
        ops: Cow::Borrowed(OPS),
        ..Extension::default()
    }
}
