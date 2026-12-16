use std::borrow::Cow;

use thinpack_engine::{Extension, ExtensionFileSource};

use crate::callbacks::Pending;
use crate::resources::Resources;

mod callbacks;
mod errors;
mod resources;

#[must_use]
pub fn init() -> Extension {
    const BUILTINS: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "node:sqlite",
        thinpack_js::js!("sqlite.js"),
    )];

    Extension {
        name: "thinpack_node_sqlite",
        deps: &["thinpack_node_internals"],
        ops: Cow::Borrowed(resources::OPS),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        op_state_fn: Some(Box::new(|state| {
            state.put(Resources::default());
            state.put(Pending::default());
        })),
        ..Default::default()
    }
}
