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
pub mod internal_env;
pub mod io;
mod isolate;
mod process;
mod runtime;
pub mod trace;
pub mod uv;
mod virtual_files;
pub mod worker;

pub use assets::Assets;
pub use backend::{BACKEND, Backend};
pub use builtins::BuiltinSources;
pub use cancel::CancelFlag;
pub use counter::IdCounter;
pub use error::Error;
pub use isolate::IsolateInputs;
pub use process::{
    ProcessExitCode, cleanup_exit_temp_dirs, kill_process, register_exit_temp_dir, run_exit_hooks,
    unregister_exit_temp_dir,
};
pub use runtime::{Runtime, file_url, path_from_url, spawn_blocking};
pub use thinpack_engine::{
    install_wasm_library, install_wasm_library_loader, install_wasm_library_path,
    js_string_literal, set_bytecode_cache_dir,
};
pub use virtual_files::{VirtualEntry, VirtualFiles, VirtualFilesRef, VirtualStat};

/// Starting descriptor number reserved for virtual payload file handles.
///
/// Any descriptor `>= FIRST_VIRTUAL_FD` belongs to the in-memory virtual mount
/// and must never be passed to host OS syscalls such as `isatty` or `fcntl`.
pub const FIRST_VIRTUAL_FD: i32 = 1 << 30;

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
    /// Number of leading OS arguments the runtime consumed for the script:
    /// 0 when the script came from elsewhere, 1 for `app script`, and 2 for
    /// `app -- script`. `process.argv` must not repeat them after inserting
    /// `script` at index 1.
    pub script_argv_consumed: u8,
}

impl Invocation {
    #[must_use]
    pub fn new(script: impl Into<String>) -> Self {
        Self {
            script: script.into(),
            argv0: None,
            exec_argv: Vec::new(),
            self_exec_depth: 0,
            script_argv_consumed: 0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct IsMainIsolate(pub bool);
