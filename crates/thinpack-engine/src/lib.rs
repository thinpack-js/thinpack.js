//! Engine-agnostic op and runtime core (see `docs/engine-agnostic-core.md`):
//! declarations, values, [`OpState`] / [`ResourceTable`], exceptions, the
//! [`EngineBackend`] seam, module caching, and a Tokio-driven [`RuntimeCore`] with
//! transactional extension registration and one-shot host promises.
#![deny(missing_docs)]

mod backend;
mod dispatch;
mod error;
mod extension;
mod module;
mod op_state;
mod runtime;
mod source;
mod state;
mod value;

#[cfg(test)]
mod tests;

pub use backend::{CoreError, EngineBackend};
pub use dispatch::{DispatchError, InstalledOp, OpDispatcher};
pub use error::{EngineError, ExceptionInfo};
pub use extension::{Extension, OpDecl, OpFuture, OpMode, OpStateFn, SharedOpState};
pub use module::{ModuleId, ModuleStatus};
pub use op_state::{OpState, ResourceId, ResourceTable};
pub use runtime::{LoopExit, OpOutcome, RuntimeCore, Turn};
pub use source::{ExtensionFileSource, ExtensionFileSourceCode, SourceError};
pub use value::{OpError, OpId, OpValue, PromiseId};
