//! The spawned-process layer shared by `node:child_process` and `node:cluster`.
//!
//! Both modules own OS processes and their stdio pipes, and both expose the same four
//! facts about them: a pid, the output of `stdout`/`stderr`, an `exit` with a status or a
//! signal, and a `kill`. Node keeps that half in `lib/internal/child_process.js` and lets
//! `module:cluster` build its workers on top of `child_process`; Thinpack cannot do the
//! latter without linking the whole `child_process` capability into every cluster app, so
//! the shared half lives in this crate instead: one table, one set of pipe ops, one IPC
//! channel, and one `Child` class the two JavaScript surfaces extend.
//!
//! What stays in the modules is what makes them different: `node:child_process` adds the
//! `spawn`/`exec`/`spawnSync` surface, and `node:cluster` adds the cluster protocol and the
//! worker lifecycle on top of the shared channel.

pub mod channel;
mod error;
mod ops;
mod payload;
mod spawn;
mod table;

use std::{borrow::Cow, sync::Arc};

use thinpack_engine::{Extension, ExtensionFileSource};

pub use error::ChildError;
pub use spawn::{Completed, Exited, InheritedFd, Spawn, Spawned, Stdio, run_to_completion, spawn};

#[must_use]
pub fn init() -> Extension {
    const STARTUP: &[ExtensionFileSource] = &[ExtensionFileSource::new_compressed(
        "thinpack:node/child-ipc-bootstrap",
        thinpack_js::js_script!("ipc_bootstrap.js"),
    )];
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/child_process",
            thinpack_js::js!("child_process.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/child_process/channel",
            thinpack_js::js!("channel.js"),
        ),
    ];

    let mut ops = ops::OPS.to_vec();
    ops.extend_from_slice(channel::OPS);

    Extension {
        name: "thinpack_child",
        deps: &["thinpack_node_internals", "thinpack_node_process"],
        ops: Cow::Owned(ops),
        js_files: Cow::Borrowed(STARTUP),
        op_state_fn: Some(Box::new(|state| {
            state.put(Arc::new(table::ChildTable::default()));
            state.put(Arc::new(channel::Channels::default()));
            state.put(payload::PayloadExecutables::default());
        })),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
    }
}
