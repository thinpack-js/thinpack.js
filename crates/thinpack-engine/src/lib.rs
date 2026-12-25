//! Runtime core and native `rquickjs` engine for thinpack: declarations, values,
//! [`OpState`] / [`ResourceTable`], [`JsError`], module caching, and a Tokio-driven
//! [`RuntimeCore`] with transactional extension registration and one-shot host promises.
//!
//! Module loading and host hooks:
//!
//! - Modules registered through [`RuntimeCore::register_module`] live in an in-memory
//!   source store and always take precedence over the host loader.
//! - [`RuntimeCore::set_module_loader`] installs a synchronous [`ModuleLoader`] for
//!   specifiers absent from that store. [`ModuleLoader::resolve`] returns a canonical
//!   specifier and optionally preloads a [`ModuleSource`]; [`ModuleLoader::load`]
//!   supplies source for resolutions without an embedded source. Resolution and
//!   loading are synchronous (no promises/async hooks), and a source returned from
//!   `resolve` is stored once for the subsequent load.
//! - [`ModuleHost::call_global`] lets a loader synchronously invoke same-realm
//!   JavaScript helpers such as `__thinpack_esm_resolve__`; re-entering module
//!   resolution or loading during that call fails with a [`JsError`].
//! - [`ModuleFormat::JavaScript`] compiles ECMAScript module source;
//!   [`ModuleFormat::Json`] exposes a JSON document as a default export and reports
//!   parse failures during evaluation. Import attributes are forwarded to
//!   [`ModuleLoader::resolve_with_attributes`] (whose default ignores them), and
//!   the engine notifies loaders around synchronous `require(esm)` evaluation through
//!   [`ModuleLoader::begin_sync_require`]/[`ModuleLoader::end_sync_require`].
//! - Loader failures become thrown JavaScript exceptions preserving the [`JsError`]
//!   name, message, `code`, `stack`, and additional string properties. Install the
//!   loader before evaluating modules; replacing it affects later resolutions/loads
//!   and leaves already registered or loaded sources untouched.
//! - [`RuntimeCore::evaluate_host_module`] evaluates an entry specifier resolved by the
//!   installed loader, while [`RuntimeCore::evaluate_module`] continues to require a
//!   specifier present in the core registry. [`RuntimeCore::set_main_module`] identifies
//!   the entry module for `import.meta.main`; other modules report `false`.
#![deny(missing_docs)]

mod dispatch;
mod error;
mod extension;
mod host;
#[doc(hidden)]
pub mod js_lexer;
mod js_util;
mod loader;
mod module;
mod op_state;
#[path = "rquickjs/mod.rs"]
mod qjs_backend;
mod runtime;
mod source;
mod state;
mod value;

#[cfg(test)]
mod test_ops;
#[cfg(test)]
mod tests;

/// Re-exported `rquickjs` crate reserved for direct-op glue (`thinpack-ops`)
/// and direct-op unit tests; not part of the engine-agnostic public API.
#[doc(hidden)]
pub use ::rquickjs;
pub use error::{CoreError, JsError};
#[cfg(test)]
pub(crate) use extension::OpFuture;
pub use extension::{
    DirectOpFuture, DirectOpOutput, Extension, OpDecl, OpMode, OpStateFn, SharedOpState,
};
pub use host::{CallbackId, HostCallbackError, HostCallbacks};
pub use js_util::{
    file_url_from_path, js_string_literal, path_from_file_url, path_from_file_url_str,
};
pub use loader::{ModuleFormat, ModuleHost, ModuleLoader, ModuleSource, ResolvedModule};
pub use module::{ModuleId, ModuleStatus};
pub use op_state::{OpState, ResourceId, ResourceTable};
pub use qjs_backend::{
    JsModuleHost, RQuickJsError, array_buffer_raw, big_int_from_string, big_int_to_string,
    data_view_raw, exception_details, install_wasm_library, install_wasm_library_path,
    is_esm_syntax, is_plain_object, js_value_to_op_value, make_js_error, make_rejected_promise,
    op_value_to_js, set_bytecode_cache_dir, throw_js_error, typed_array_raw_inner, value_into_raw,
};
pub use runtime::{LoopExit, OpOutcome, RuntimeCore, Turn};
pub use source::{ExtensionFileSource, ExtensionFileSourceCode, SourceError};
pub use thinpack_napi::wtf8_to_string;
pub use value::{OpId, OpValue, PromiseId};
