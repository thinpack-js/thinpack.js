//! Compile-tested prototype of the engine-agnostic op and runtime core described in
//! `docs/engine-agnostic-core.md`.
//!
//! The crate is an isolated experiment. It defines engine-neutral op metadata and
//! values, an operation-centric [`EngineBackend`] seam, and a small [`RuntimeCore`]
//! driven asynchronously by the host's Tokio runtime. It has no dependency on
//! `deno_core`, V8 or `v8x`.

mod backend;
mod dispatch;
mod extension;
mod runtime;
mod state;
mod value;

#[cfg(test)]
mod tests;

pub use backend::{CoreError, EngineBackend};
pub use dispatch::{DispatchError, InstalledOp, OpDispatcher};
pub use extension::{Extension, OpDecl, OpFuture, OpMode};
pub use runtime::{LoopExit, OpOutcome, RuntimeCore, Turn};
pub use value::{OpError, OpId, OpValue, PromiseId};
