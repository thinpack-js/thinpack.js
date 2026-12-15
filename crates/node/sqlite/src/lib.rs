// `#[op2]` signatures take their arguments by value — the op ABI, not this
// crate, decides — so most op parameters are not consumed in the body.
#![expect(
    clippy::needless_pass_by_value,
    reason = "op2 op arguments are owned by the op ABI"
)]
// The `node:sqlite` op arguments are positional, so flag-heavy ops such as
// `open` cannot be split without changing the JavaScript-facing ABI.
#![expect(
    clippy::fn_params_excessive_bools,
    clippy::too_many_arguments,
    reason = "op arity and order are fixed by the `node:sqlite` JavaScript API"
)]

mod authorizer;

mod backup;

mod callbacks;

mod errors;

mod extras;

mod functions;

mod modules;

mod ops;

mod resources;

mod session;

mod values;

use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

use crate::callbacks::Pending;
use crate::resources::Resources;

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:sqlite",
        thinpack_js::js!("sqlite.js"),
    )];

    Extension {
        name: "thinpack_node_sqlite",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(ops::OPS),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        op_state_fn: Some(Box::new(|state| {
            state.put(Resources::default());
            state.put(Pending::default());
        })),
        ..Default::default()
    }
}
