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
#[cfg(feature = "napi")]
pub use qjs_backend::napi_extension;
#[cfg(feature = "wasm")]
pub use qjs_backend::wasm_extension;
pub use qjs_backend::{
    JsModuleHost, RQuickJsError, array_buffer_raw, big_int_from_string, big_int_to_string,
    data_view_raw, eval_bytecode_script, exception_details, install_wasm_library,
    install_wasm_library_loader, install_wasm_library_path, is_esm_syntax, is_plain_object,
    js_value_to_op_value, make_js_error, make_rejected_promise, op_value_to_js,
    set_bytecode_cache_dir, throw_js_error, typed_array_raw_inner, value_into_raw,
};
pub use runtime::{LoopExit, OpOutcome, RuntimeCore, Turn};
pub use source::{ExtensionFileSource, ExtensionFileSourceCode, SourceError};
pub use value::{OpId, OpValue, PromiseId};

/// Callback that strips erasable TypeScript syntax during host module format
/// detection (installed by `ts_strip` only when that capability is linked).
pub type TsStripper = fn(&str, &std::path::Path) -> Result<String, String>;

static TS_STRIPPER: std::sync::OnceLock<TsStripper> = std::sync::OnceLock::new();

/// Callback notified when an engine subsystem activates an optional capability.
pub type CapabilityTraceHook = fn(&str);

/// Callback notified when an engine subsystem loads a host module path.
pub type ModuleTraceHook = fn(&std::path::Path);

struct TraceHooks {
    capability: CapabilityTraceHook,
    #[cfg(feature = "napi")]
    module: ModuleTraceHook,
}

static TRACE_HOOKS: std::sync::OnceLock<TraceHooks> = std::sync::OnceLock::new();

/// Installs runtime trace callbacks invoked by engine subsystems when tracing is active.
pub fn install_trace_hooks(capability: CapabilityTraceHook, module: ModuleTraceHook) {
    #[cfg(not(feature = "napi"))]
    let _ = module;
    let _ = TRACE_HOOKS.set(TraceHooks {
        capability,
        #[cfg(feature = "napi")]
        module,
    });
}

#[inline]
pub(crate) fn is_tracing_enabled() -> bool {
    TRACE_HOOKS.get().is_some()
}

#[inline]
pub(crate) fn trace_capability(capability: &str) {
    if let Some(hooks) = TRACE_HOOKS.get() {
        (hooks.capability)(capability);
    }
}

#[cfg(feature = "napi")]
#[inline]
pub(crate) fn trace_module(path: &std::path::Path) {
    if let Some(hooks) = TRACE_HOOKS.get() {
        (hooks.module)(path);
    }
}

/// Installs the optional TypeScript stripper used during host ESM syntax detection.
pub fn install_ts_stripper(stripper: TsStripper) {
    let _ = TS_STRIPPER.set(stripper);
}

/// Strips TypeScript types using the installed host stripper, if available.
#[must_use]
pub fn strip_typescript_for_detection(source: &str, path: &std::path::Path) -> Option<String> {
    let strip = TS_STRIPPER.get()?;
    strip(source, path).ok()
}

/// Converts WTF-8 bytes produced by `QuickJS` into UTF-8, replacing lone
/// surrogates and other invalid sequences with U+FFFD.
#[must_use]
pub fn wtf8_to_string(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(error) => {
                let valid = error.valid_up_to();
                if valid > 0 {
                    // SAFETY: `Utf8Error::valid_up_to` guarantees `rest[..valid]` is valid UTF-8.
                    let text = unsafe { std::str::from_utf8_unchecked(&rest[..valid]) };
                    out.push_str(text);
                }
                let invalid = &rest[valid..];
                if invalid.len() >= 3
                    && invalid[0] == 0xED
                    && (0xA0..=0xBF).contains(&invalid[1])
                    && (0x80..=0xBF).contains(&invalid[2])
                {
                    out.push('\u{FFFD}');
                    rest = &invalid[3..];
                } else {
                    let invalid_len = error.error_len().unwrap_or(invalid.len());
                    out.push('\u{FFFD}');
                    rest = &invalid[invalid_len..];
                }
            }
        }
    }
    out
}
