mod ops;

mod virtual_mount;

pub use virtual_mount::VirtualMount;

use std::borrow::Cow;

use thinpack_core::IsolateInputs;
use thinpack_engine::{Extension, ExtensionFileSource};

use crate::ops::OPS;

/// Builds the file-system extension and, for a packed isolate, mounts its payload at `/app`.
#[must_use]
pub fn init(isolate: &IsolateInputs) -> Vec<Extension> {
    const BUILTINS: &[ExtensionFileSource] = &[
        ExtensionFileSource::new_compressed("node:fs", thinpack_js::js!("node-fs.js")),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/utils",
            thinpack_js::js!("node-internal-fs-utils.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:fs/promises",
            thinpack_js::js!("node-fs-promises.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/promises",
            thinpack_js::js!("node-internal-fs-promises.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/dir",
            thinpack_js::js!("node-internal-fs-dir.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/read/context",
            thinpack_js::js!("node-internal-fs-read-context.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/cp/cp",
            thinpack_js::js!("node-internal-fs-cp.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/cp/cp-sync",
            thinpack_js::js!("node-internal-fs-cp-sync.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/streams",
            thinpack_js::js!("node-internal-fs-streams.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/binding/fs_dir",
            thinpack_js::js!("binding_fs_dir.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/binding/fs",
            thinpack_js::js!("binding_fs.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/watchers",
            thinpack_js::js!("fs_watchers.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/recursive_watch",
            thinpack_js::js!("fs_recursive_watch.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/rimraf",
            thinpack_js::js!("fs_rimraf.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/process/permission",
            thinpack_js::js!("permission.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/readline/interface",
            thinpack_js::js!("readline_interface.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/fs/glob",
            thinpack_js::js!("glob.js"),
        ),
        ExtensionFileSource::new_compressed(
            "node:thinpack/internal/streams/fast-utf8-stream",
            thinpack_js::js!("fast-utf8-stream.js"),
        ),
    ];

    let files = isolate.files();
    let extension = Extension {
        name: "thinpack_node_fs",
        deps: &[
            "thinpack_node_internals",
            "thinpack_glob",
            "thinpack_node_buffer",
            "thinpack_node_events",
            "thinpack_node_path",
            "thinpack_node_string_decoder",
            "thinpack_node_stream",
            "thinpack_node_timers",
            "thinpack_node_util",
        ],
        ops: Cow::Borrowed(OPS),
        lazy_loaded_js_files: Cow::Borrowed(BUILTINS),
        op_state_fn: Some(Box::new(move |state| {
            state.put(std::sync::Arc::new(ops::WatchRegistry::default()));
            if let Some(files) = files {
                state.put(VirtualMount::new(files));
            }
        })),
        ..Default::default()
    };
    vec![extension]
}
