//! Engine lifecycle, embedded builtins, worker IPC and shared runtime types for
//! Thinpack on the native `rquickjs` engine seam.

mod assets;
mod backend;
mod builtins;
mod cancel;
pub mod clock;
mod counter;
mod error;
#[cfg(unix)]
pub mod fd;
pub mod io;
mod isolate;
mod js;
mod process;
mod runtime;
pub mod uv;
mod virtual_files;
pub mod worker;

pub use assets::Assets;
pub use backend::{BACKEND, Backend};
pub use builtins::BuiltinSources;
pub use cancel::CancelTable;
pub use counter::IdCounter;
pub use error::Error;
pub use isolate::IsolateInputs;
pub use js::js_string_literal;
pub use process::kill_process;
pub use runtime::{Runtime, file_url, path_from_url, spawn_blocking};
pub use thinpack_engine_rquickjs::{
    install_wasm_library, install_wasm_library_path, set_bytecode_cache_dir,
};
pub use virtual_files::{VirtualEntry, VirtualFiles, VirtualFilesRef, VirtualStat};

#[derive(Debug)]
pub struct Invocation {
    /// The script label inserted into `process.argv` at index 1.
    pub script: String,
    /// An explicit `process.argv0` for a forked packed child.
    pub argv0: Option<String>,
    /// The child's `process.execArgv` entries for a forked packed child.
    pub exec_argv: Vec<String>,
    /// How many self-executions through `process.execPath` carried Node CLI
    /// options. A repeated chain is stopped before the app runs.
    pub self_exec_depth: u32,
    /// Whether the first OS argument named the script and was consumed by the
    /// runtime. `process.argv` must not repeat it after inserting `script` at
    /// index 1.
    pub script_from_argv: bool,
}

impl Invocation {
    #[must_use]
    pub fn new(script: impl Into<String>) -> Self {
        Self {
            script: script.into(),
            argv0: None,
            exec_argv: Vec::new(),
            self_exec_depth: 0,
            script_from_argv: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct IsMainIsolate(pub bool);
