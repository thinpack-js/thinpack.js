//! Engine-agnostic op and runtime core described in `docs/engine-agnostic-core.md`.
//!
//! The crate defines engine-neutral op metadata and values, an [`OpState`] /
//! [`ResourceTable`] pair for extension state, structured exceptions through
//! [`ExceptionInfo`] / [`EngineError`], an operation-centric [`EngineBackend`] seam, an
//! engine-neutral module source cache with [`ModuleId`] / [`ModuleStatus`], and a small
//! [`RuntimeCore`] driven asynchronously by the host's Tokio runtime. Extension
//! registration installs ops in backends transactionally, host-invoked promises expose
//! one-shot settlement results and cancellation, and backends can report unhandled
//! rejection snapshots through [`EngineBackend::unhandled_rejections`]. [`OpDispatcher`]
//! also exposes the shared cancel/ref/unref lifecycle methods used by backend-side JS
//! promise controls.
//!
//! Thinpack targets Node.js, so there is no public Deno global or Deno compatibility
//! layer here. The crate has no dependency on `deno_core`, V8 or `v8x`.
#![deny(missing_docs)]

mod backend;
mod dispatch;
mod error;
mod extension;
mod module;
mod op_state;
mod runtime;
mod state;
mod value;

#[cfg(test)]
mod tests;

pub use backend::{CoreError, EngineBackend};
pub use dispatch::{DispatchError, InstalledOp, OpDispatcher};
pub use error::{EngineError, ExceptionInfo};
pub use extension::{Extension, OpDecl, OpFuture, OpMode};
pub use module::{ModuleId, ModuleStatus};
pub use op_state::{OpState, ResourceId, ResourceTable};
pub use runtime::{LoopExit, OpOutcome, RuntimeCore, Turn};
pub use value::{OpError, OpId, OpValue, PromiseId};
