//! Engine-agnostic op and runtime core (see `docs/engine-agnostic-core.md`):
//! declarations, values, [`OpState`] / [`ResourceTable`], exceptions, the
//! [`EngineBackend`] seam, module caching, and a Tokio-driven [`RuntimeCore`] with
//! transactional extension registration and one-shot host promises.
//!
//! Module loading and host hooks:
//!
//! - Modules registered through [`RuntimeCore::register_module`] live in an in-memory
//!   source store and always take precedence over the host loader.
//! - [`EngineBackend::set_module_loader`] installs a synchronous [`ModuleLoader`] for
//!   specifiers absent from that store. [`ModuleLoader::resolve`] returns a canonical
//!   specifier and optionally preloads a [`ModuleSource`]; [`ModuleLoader::load`]
//!   supplies source for resolutions without an embedded source. Resolution and
//!   loading are synchronous (no promises/async hooks), and a source returned from
//!   `resolve` is stored once for the subsequent load.
//! - [`ModuleHost::call_global`] lets a loader synchronously invoke same-realm
//!   JavaScript helpers such as `__thinpack_esm_resolve__`; re-entering module
//!   resolution or loading during that call fails with a [`ModuleError`].
//! - [`ModuleFormat::JavaScript`] compiles ECMAScript module source;
//!   [`ModuleFormat::Json`] exposes a JSON document as a default export and reports
//!   parse failures during evaluation. Import attributes are forwarded to
//!   [`ModuleLoader::resolve_with_attributes`] (whose default ignores them), and
//!   backends notify loaders around synchronous `require(esm)` evaluation through
//!   [`ModuleLoader::begin_sync_require`]/[`ModuleLoader::end_sync_require`].
//! - Loader failures become thrown JavaScript exceptions preserving the
//!   [`ModuleError`] name, message, `code`, `stack` and additional string properties.
//!   Install the loader before evaluating modules; replacing it affects later
//!   resolutions/loads and leaves already registered or loaded sources untouched.
//! - [`RuntimeCore::evaluate_host_module`] evaluates an entry specifier resolved by the
//!   installed loader, while [`RuntimeCore::evaluate_module`] continues to require a
//!   specifier present in the core registry. [`RuntimeCore::set_main_module`] identifies
//!   the entry module for backends that expose `import.meta.main`; other modules report
//!   `false`.
#![deny(missing_docs)]

mod backend;
mod dispatch;
mod error;
mod extension;
mod host;
mod loader;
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
pub use host::{CallbackId, HostCallbackError, HostCallbacks};
pub use loader::{
    ModuleError, ModuleFormat, ModuleHost, ModuleLoader, ModuleSource, ResolvedModule,
};
pub use module::{ModuleId, ModuleStatus};
pub use op_state::{OpState, ResourceId, ResourceTable};
pub use runtime::{LoopExit, OpOutcome, RuntimeCore, Turn};
pub use source::{ExtensionFileSource, ExtensionFileSourceCode, SourceError};
pub use value::{OpError, OpId, OpValue, PromiseId};
