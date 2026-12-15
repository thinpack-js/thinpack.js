#![expect(
    clippy::needless_pass_by_value,
    reason = "op2 op arguments are owned by the op ABI"
)]

use std::borrow::Cow;

use thinpack_core::IsolateInputs;
use thinpack_engine::{Extension, ExtensionFileSource};

use crate::ops::OPS;

mod ops;

/// Builds the `node:ffi` bindings.
#[must_use]
pub fn init(_isolate: &IsolateInputs) -> Vec<Extension> {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:ffi",
        thinpack_js::js!("ffi.js"),
    )];

    vec![Extension {
        name: "thinpack_node_ffi",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(OPS),
        op_state_fn: Some(Box::new(|state| {
            state.put(ops::FfiState::default());
        })),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        ..Default::default()
    }]
}
