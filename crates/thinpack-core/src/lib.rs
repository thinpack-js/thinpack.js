//! Engine lifecycle, embedded builtins, worker IPC and shared runtime types for
//! Thinpack on the native `rquickjs` engine seam.

mod assets;
mod backend;
mod builtins;
mod cancel;
pub mod clock;
mod counter;
mod error;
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
pub use thinpack_engine_rquickjs::set_bytecode_cache_dir;
pub use virtual_files::{VirtualEntry, VirtualFiles, VirtualFilesRef, VirtualStat};

#[derive(Debug)]
pub struct Invocation(pub String);

#[derive(Clone, Copy, Debug)]
pub struct IsMainIsolate(pub bool);
