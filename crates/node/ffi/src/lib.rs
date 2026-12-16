use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

use crate::ops::{FfiState, OPS};

mod ops;

/// Builds the `node:ffi` bindings.
#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:ffi",
        thinpack_js::js!("ffi.js"),
    )];

    Extension {
        name: "thinpack_node_ffi",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(OPS),
        op_state_fn: Some(Box::new(|state| {
            state.put(FfiState::default());
        })),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }
}
