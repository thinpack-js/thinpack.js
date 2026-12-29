//! Native `rquickjs` engine backing [`crate::RuntimeCore`].
//!
//! The module runs [`RQuickJsRuntime`] over a single `rquickjs` runtime/context:
//! atomic hidden `__thinpack.ops` installation, promise stubs keyed by core-allocated
//! [`PromiseId`]s with hidden cancel/ref/unref lifecycle helpers, job draining,
//! structured exception reporting, and the shared JavaScript-visible composition contract
//! (no public `Deno` global).
//!
//! Value mapping at the op and script boundary:
//!
//! - JS `undefined`, `null`, booleans, numbers, strings and `bigint` (exact base-10
//!   string) map directly to [`OpValue`]. `Uint8Array` maps to [`OpValue::Bytes`];
//!   `ArrayBuffer` and all `ArrayBuffer` views (`DataView`, clamped/other typed arrays)
//!   map to copied bytes of [`OpValue::ArrayBuffer`], preserving view offset/length.
//!   Arrays map to [`OpValue::Array`] and plain objects map to [`OpValue::Object`]
//!   with their own enumerable string properties in insertion order. Functions,
//!   symbols and other values are unsupported and throw `TypeError` or report
//!   [`RQuickJsError::UnsupportedValue`].
//! - [`OpValue`] converts back to `undefined`, `null`, booleans, numbers, bigints
//!   constructed directly for `i64` values or parsed by JS `BigInt` (malformed strings
//!   surface as `SyntaxError`), strings, `Uint8Array`, `ArrayBuffer`, arrays, plain
//!   objects and JS errors preserving name/message and additional string properties.
//!   Values are copied across the boundary.
//! - Script, op and job exceptions surface as [`RQuickJsError::JsException`] carrying
//!   [`JsError`] (name, message, stack, and structured own properties captured via
//!   `Symbol.for("errorAdditionalPropertyKeys")` plus a fallback `code` property);
//!   later-handled promise rejections are removed from
//!   [`crate::RuntimeCore::unhandled_rejections`] snapshots.
//! - Errors built from [`JsError`] assign additional string properties as own properties
//!   on the JS error (preserving custom `stack` values) and record their keys under
//!   `Symbol.for("errorAdditionalPropertyKeys")` for both synchronous throws and promise
//!   rejections.
//! - JS promise lifecycle controls `__thinpack.cancelPromise`/`refPromise`/`unrefPromise`
//!   bridge to the dispatcher: cancellation drops the future, queues `AbortError` and
//!   rejects the JS promise; ref/unref control loop liveness. Unknown, settled or
//!   already-canceled promises return `false`. Host-invoked ops have no JS stub and
//!   report results through `RuntimeCore::take_promise_result`.
//! - Registered modules live in an in-memory source map shared with `rquickjs`'s resolver
//!   and loader; relative/absolute/bare specifier normalization rejects escapes above the
//!   root. Static and dynamic imports evaluate each module once; status updates to
//!   `Evaluated`/`Rejected(JsError)` from observed evaluation promises.
//! - Host module loading: [`crate::RuntimeCore::set_module_loader`] installs a synchronous
//!   [`crate::ModuleLoader`] consulted only for specifiers absent from the
//!   registered source store (registered sources always win). Resolution normalizes
//!   registered specifiers first, then calls the loader with raw `(specifier, referrer)`
//!   and stores an optional `ResolvedModule::source` once for the following load; loading
//!   calls `loader.load` only when no source was registered or preloaded. The loader can
//!   call same-realm JavaScript helpers synchronously through
//!   [`crate::ModuleHost::call_global`]; re-entrant resolution or loading from
//!   inside that call fails cleanly with a `JsError` instead of panicking. Loader
//!   failures become thrown JS exceptions preserving name, message, `code`, `stack` and
//!   additional string properties (such as `url`), and evaluation status becomes
//!   `Rejected(JsError)` with those details.
//! - Formats: `ModuleFormat::JavaScript` declares ECMAScript modules directly;
//!   `ModuleFormat::Json` wraps the document as
//!   `export default JSON.parse("<escaped source>")`, so invalid JSON surfaces as a
//!   `SyntaxError` rejection during evaluation. Import attributes are parsed from
//!   `with { ... }` clauses and forwarded to
//!   [`thinpack_engine::ModuleLoader::resolve_with_attributes`] (whose default delegates
//!   to `resolve`); the loader chooses the format from the resolved specifier.
//!   Loaders are synchronous (no async resolve/load), must be installed before
//!   evaluating modules that use them, and are simply replaced by a later
//!   `set_module_loader` call without clearing registered or already loaded sources.
//!   Entry points outside the registered store evaluate through
//!   `RuntimeCore::evaluate_host_module`, which resolves, loads and declares the entry
//!   graph before evaluating it. `RuntimeCore::precompile_host_module` performs the same
//!   resolve/load/declare step without evaluation. `import.meta.main` is `true` only for
//!   the module marked by `RuntimeCore::set_main_module` and `false` for every other
//!   module; `import.meta.resolve` resolves bare specifiers through the installed loader
//!   and keeps URL, relative, and absolute resolution local.
//! - Synchronous `require(esm)`: the hidden `__thinpack.core.requireEsm(specifier)`
//!   helper resolves, loads, declares and evaluates an ES module graph through the same
//!   `QuickJS` module cache as static/dynamic imports. It returns the CJS-facing
//!   exports Node exposes: an explicit `module.exports` export is returned directly,
//!   modules without a default export or with an explicit `__esModule` export return
//!   their live module namespace, and default-exporting modules return a live
//!   source-text facade namespace that adds an enumerable `__esModule: true` marker.
//!   While loading it notifies the host loader through
//!   `begin_sync_require`/`end_sync_require` so asynchronous loader hooks are bypassed.
//!   A module whose evaluation promise is still pending because of top-level await
//!   throws an `Error` with message prefix `ERR_REQUIRE_ASYNC_MODULE\0`; source that
//!   fails to declare is removed from the backend source cache so a later retry can load
//!   the repaired file. Synchronous evaluation of modules already being evaluated in
//!   the active backend-started graph returns their live namespace for cycles.
//! - Node-style `setTimeout`/`setInterval`/`setImmediate` and clear globals support extra
//!   arguments and handle `ref`/`unref`/`hasRef`/`refresh` (timers). Scheduling metadata
//!   lives in a Rust timer store while callbacks stay in a JS Map; each callback returns
//!   to the core so microtasks drain after it. Delays below 1 clamp to 1 ms; repeating
//!   intervals reschedule relative to callback time; callback exceptions surface and
//!   remove the failed timer. Node coercion warnings, `process.nextTick`, automatic
//!   `AsyncLocalStorage` propagation and numeric `Timeout` coercion are not implemented.
//!
//! Production `__thinpack.core` facade:
//!
//! Alongside the minimal contract namespace, the runtime installs a hidden, frozen
//! `__thinpack.core` object with non-enumerable, non-writable and non-configurable
//! properties for Node-compatible runtime scripts:
//!
//! - `ops` aliases the same mutable object as hidden `__thinpack.ops`.
//! - `refOpPromise`/`unrefOpPromise` accept JS promises carrying hidden core promise ids
//!   and return boolean dispatcher results; hidden `__thinpack.cancelPromise`/
//!   `refPromise`/`unrefPromise` keep working.
//! - `createTimer`/`cancelTimer`/`refTimer`/`unrefTimer`/`refreshTimer` and
//!   `queueImmediate`/`clearImmediate`/`immediateRefCount`/`kRefed` expose production
//!   timer and immediate handle semantics over the same `TimerStore` as the Node-style
//!   globals.
//! - `evalContext(source, specifier)` evaluates classic global script source (non-strict,
//!   with `specifier` as the script filename) in the current context and returns
//!   `[value, null]` or `[null, { thrown, isNativeError, isCompileError }]` using real JS
//!   values without `OpValue` conversion. `requireEsm(specifier)` synchronously
//!   evaluates an ES module through the installed host loader and returns the
//!   CJS-facing exports Node's `require(esm)` exposes, including the live
//!   `__esModule` facade for default-exporting modules (see the synchronous
//!   `require(esm)` notes above).
//! - `getPromiseDetails` returns `[0, null]`/`[1, value]`/`[2, reason]` for real promises
//!   without marking rejections handled. `registerErrorClass` extends the op and promise
//!   rejection error factory; built-in error names are pre-registered and duplicate
//!   registration throws `TypeError`.
//! - `hostObjectBrand` is the legacy `Symbol.for("Deno.core.hostObject")` property key;
//!   `getAsyncContext`/`setAsyncContext` provide explicit runtime context storage;
//!   `memoryUsage` reports `QuickJS` heap totals, used bytes and binary object bytes.
//! - `setUnhandledPromiseRejectionHandler`/`setHandledPromiseRejectionHandler` are invoked
//!   from the host rejection tracker; returning `true` from the unhandled handler marks the
//!   rejection handled and removes it from [`crate::RuntimeCore::unhandled_rejections`].
//!   `setReportExceptionCallback` receives callback exceptions from timers, immediates,
//!   `queueMicrotask` and `nextTick` (when unset, those exceptions propagate to the host as
//!   `setNextTickCallback`/`scheduleNextTick` register and arm a dedicated
//!   `process.nextTick` drain callback that runs before microtasks and again after the
//!   microtask checkpoint drains.
//!   `reportUnhandledException` throws its argument into the engine exception path.
//! - `serialize(value, options)` and `deserialize(bytes, options)` implement structured
//!   clone with a leading `TPSC` magic/version/length header around the `QuickJS` object
//!   codec (reference graph, shared buffers and without bytecode). They support
//!   primitives, plain objects, arrays, `Map`, `Set`, `Date`, `RegExp`, `BigInt`,
//!   `ArrayBuffer`, typed arrays, `DataView`, circular/shared identities and
//!   `SharedArrayBuffer`. Sender `ArrayBuffer`s listed in
//!   `options.transferredArrayBuffers` are copied into the encoded payload at
//!   serialization time and detached afterwards; the receiver gets fresh
//!   `ArrayBuffer`/view objects with the same bytes. `options.hostObjects` lists
//!   explicit host objects by array index, while objects carrying the
//!   `[Symbol.for("Deno.core.hostObject")]` method are serialized through that
//!   method's payload and reconstructed by `options.deserializers[payload.type]`
//!   (host objects in host payloads and shared host identities work; cyclic host
//!   payloads throw `Failed to deserialize host object`). Objects marked through
//!   `globalThis.__thinpack_uncloneable` (`markAsUncloneable`) and unsupported values
//!   (functions, symbols, weak collections, promises, errors) throw `DataCloneError`;
//!   malformed, truncated or trailing bytes throw `TypeError` without terminating the
//!   process.
//!
//! Structured clone and `SharedArrayBuffer` limitations:
//!
//! - The wire format is `QuickJS`-specific and versioned only for this backend; it is not
//!   compatible with V8/deno wire bytes. Decoding never enables bytecode/function
//!   deserialization.
//! - `SharedArrayBuffer` backing stores live in a process-global registry shared by all
//!   `rquickjs` runtimes in the same process, so in-process worker isolates share writes
//!   and cross-thread `Atomics.wait`/`notify` works. Cross-process shared memory is not
//!   supported, `BroadcastChannel` out-of-band SAB delivery is not implemented, and a
//!   serialized message containing SABs is single-use (the receiver holds its own backing
//!   store references after decode; a message that is never deserialized keeps its pinned
//!   backing-store reference alive for the process lifetime).
//!   `ArrayBuffer::from_source_shared`/`JS_NewArrayBuffer` shared buffers work at the
//!   pointer level across isolates in the process but their
//!   external drop callback is never invoked while the shared-buffer hooks are installed,
//!   so the source's backing allocation is not reclaimed by `QuickJS`; avoid relying on
//!   its finalization.
//! - `options.forStorage: true` rejects `SharedArrayBuffer` values; transferred buffers
//!   are still copied and detached. `options.transferredArrayBuffers` on `deserialize`
//!   validates numeric ids but is a no-op because transferred `ArrayBuffer` bytes travel
//!   inside the payload. Duplicate or already-detached transfer entries throw (duplicate
//!   entries throw `TypeError`, already-detached entries throw `DataCloneError`).
//! - `WebAssembly.Module` transfer, `MessagePort` transfer without caller-supplied
//!   deserializers, host `Deserializer` classes and `v8.Serializer`/`Deserializer` are not
//!   implemented. Host objects are only reconstructed through `options.deserializers`.
//!
//! Other facade limitations:
//!
//! - `getAsyncContext`/`setAsyncContext` only store one explicit slot. Unlike V8's
//!   continuation preserved embedder data, values are not propagated automatically across
//!   promise continuations, async functions or timers; production callers save and restore
//!   the context around scopes.
//! - Unhandled rejections are reported after the current microtask turn drains; rejections
//!   handled before then do not emit unhandled events. Handlers returning `true` are treated
//!   as handling the rejection, while exceptions raised by handlers are consumed so the
//!   runtime remains usable.

#![allow(
    missing_docs,
    reason = "internal rquickjs module; public exports are documented at the crate root"
)]

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;
use std::time::Instant;

use rquickjs::{Ctx, Function, Object, Persistent, Runtime, Value, qjs};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::dispatch::{InstalledOp, OpDispatcher};
use crate::error::JsError;
use crate::extension::OpHandler;
use crate::host::HostCallbacks;
use crate::loader::ModuleLoader;
use crate::module::ModuleStatus;
use crate::runtime::OpOutcome;
use crate::source::ExtensionFileSource;
use crate::state::{CoreState, SettledOp};
use crate::value::{OpValue, PromiseId};

mod ab_tracker;
mod convert;
mod core;
mod error;
mod esm_detect;
mod host;
mod modules;
mod ops;
mod regexp_legacy;
mod sab;
mod structured_clone;
#[cfg(test)]
mod tests;
mod timers;
#[cfg(feature = "wasm")]
mod wasm;

pub use self::convert::{
    array_buffer_raw, big_int_from_string, big_int_to_string, data_view_raw, is_plain_object,
    js_value_to_op_value, make_js_error, make_rejected_promise, op_value_to_js, throw_js_error,
    typed_array_raw_inner, value_into_raw,
};
#[cfg(feature = "napi")]
pub use self::core::napi_extension;
pub use self::core::{eval_bytecode_script, set_bytecode_cache_dir};
pub use self::error::{RQuickJsError, exception_details};
pub use self::esm_detect::is_esm_syntax;
pub use self::modules::JsModuleHost;
#[cfg(feature = "wasm")]
pub use self::wasm::wasm_extension;

#[cfg(feature = "wasm")]
type WasmLibraryLoader = Box<dyn FnOnce() -> Option<Vec<u8>> + Send + Sync>;

#[cfg(feature = "wasm")]
pub(crate) enum PendingWasmLibrary {
    Path(std::path::PathBuf),
    Embedded(Vec<u8>),
    EmbeddedLazy(WasmLibraryLoader),
}

#[cfg(feature = "wasm")]
struct PendingWasmLibrarySlot {
    installed: bool,
    pending: Option<PendingWasmLibrary>,
}

#[cfg(feature = "wasm")]
impl PendingWasmLibrarySlot {
    const fn new() -> Self {
        Self {
            installed: false,
            pending: None,
        }
    }

    fn set(&mut self, config: PendingWasmLibrary) {
        if !self.installed && self.pending.is_none() {
            self.pending = Some(config);
        }
    }

    fn flush(&mut self, consume: impl FnOnce(PendingWasmLibrary)) {
        if !self.installed {
            self.installed = true;
            if let Some(pending) = self.pending.take() {
                consume(pending);
            }
        }
    }
}

/// Process-wide WAMR library registration stored with pure `std` types so
/// callers (`thinpack-rt` startup) never strongly reference `thinpack-wasm`
/// when the `wasm` capability is omitted by `--gc-sections`.
#[cfg(feature = "wasm")]
static PENDING_WASM_LIBRARY: std::sync::Mutex<PendingWasmLibrarySlot> =
    std::sync::Mutex::new(PendingWasmLibrarySlot::new());

#[cfg(feature = "wasm")]
fn set_pending_wasm_library(config: PendingWasmLibrary) {
    PENDING_WASM_LIBRARY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .set(config);
}

#[cfg(feature = "wasm")]
pub(crate) fn flush_pending_wasm_library(consume: impl FnOnce(PendingWasmLibrary)) {
    PENDING_WASM_LIBRARY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .flush(consume);
}

/// Registers embedded WAMR shared-library bytes for `WebAssembly`.
#[cfg(feature = "wasm")]
pub fn install_wasm_library(bytes: Vec<u8>) {
    set_pending_wasm_library(PendingWasmLibrary::Embedded(bytes));
}

/// Registers embedded WAMR shared-library bytes for `WebAssembly` (no-op without the `wasm` feature).
#[cfg(not(feature = "wasm"))]
pub fn install_wasm_library(_bytes: Vec<u8>) {}

/// Registers a lazy loader for embedded WAMR shared-library bytes so startup
/// does not eagerly copy or decompress the library when `WebAssembly` is unused.
#[cfg(feature = "wasm")]
pub fn install_wasm_library_loader(
    loader: impl FnOnce() -> Option<Vec<u8>> + Send + Sync + 'static,
) {
    set_pending_wasm_library(PendingWasmLibrary::EmbeddedLazy(Box::new(loader)));
}

/// Registers a lazy loader for embedded WAMR shared-library bytes (no-op without the `wasm` feature).
#[cfg(not(feature = "wasm"))]
pub fn install_wasm_library_loader(
    _loader: impl FnOnce() -> Option<Vec<u8>> + Send + Sync + 'static,
) {
}

/// Registers a host path to a WAMR shared library for `WebAssembly`.
#[cfg(feature = "wasm")]
pub fn install_wasm_library_path(path: std::path::PathBuf) {
    set_pending_wasm_library(PendingWasmLibrary::Path(path));
}

/// Registers a host path to a WAMR shared library (no-op without the `wasm` feature).
#[cfg(not(feature = "wasm"))]
pub fn install_wasm_library_path(_path: std::path::PathBuf) {}

use self::convert::{
    engine_helpers, install_view_getters, js_value_to_op_value_raw, map_conversion_error,
    remove_view_getters,
};
use self::error::{
    PendingRejections, RejectionState, exception_details_unformatted,
    exception_details_with_formatted, flush_pending_rejections, flush_pending_rejections_when_idle,
    map_engine_error, map_engine_error_recording, promise_key,
};
use self::modules::{
    ModuleStore, RegisteredModules, evaluate_module_in_ctx, install_module_hooks,
    precompile_module_in_ctx,
};
use self::ops::{
    PendingJsPromise, commit_op_functions, install_promise_bridge, invoke_direct_host_in_ctx,
    prepare_op_functions, resolve_direct_host_output_in_ctx, resolve_direct_promise_in_ctx,
};
use self::timers::{TimerStore, fire_timer, install_timer_bridge};

const BOOTSTRAP: ExtensionFileSource = ExtensionFileSource::new_compressed(
    "thinpack:engine/bootstrap",
    thinpack_js::js_script!("rquickjs/bootstrap.js"),
);

#[derive(Default)]
pub(crate) struct BridgeHelpers {
    rt: Option<*mut qjs::JSRuntime>,
    promise_id_atom: Option<qjs::JSAtom>,
    invoke_timer: Option<qjs::JSValue>,
    make_error: Option<Persistent<Function<'static>>>,
    notify_unhandled_rejection: Option<Persistent<Function<'static>>>,
    notify_handled_rejection: Option<Persistent<Function<'static>>>,
    pub(crate) pending_js_promises: RefCell<FxHashMap<PromiseId, PendingJsPromise>>,
}

impl Drop for BridgeHelpers {
    fn drop(&mut self) {
        self.clear();
    }
}

impl BridgeHelpers {
    fn load<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Self> {
        let ctx_ptr = ctx.as_raw().as_ptr();
        // SAFETY: `ctx_ptr` is live and belongs to a single `JSRuntime`.
        let rt = unsafe { qjs::JS_GetRuntime(ctx_ptr) };
        let mut loaded = Self::default();
        loaded.rt = Some(rt);
        let helpers: Object<'js> = engine_helpers(ctx)?;
        let promise_id_symbol: Value<'js> = helpers.get("promiseIdSymbol")?;
        helpers.remove("promiseIdSymbol")?;
        // SAFETY: `ctx_ptr` is live and `promise_id_symbol` is a live symbol value;
        // `JS_ValueToAtom` duplicates its reference and returns an owned `JSAtom`.
        let atom = unsafe { qjs::JS_ValueToAtom(ctx_ptr, promise_id_symbol.as_raw()) };
        if atom == qjs::JS_ATOM_NULL {
            return Err(rquickjs::Error::Exception);
        }
        loaded.promise_id_atom = Some(atom);
        let invoke_timer: Function<'js> = helpers.get("invokeTimer")?;
        loaded.invoke_timer = Some(value_into_raw(ctx, invoke_timer.into_value()));
        let save_fn = |name: &str| -> rquickjs::Result<Persistent<Function<'static>>> {
            let func: Function<'js> = helpers.get(name)?;
            Ok(Persistent::save(ctx, func))
        };
        loaded.make_error = Some(save_fn("makeError")?);
        loaded.notify_unhandled_rejection = Some(save_fn("notifyUnhandledRejection")?);
        loaded.notify_handled_rejection = Some(save_fn("notifyHandledRejection")?);
        Ok(loaded)
    }

    fn clear(&mut self) {
        if let Some(rt) = self.rt.take() {
            for (_, entry) in self.pending_js_promises.get_mut().drain() {
                // SAFETY: `rt` is still live when `BridgeHelpers::clear` runs
                // (called from `RQuickJsRuntime::drop` or on partial load error).
                unsafe { entry.free_rt(rt) };
            }
            if let Some(atom) = self.promise_id_atom.take() {
                // SAFETY: `rt` is live and `atom` is uniquely owned by `self`.
                unsafe { qjs::JS_FreeAtomRT(rt, atom) };
            }
            if let Some(invoke_timer) = self.invoke_timer.take() {
                // SAFETY: `rt` is live and `invoke_timer` is uniquely owned by `self`.
                unsafe { qjs::JS_FreeValueRT(rt, invoke_timer) };
            }
        } else {
            self.pending_js_promises.get_mut().clear();
            self.promise_id_atom = None;
            self.invoke_timer = None;
        }
        self.make_error = None;
        self.notify_unhandled_rejection = None;
        self.notify_handled_rejection = None;
    }

    pub(crate) const fn promise_id_atom(&self) -> qjs::JSAtom {
        self.promise_id_atom
            .expect("promiseIdSymbol atom is installed")
    }

    pub(crate) const fn invoke_timer_raw(&self) -> qjs::JSValue {
        self.invoke_timer.expect("invokeTimer helper is installed")
    }

    pub(crate) fn make_error<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
        self.make_error
            .as_ref()
            .expect("makeError helper is installed")
            .clone()
            .restore(ctx)
    }

    fn notify_unhandled_rejection<'js>(
        &self,
        ctx: &Ctx<'js>,
    ) -> rquickjs::Result<Option<Function<'js>>> {
        self.notify_unhandled_rejection
            .as_ref()
            .map(|func| func.clone().restore(ctx))
            .transpose()
    }

    fn notify_handled_rejection<'js>(
        &self,
        ctx: &Ctx<'js>,
    ) -> rquickjs::Result<Option<Function<'js>>> {
        self.notify_handled_rejection
            .as_ref()
            .map(|func| func.clone().restore(ctx))
            .transpose()
    }
}

pub(crate) fn notify_unhandled_rejection<'js>(
    ctx: &Ctx<'js>,
    bridge: &RefCell<BridgeHelpers>,
    promise: Value<'js>,
    reason: Value<'js>,
) -> bool {
    let Some(notify) = bridge
        .borrow()
        .notify_unhandled_rejection(ctx)
        .ok()
        .flatten()
    else {
        return false;
    };
    match notify.call::<_, bool>((promise, reason)) {
        Ok(handled) => handled,
        Err(error) => {
            if matches!(error, rquickjs::Error::Exception) {
                let _ = ctx.catch();
            }
            false
        }
    }
}

fn notify_handled_rejection<'js>(
    ctx: &Ctx<'js>,
    bridge: &RefCell<BridgeHelpers>,
    promise: Value<'js>,
) {
    let Some(notify) = bridge.borrow().notify_handled_rejection(ctx).ok().flatten() else {
        return;
    };
    if let Err(error) = notify.call::<_, ()>((promise,))
        && matches!(error, rquickjs::Error::Exception)
    {
        let _ = ctx.catch();
    }
}

/// Dedicated `process.nextTick` scheduling state.
///
/// Checking `pending` is a single `Cell<bool>` read on the hot path so microtask
/// draining pays zero extra JS calls when no `nextTick` callbacks are queued.
#[derive(Default)]
struct NextTickState {
    pending: Cell<bool>,
    rt: Cell<Option<*mut qjs::JSRuntime>>,
    drain_fn: Cell<Option<qjs::JSValue>>,
}

impl Drop for NextTickState {
    fn drop(&mut self) {
        self.clear();
    }
}

impl NextTickState {
    fn set_callback(&self, ctx: &Ctx<'_>, func: Option<Function<'_>>) {
        let ctx_ptr = ctx.as_raw().as_ptr();
        // SAFETY: `ctx_ptr` is live and belongs to a single `JSRuntime`.
        let rt = unsafe { qjs::JS_GetRuntime(ctx_ptr) };
        self.rt.set(Some(rt));
        if let Some(prev) = self.drain_fn.take() {
            // SAFETY: `ctx_ptr` is live and `prev` is uniquely owned by `self`.
            unsafe { qjs::JS_FreeValue(ctx_ptr, prev) };
        }
        if let Some(func) = func {
            self.drain_fn
                .set(Some(value_into_raw(ctx, func.into_value())));
        }
    }

    fn clear(&self) {
        self.pending.set(false);
        if let Some(rt) = self.rt.take()
            && let Some(func) = self.drain_fn.take()
        {
            // SAFETY: `rt` is still live when `NextTickState::clear` runs
            // (called from `RQuickJsRuntime::drop` before `JS_FreeRuntime`).
            unsafe { qjs::JS_FreeValueRT(rt, func) };
        } else {
            self.drain_fn.set(None);
        }
    }
}

fn install_next_tick_bridge<'js>(
    ctx: &Ctx<'js>,
    helpers: &Object<'js>,
    next_tick: &Rc<NextTickState>,
) -> rquickjs::Result<()> {
    let callback_state = Rc::clone(next_tick);
    let set_callback = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, callback: Value<'js>| -> rquickjs::Result<()> {
            if callback.is_null() || callback.is_undefined() {
                callback_state.set_callback(&call_ctx, None);
                return Ok(());
            }
            let Some(func) = callback.into_function() else {
                return Err(rquickjs::Exception::throw_type(
                    &call_ctx,
                    "expected a function",
                ));
            };
            callback_state.set_callback(&call_ctx, Some(func));
            Ok(())
        },
    )?;

    let pending_state = Rc::clone(next_tick);
    let schedule = Function::new(ctx.clone(), move || {
        pending_state.pending.set(true);
    })?;

    helpers.set("setNextTickCallback", set_callback)?;
    helpers.set("scheduleNextTick", schedule)
}

/// Engine state owned by [`crate::RuntimeCore`].
pub(crate) struct RQuickJsRuntime {
    pub(crate) context: rquickjs::Context,
    pub(crate) runtime: Runtime,
    pub(crate) unhandled_rejections: Rc<RefCell<RejectionState>>,
    pub(crate) pending_rejections: Rc<RefCell<PendingRejections>>,
    registered: RegisteredModules,
    evaluated_modules: Rc<RefCell<FxHashSet<String>>>,
    pub(crate) timers: Rc<RefCell<TimerStore>>,
    dispatcher: Rc<RefCell<Option<OpDispatcher>>>,
    callbacks: Rc<RefCell<host::CallbackTable>>,
    host: Rc<host::RQuickJsHost>,
    realms: Rc<RefCell<core::RealmTable>>,
    promise_hooks: Rc<RefCell<core::PromiseHooksState>>,
    promise_hook: core::PromiseHookController,
    #[cfg(feature = "wasm")]
    realm_hooks: Rc<RefCell<core::RealmHooks>>,
    #[cfg(feature = "napi")]
    napi: Rc<RefCell<core::NativeAddonSlot>>,
    pub(crate) bridge: Rc<RefCell<BridgeHelpers>>,
    sab_waiters: Rc<RefCell<sab::SabWaiterTable>>,
    next_tick: Rc<NextTickState>,
    pub(crate) last_formatted_exception: RefCell<Option<String>>,
    /// Owns the `RegisteredModules` value pointed to by the runtime's dynamic
    /// import hook opaque pointer; declared after `context`/`runtime` so it
    /// outlives `JS_FreeRuntime`.
    dynamic_import_state: Box<RegisteredModules>,
    /// Owns the native `RegExp.prototype.exec` closure state; cleared in `Drop`
    /// before `JS_FreeRuntime` runs.
    regexp_legacy: Box<regexp_legacy::RegExpLegacyState>,
    /// Owns the per-runtime `ArrayBuffer`/`SharedArrayBuffer` byte counters and
    /// opaque pointer target for `tracked_ab_realloc` and `sab_free`; declared
    /// LAST so finalizers running during `JS_FreeRuntime` see a live tracker.
    ab_tracker: Box<ab_tracker::ArrayBufferTracker>,
    #[cfg(test)]
    fail_install_after: Cell<Option<usize>>,
}

impl Drop for RQuickJsRuntime {
    fn drop(&mut self) {
        self.promise_hook.detach();
        self.context.with(|ctx| {
            remove_view_getters(&ctx);
            #[cfg(feature = "wasm")]
            core::remove_realm_hook_registrar(&ctx);
            #[cfg(feature = "napi")]
            core::remove_native_addon_registrar(&ctx);
        });
        self.bridge.borrow_mut().clear();
        self.sab_waiters.borrow_mut().clear();
        self.next_tick.clear();
        self.regexp_legacy.clear();
        self.ab_tracker.clear_values();
        self.pending_rejections.borrow_mut().clear();
        self.callbacks.borrow_mut().clear();
        self.registered.clear_compile_import_callbacks();
        #[cfg(feature = "wasm")]
        if let Ok(mut realm_hooks) = self.realm_hooks.try_borrow_mut() {
            realm_hooks.clear();
        }
        if let Ok(mut hooks) = self.promise_hooks.try_borrow_mut() {
            hooks.clear();
        }
        if let Ok(mut realms) = self.realms.try_borrow_mut() {
            realms.clear();
        }
        if let Ok(mut dispatcher) = self.dispatcher.try_borrow_mut() {
            *dispatcher = None;
        }
        #[cfg(feature = "napi")]
        if let Ok(mut napi) = self.napi.try_borrow_mut() {
            napi.clear();
        }
    }
}

impl fmt::Debug for RQuickJsRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RQuickJsRuntime")
            .field("dispatcher_installed", &self.dispatcher.borrow().is_some())
            .finish_non_exhaustive()
    }
}

impl RQuickJsRuntime {
    pub(crate) fn new() -> Result<Self, RQuickJsError> {
        // Allocate opaque targets before `Runtime`/`Context` so even an early
        // error return drops QuickJS before these boxes are freed.
        let ab_tracker = Box::new(ab_tracker::ArrayBufferTracker::default());
        let regexp_legacy = Box::new(regexp_legacy::RegExpLegacyState::default());
        let modules = Rc::new(RefCell::new(ModuleStore::default()));
        let module_loader = Rc::new(RefCell::new(None));
        let registered = RegisteredModules {
            modules: Rc::clone(&modules),
            loader: Rc::clone(&module_loader),
            in_host_call: Rc::new(Cell::new(false)),
            compile_callbacks: Rc::new(RefCell::new(FxHashMap::default())),
        };
        let dynamic_import_state = Box::new(registered.clone());

        let runtime = Runtime::new().map_err(RQuickJsError::Engine)?;
        let unhandled_rejections = Rc::new(RefCell::new(RejectionState::default()));
        let pending_rejections = Rc::new(RefCell::new(PendingRejections::default()));
        let bridge = Rc::new(RefCell::new(BridgeHelpers::default()));
        install_rejection_tracker(
            &runtime,
            Rc::clone(&unhandled_rejections),
            Rc::clone(&pending_rejections),
            Rc::clone(&bridge),
        );
        let timers = Rc::new(RefCell::new(TimerStore::default()));
        let dispatcher = Rc::new(RefCell::new(None));
        let callbacks = Rc::new(RefCell::new(host::CallbackTable::default()));
        let host_handle = Rc::new(host::RQuickJsHost::new(Rc::clone(&callbacks)));
        let realms = Rc::new(RefCell::new(core::RealmTable::new(runtime.clone())));
        let promise_hooks = Rc::new(RefCell::new(core::PromiseHooksState::default()));
        #[cfg(feature = "wasm")]
        let realm_hooks = Rc::new(RefCell::new(core::RealmHooks::default()));
        #[cfg(feature = "napi")]
        let napi_state = Rc::new(RefCell::new(core::NativeAddonSlot::default()));
        runtime.set_loader(registered.clone(), registered.clone());
        let promise_hooks_active = Rc::new(Cell::new(false));
        let context = rquickjs::Context::full(&runtime).map_err(RQuickJsError::Engine)?;
        let promise_hook = context.with(|ctx| {
            // SAFETY: `ctx` is live and belongs to a single `JSRuntime`.
            let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
            configure_stack_size(rt_ptr);
            core::PromiseHookController::new(
                rt_ptr,
                Rc::clone(&modules),
                Rc::clone(&promise_hooks),
                Rc::clone(&promise_hooks_active),
            )
        });
        modules
            .borrow_mut()
            .set_promise_hook(promise_hook.downgrade());

        let rt = Self {
            context,
            runtime,
            unhandled_rejections,
            pending_rejections,
            registered,
            evaluated_modules: Rc::new(RefCell::new(FxHashSet::default())),
            timers,
            dispatcher,
            callbacks,
            host: host_handle,
            realms,
            promise_hooks,
            promise_hook,
            #[cfg(feature = "wasm")]
            realm_hooks,
            #[cfg(feature = "napi")]
            napi: napi_state,
            bridge,
            sab_waiters: Rc::new(RefCell::new(sab::SabWaiterTable::default())),
            next_tick: Rc::new(NextTickState::default()),
            last_formatted_exception: RefCell::new(None),
            dynamic_import_state,
            regexp_legacy,
            ab_tracker,
            #[cfg(test)]
            fail_install_after: Cell::new(None),
        };
        rt.install_bootstrap(&promise_hooks_active)?;
        Ok(rt)
    }

    fn install_bootstrap(
        &self,
        promise_hooks_active: &Rc<Cell<bool>>,
    ) -> Result<(), RQuickJsError> {
        let dynamic_import_opaque = (&raw const *self.dynamic_import_state)
            .cast_mut()
            .cast::<std::ffi::c_void>();
        let loaded_bridge = self.context.with(|ctx| {
            let install = || -> rquickjs::Result<BridgeHelpers> {
                // SAFETY: `ctx` is live and `dynamic_import_opaque` points to a
                // heap allocation owned by `RQuickJsRuntime` for the runtime's
                // entire lifetime.
                unsafe {
                    let runtime_ptr = qjs::JS_GetRuntime(ctx.as_raw().as_ptr());
                    qjs::JS_SetDynamicImportFunc(
                        runtime_ptr,
                        Some(modules::dynamic_import_hook),
                        dynamic_import_opaque,
                    );
                }
                sab::install_shared_array_buffer_hooks(
                    &ctx,
                    &self.ab_tracker,
                    &self.dispatcher,
                    &self.sab_waiters,
                )?;
                ab_tracker::install_array_buffer_tracker(&ctx, &self.ab_tracker)?;
                install_view_getters(&ctx)?;
                core::eval_extension_file(&ctx, &BOOTSTRAP)?;
                let helpers = engine_helpers(&ctx)?;
                regexp_legacy::install_regexp_legacy_hook(&ctx, &helpers, &self.regexp_legacy)?;
                install_promise_bridge(&ctx, &self.dispatcher)?;
                install_module_hooks(&ctx, &self.registered.modules)?;
                let pending_modules = Rc::clone(&self.registered.modules);
                let evaluated_modules = Rc::clone(&self.evaluated_modules);
                let has_pending_flag = pending_modules.borrow().has_pending_promises_flag();
                helpers.set(
                    "isModulePending",
                    Function::new(ctx.clone(), move |specifier: String| -> bool {
                        has_pending_flag.get()
                            && evaluated_modules.borrow().contains(&specifier)
                            && matches!(
                                pending_modules.borrow().status(&specifier),
                                ModuleStatus::Pending
                            )
                    })?,
                )?;
                install_timer_bridge(&ctx, &self.timers)?;
                install_next_tick_bridge(&ctx, &helpers, &self.next_tick)?;
                #[cfg(feature = "wasm")]
                core::install_realm_hook_registrar(&ctx, Rc::clone(&self.realm_hooks));
                #[cfg(feature = "napi")]
                core::install_native_addon_registrar(&ctx, Rc::clone(&self.napi));
                core::install_core_facade(
                    &ctx,
                    &self.registered,
                    &self.callbacks,
                    &self.realms,
                    &self.promise_hooks,
                    promise_hooks_active,
                    self.promise_hook.downgrade(),
                    #[cfg(feature = "wasm")]
                    &self.realm_hooks,
                    #[cfg(feature = "napi")]
                    &self.napi,
                    self.ab_tracker.counters(),
                )?;
                BridgeHelpers::load(&ctx)
            };
            install().map_err(|error| map_engine_error(&ctx, error))
        })?;
        *self.bridge.borrow_mut() = loaded_bridge;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn set_fail_install_after(&self, index: usize) {
        self.fail_install_after.set(Some(index));
    }

    pub(crate) fn host(&self) -> Rc<dyn HostCallbacks> {
        let host: Rc<host::RQuickJsHost> = Rc::clone(&self.host);
        host
    }

    pub(crate) fn install_ops(&self, bindings: &[InstalledOp]) -> Result<(), RQuickJsError> {
        self.context.with(|ctx| {
            let prepared = prepare_op_functions(&ctx, bindings, &self.bridge)
                .map_err(|error| map_engine_error(&ctx, error))?;
            #[cfg(test)]
            if let Some(index) = self.fail_install_after.get()
                && index < prepared.len()
            {
                self.fail_install_after.set(None);
                return Err(RQuickJsError::InstallFailure(index));
            }
            commit_op_functions(&ctx, prepared).map_err(|error| map_engine_error(&ctx, error))
        })?;
        if let Some(binding) = bindings.first() {
            *self.dispatcher.borrow_mut() = Some(binding.dispatcher().clone());
        }
        Ok(())
    }

    pub(crate) fn invoke_direct_host(
        &self,
        state: &RefCell<CoreState>,
        handler: OpHandler,
        args: Vec<OpValue>,
    ) -> Result<OpOutcome, RQuickJsError> {
        self.context.with(|ctx| {
            invoke_direct_host_in_ctx(&ctx, state, handler, args)
                .map_err(|error| map_engine_error(&ctx, error))
        })
    }

    pub(crate) fn take_formatted_exception(&self) -> Option<String> {
        self.last_formatted_exception.borrow_mut().take()
    }

    pub(crate) fn eval_script(&self, source: &str) -> Result<OpValue, RQuickJsError> {
        *self.last_formatted_exception.borrow_mut() = None;
        let value = self.context.with(|ctx| {
            let value = ctx.eval::<Value<'_>, _>(source).map_err(|error| {
                map_engine_error_recording(&ctx, error, &self.last_formatted_exception)
            })?;
            js_value_to_op_value_raw(value).map_err(|error| map_conversion_error(&ctx, error))
        })?;
        if !self.next_tick.pending.get() {
            flush_pending_rejections_when_idle(self)?;
        }
        Ok(value)
    }

    pub(crate) fn eval_script_named(
        &self,
        name: &str,
        source: &str,
    ) -> Result<OpValue, RQuickJsError> {
        *self.last_formatted_exception.borrow_mut() = None;
        let value = self.context.with(|ctx| {
            let value = core::eval_script_with_name(&ctx, name, source).map_err(|error| {
                map_engine_error_recording(&ctx, error, &self.last_formatted_exception)
            })?;
            js_value_to_op_value_raw(value).map_err(|error| map_conversion_error(&ctx, error))
        })?;
        if !self.next_tick.pending.get() {
            flush_pending_rejections_when_idle(self)?;
        }
        Ok(value)
    }

    pub(crate) fn execute_script_named(
        &self,
        name: &str,
        source: &str,
    ) -> Result<(), RQuickJsError> {
        *self.last_formatted_exception.borrow_mut() = None;
        self.context.with(|ctx| {
            core::eval_script_with_name(&ctx, name, source)
                .map(|_| ())
                .map_err(|error| {
                    map_engine_error_recording(&ctx, error, &self.last_formatted_exception)
                })
        })?;
        if !self.next_tick.pending.get() {
            flush_pending_rejections_when_idle(self)?;
        }
        Ok(())
    }

    pub(crate) fn precompile_module(&self, specifier: &str) -> Result<(), RQuickJsError> {
        *self.last_formatted_exception.borrow_mut() = None;
        self.evaluated_modules
            .borrow_mut()
            .insert(specifier.to_owned());
        let registered = self.registered.clone();
        self.context.with(|ctx| {
            precompile_module_in_ctx(&ctx, &registered, specifier, &self.last_formatted_exception)
        })
    }

    pub(crate) fn set_prefer_embedded_bytecode(&self, prefer: bool) {
        self.registered.modules.borrow_mut().skip_embedded_bytecode = !prefer;
    }

    pub(crate) fn register_module(&self, specifier: &str, source: &str) {
        self.registered
            .modules
            .borrow_mut()
            .register_source(specifier, source);
    }

    pub(crate) fn evaluate_module(&self, specifier: &str) -> Result<(), RQuickJsError> {
        self.evaluated_modules
            .borrow_mut()
            .insert(specifier.to_owned());
        let registered = self.registered.clone();
        self.context
            .with(|ctx| evaluate_module_in_ctx(&ctx, &registered, specifier))
    }

    pub(crate) fn module_status(&self, specifier: &str) -> ModuleStatus {
        self.registered.modules.borrow().status(specifier)
    }

    pub(crate) fn set_module_loader(&self, loader: Rc<dyn ModuleLoader>) {
        *self.registered.loader.borrow_mut() = Some(loader);
    }

    pub(crate) fn set_main_module(&self, specifier: &str) {
        self.evaluated_modules
            .borrow_mut()
            .insert(specifier.to_owned());
        self.registered
            .modules
            .borrow_mut()
            .set_main_module(specifier);
    }

    pub(crate) fn flush_settlements(
        &self,
        state: &RefCell<CoreState>,
    ) -> Result<(), RQuickJsError> {
        if state.borrow().queued_settlements.is_empty() {
            return Ok(());
        }
        self.context.with(|ctx| {
            loop {
                let Some(SettledOp {
                    promise_id,
                    value,
                    host,
                }) = state.borrow_mut().queued_settlements.pop_front()
                else {
                    break;
                };
                if host {
                    let result = resolve_direct_host_output_in_ctx(&ctx, value);
                    state.borrow_mut().host_results.insert(promise_id, result);
                } else {
                    match sab::try_settle_wait_async(&ctx, &self.sab_waiters, promise_id, value) {
                        sab::WaitAsyncSettle::Settled(result) => {
                            result.map_err(|error| map_engine_error(&ctx, error))?;
                        }
                        sab::WaitAsyncSettle::NotOwned(value) => {
                            resolve_direct_promise_in_ctx(&ctx, &self.bridge, promise_id, value)
                                .map_err(|error| map_engine_error(&ctx, error))?;
                        }
                    }
                }
            }
            Ok(())
        })
    }

    pub(crate) fn drain_jobs(&self) -> Result<usize, RQuickJsError> {
        *self.last_formatted_exception.borrow_mut() = None;
        let mut had_work = false;
        loop {
            if self.next_tick.pending.get() || self.runtime.is_job_pending() {
                let ran = self.context.with(|ctx| self.drain_jobs_in_ctx(&ctx))?;
                had_work |= ran;
            }
            if !self.pending_rejections.borrow().is_empty() {
                flush_pending_rejections(self)?;
                if self.next_tick.pending.get() || self.runtime.is_job_pending() {
                    continue;
                }
            }
            break;
        }
        Ok(usize::from(had_work))
    }

    fn drain_jobs_in_ctx(&self, ctx: &Ctx<'_>) -> Result<bool, RQuickJsError> {
        let mut ran = false;
        // SAFETY: `ctx` is live and belongs to a single `JSRuntime`.
        let rt_ptr = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
        self.promise_hook.flush_sync_await_bracket(ctx);
        loop {
            if self.next_tick.pending.get() {
                ran |= self.drain_next_ticks(ctx)?;
                self.promise_hook.flush_sync_await_bracket(ctx);
            }
            // Drain the entire pending microtask checkpoint atomically before
            // re-checking `process.nextTick`, matching Node.js semantics.
            loop {
                let mut job_ctx: *mut qjs::JSContext = std::ptr::null_mut();
                // SAFETY: `rt_ptr` is the live runtime whose lock is held by `ctx`.
                let status = unsafe { qjs::JS_ExecutePendingJob(rt_ptr, &raw mut job_ctx) };
                match status.cmp(&0) {
                    std::cmp::Ordering::Equal => break,
                    std::cmp::Ordering::Greater => {
                        ran = true;
                        self.promise_hook.flush_sync_await_bracket(ctx);
                    }
                    std::cmp::Ordering::Less => {
                        self.promise_hook.flush_sync_await_bracket(ctx);
                        if job_ctx.is_null() {
                            ran = true;
                            continue;
                        }
                        // SAFETY: `JS_ExecutePendingJob` returned `< 0` and reported the live
                        // context `job_ctx` in `rt_ptr` holding the pending exception;
                        // `JS_GetException` takes ownership of the thrown value and clears it.
                        let raw_exception = unsafe { qjs::JS_GetException(job_ctx) };
                        // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the value tag.
                        if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw_exception) }
                            == qjs::JS_TAG_EXCEPTION
                        {
                            return Err(RQuickJsError::Engine(rquickjs::Error::Unknown));
                        }
                        // SAFETY: `raw_exception` is an owned non-exception `JSValue` in the
                        // same `JSRuntime` as `ctx`; binding it to `ctx` lets `formatThrown`
                        // resolve `__engineCore` even when the job threw inside a `vm` realm.
                        let value = unsafe { Value::from_raw(ctx.clone(), raw_exception) };
                        let (exception, formatted) = exception_details_with_formatted(&value);
                        *self.last_formatted_exception.borrow_mut() = formatted;
                        return Err(RQuickJsError::JsException(exception));
                    }
                }
            }
            if !self.next_tick.pending.get() {
                return Ok(ran);
            }
        }
    }

    fn drain_next_ticks(&self, ctx: &Ctx<'_>) -> Result<bool, RQuickJsError> {
        let mut drained = false;
        let ctx_ptr = ctx.as_raw().as_ptr();
        while self.next_tick.pending.get() {
            self.next_tick.pending.set(false);
            let Some(func) = self.next_tick.drain_fn.get() else {
                break;
            };
            drained = true;
            // Hold an independent ref across the call in case JS replaces or clears
            // the drain callback while running.
            // SAFETY: `ctx_ptr` is live and `func` is a live JS function owned by `self.next_tick`.
            let callee = unsafe { qjs::JS_DupValue(ctx_ptr, func) };
            // SAFETY: `ctx_ptr` is live and `callee` is an owned JS function value.
            let res = unsafe {
                qjs::JS_Call(ctx_ptr, callee, qjs::JS_UNDEFINED, 0, std::ptr::null_mut())
            };
            // SAFETY: `callee` was duplicated above and is released once here.
            unsafe { qjs::JS_FreeValue(ctx_ptr, callee) };
            // SAFETY: `JS_IsException` only inspects the value tag.
            if unsafe { qjs::JS_IsException(res) } {
                return Err(map_engine_error_recording(
                    ctx,
                    rquickjs::Error::Exception,
                    &self.last_formatted_exception,
                ));
            }
            // SAFETY: `res` is an owned non-exception `JSValue` returned by `JS_Call`.
            unsafe { qjs::JS_FreeValue(ctx_ptr, res) };
        }
        Ok(drained)
    }

    pub(crate) fn next_timer_deadline(&self) -> Option<Instant> {
        let timer = self.timers.borrow().next_deadline();
        let sab = self.sab_waiters.borrow().next_local_deadline();
        match (timer, sab) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub(crate) fn has_refed_timers_or_immediates(&self) -> bool {
        self.timers.borrow().has_refed() || self.sab_waiters.borrow().has_local_waiters()
    }

    pub(crate) fn has_queued_immediates(&self) -> bool {
        self.timers.borrow().has_immediates()
    }

    pub(crate) fn next_immediate_cutoff(&self) -> u32 {
        self.timers.borrow().next_id()
    }

    pub(crate) fn run_due_timer(&self, now: Instant) -> Result<bool, RQuickJsError> {
        let due = self.timers.borrow_mut().take_due_timer(now);
        if let Some((id, repeating)) = due {
            return fire_timer(self, id, repeating);
        }
        if self.sab_waiters.borrow().has_local_waiters() {
            return self.context.with(|ctx| {
                sab::run_due_local_waiter(&ctx, &self.sab_waiters, now)
                    .map_err(|error| map_engine_error(&ctx, error))
            });
        }
        Ok(false)
    }

    pub(crate) fn run_immediate_before(&self, cutoff_id: u32) -> Result<bool, RQuickJsError> {
        let Some(id) = self.timers.borrow_mut().take_immediate_before(cutoff_id) else {
            return Ok(false);
        };
        fire_timer(self, id, false)
    }

    pub(crate) fn unhandled_rejections(&self) -> Vec<JsError> {
        let (exceptions, first_formatted) = self
            .unhandled_rejections
            .borrow()
            .snapshot_with_first_formatted();
        if !exceptions.is_empty() {
            *self.last_formatted_exception.borrow_mut() = first_formatted;
        }
        exceptions
    }
}

/// Upper bound on `QuickJS`'s software stack guard across all platforms.
///
/// `QuickJS-NG` defaults to 1 MiB (`JS_DEFAULT_STACK_SIZE`), which limits
/// non-tail JS recursion to ~1,767 frames on Linux/macOS (vs ~12.5k in Node)
/// and overflows in Windows MSVC debug builds on deep builtin `require()` chains.
/// Raising the cap to 7 MiB safely within the actual OS thread stack reservation
/// (8 MiB default on Linux/macOS/Windows `thinpack-rt` main threads) reaches
/// ~10k+ JS frames while preserving ~1 MiB of headroom for Rust unwinding,
/// exception formatting, and stack guard pages.
const MAX_JS_STACK_SIZE: usize = 7 * 1024 * 1024;
/// Minimum OS stack headroom kept below `QuickJS`'s software stack guard for
/// Rust unwinding, exception formatting, and OS stack guard pages.
const JS_STACK_SAFETY_MARGIN: usize = 512 * 1024;

fn compute_max_stack_size(sp: usize, low: usize, high: usize) -> Option<usize> {
    if sp <= low || sp > high {
        return None;
    }
    let available = sp - low;
    let reserve = JS_STACK_SAFETY_MARGIN.min(available / 2);
    let usable = available.saturating_sub(reserve);
    (usable > 0).then(|| usable.min(MAX_JS_STACK_SIZE))
}

#[cfg(windows)]
fn current_thread_stack_bounds(_sp: usize) -> Option<(usize, usize)> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadStackLimits(low_limit: *mut usize, high_limit: *mut usize);
    }

    let mut low: usize = 0;
    let mut high: usize = 0;
    // SAFETY: `GetCurrentThreadStackLimits` writes the current thread's stack
    // reservation bounds (`DeallocationStack` and `StackBase`) into the two
    // out pointers.
    unsafe { GetCurrentThreadStackLimits(&raw mut low, &raw mut high) };
    Some((low, high))
}

#[cfg(target_os = "linux")]
fn current_thread_stack_bounds(sp: usize) -> Option<(usize, usize)> {
    let mut attr = std::mem::MaybeUninit::<libc::pthread_attr_t>::zeroed();
    // SAFETY: `pthread_getattr_np` initializes `attr` for the calling thread.
    if unsafe { libc::pthread_getattr_np(libc::pthread_self(), attr.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `pthread_getattr_np` returned 0, so `attr` is initialized.
    let mut attr = unsafe { attr.assume_init() };
    let mut addr: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut size: usize = 0;
    let mut guard: usize = 0;
    // SAFETY: `attr` is an initialized `pthread_attr_t` destroyed unconditionally below.
    let rc = unsafe {
        let rc = libc::pthread_attr_getstack(&raw const attr, &raw mut addr, &raw mut size);
        let _ = libc::pthread_attr_getguardsize(&raw const attr, &raw mut guard);
        libc::pthread_attr_destroy(&raw mut attr);
        rc
    };
    if rc != 0 || addr.is_null() || size == 0 {
        return None;
    }
    let raw_low = addr.addr();
    let high = raw_low.checked_add(size)?;
    // On musl and older glibc, `addr` can include the guard area below usable stack.
    let low = if guard < size / 4 {
        raw_low.saturating_add(guard)
    } else {
        raw_low
    };
    // When `ulimit -s unlimited` is active on Linux, `pthread_getattr_np` on the
    // main thread reports only the currently mapped VMA (often 132 KiB) even though
    // the kernel grows the main thread stack on demand.
    let wanted = MAX_JS_STACK_SIZE + JS_STACK_SAFETY_MARGIN;
    if sp.saturating_sub(low) < wanted {
        let mut rlim = std::mem::MaybeUninit::<libc::rlimit>::zeroed();
        // SAFETY: `getrlimit` initializes `rlim`; `gettid`/`getpid` are thread-safe syscalls.
        let main_unlimited = unsafe {
            let is_main = libc::syscall(libc::SYS_gettid) == libc::c_long::from(libc::getpid());
            is_main
                && libc::getrlimit(libc::RLIMIT_STACK, rlim.as_mut_ptr()) == 0
                && rlim.assume_init().rlim_cur == libc::RLIM_INFINITY
        };
        if main_unlimited {
            return Some((sp.saturating_sub(wanted), high.max(sp)));
        }
    }
    Some((low, high))
}

#[cfg(target_os = "macos")]
fn current_thread_stack_bounds(_sp: usize) -> Option<(usize, usize)> {
    unsafe extern "C" {
        fn pthread_get_stackaddr_np(thread: libc::pthread_t) -> *mut std::ffi::c_void;
        fn pthread_get_stacksize_np(thread: libc::pthread_t) -> usize;
    }

    // SAFETY: `pthread_self` returns the current thread; the Apple `_np` functions
    // return the top (`high`) address and usable byte size of that thread's stack.
    let (high, size) = unsafe {
        let thread = libc::pthread_self();
        (
            pthread_get_stackaddr_np(thread).addr(),
            pthread_get_stacksize_np(thread),
        )
    };
    let low = high.checked_sub(size)?;
    Some((low, high))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn current_thread_stack_bounds(_sp: usize) -> Option<(usize, usize)> {
    None
}

#[inline(never)]
fn configure_stack_size(rt_ptr: *mut qjs::JSRuntime) {
    let anchor: usize = 0;
    let sp = (&raw const anchor).addr();
    let Some((low, high)) = current_thread_stack_bounds(sp) else {
        return;
    };
    let Some(limit) = compute_max_stack_size(sp, low, high) else {
        return;
    };
    let Ok(limit) = qjs::size_t::try_from(limit) else {
        return;
    };
    // SAFETY: `rt_ptr` is the live runtime whose lock is held by the caller;
    // updating `stack_top` here anchors `stack_limit = stack_top - limit` to
    // this stack frame so at least `JS_STACK_SAFETY_MARGIN` bytes stay
    // reserved above `low`.
    unsafe {
        qjs::JS_UpdateStackTop(rt_ptr);
        qjs::JS_SetMaxStackSize(rt_ptr, limit);
    }
}

fn install_rejection_tracker(
    runtime: &Runtime,
    tracked: Rc<RefCell<RejectionState>>,
    pending: Rc<RefCell<PendingRejections>>,
    bridge: Rc<RefCell<BridgeHelpers>>,
) {
    runtime.set_host_promise_rejection_tracker(Some(Box::new(
        move |ctx, promise, reason, is_handled| {
            let key = promise_key(&promise);
            if is_handled {
                let was_unhandled = tracked.borrow_mut().mark_handled(key);
                if was_unhandled {
                    let removed = pending.borrow_mut().remove(key);
                    // A rejection handled before the end of the current turn was
                    // never reported as unhandled, so it does not emit a
                    // `rejectionHandled` event.
                    if !removed {
                        notify_handled_rejection(&ctx, &bridge, promise);
                    }
                }
            } else {
                let exception = exception_details_unformatted(&reason);
                tracked.borrow_mut().record_unhandled(key, exception, None);
                let mut entries = pending.borrow_mut();
                if !entries.contains_key(key) {
                    entries.insert(
                        key,
                        Persistent::save(&ctx, promise),
                        Persistent::save(&ctx, reason),
                    );
                }
            }
        },
    )));
}

#[cfg(test)]
mod next_tick_tests {
    use std::time::Duration;

    use crate::{CoreError, LoopExit, OpValue, RuntimeCore, Turn};

    use super::RQuickJsError;

    fn eval_text(core: &mut RuntimeCore, source: &str) -> String {
        match core.evaluate(source).expect("eval string") {
            OpValue::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        }
    }

    async fn run_idle(core: &mut RuntimeCore) -> LoopExit {
        tokio::time::timeout(Duration::from_secs(5), core.run_until_idle())
            .await
            .expect("event loop timed out")
            .expect("event loop failed")
    }

    #[tokio::test]
    async fn next_tick_preserves_microtask_checkpoint_atomicity() {
        let mut core = RuntimeCore::new().expect("start runtime");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const queue = [];
              let scheduled = false;
              const drain = () => {
                try {
                  while (queue.length > 0) {
                    const fn = queue.shift();
                    fn();
                  }
                } finally {
                  if (queue.length > 0) core.scheduleNextTick();
                  else scheduled = false;
                }
              };
              core.setNextTickCallback(drain);
              globalThis.tick = (fn) => {
                queue.push(fn);
                if (!scheduled) {
                  scheduled = true;
                  core.scheduleNextTick();
                }
              };

              globalThis.order = [];
              Promise.resolve().then(() => {
                order.push("p1");
                tick(() => {
                  order.push("nt-from-p1");
                  tick(() => order.push("nt-from-p1-nested"));
                });
                Promise.resolve().then(() => order.push("p1-chained"));
              });
              queueMicrotask(() => order.push("qm1"));
              tick(() => {
                order.push("nt0");
                tick(() => order.push("nt0-nested"));
              });

              setTimeout(() => {
                Promise.resolve().then(() => order.push("timer-p"));
                queueMicrotask(() => order.push("timer-qm"));
                tick(() => order.push("timer-nt"));
              }, 1);

              setImmediate(() => {
                Promise.resolve().then(() => order.push("imm-p"));
                queueMicrotask(() => order.push("imm-qm"));
                tick(() => order.push("imm-nt"));
              });
            })();
            0;
            "#,
        )
        .expect("setup ordering");

        assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
        assert_eq!(
            eval_text(&mut core, "order.join(',')"),
            "nt0,nt0-nested,p1,qm1,p1-chained,nt-from-p1,nt-from-p1-nested,imm-nt,imm-p,imm-qm,timer-nt,timer-p,timer-qm"
        );
    }

    #[tokio::test]
    async fn next_tick_alone_drives_turn_and_defers_pending_rejections() {
        let mut core = RuntimeCore::new().expect("start runtime");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const queue = [];
              core.setNextTickCallback(() => {
                while (queue.length > 0) queue.shift()();
              });
              globalThis.ran = false;
              const rejected = Promise.reject(new Error("handled-in-tick"));
              queue.push(() => {
                globalThis.ran = true;
                rejected.catch(() => {});
              });
              core.scheduleNextTick();
            })();
            0;
            "#,
        )
        .expect("setup deferred rejection");

        let turn = tokio::time::timeout(Duration::from_secs(5), core.turn())
            .await
            .expect("turn timed out")
            .expect("turn failed");
        assert_eq!(turn, Turn::Work);
        assert_eq!(
            core.evaluate("globalThis.ran").expect("check ran"),
            OpValue::Bool(true)
        );
        assert_eq!(
            core.unhandled_rejections().expect("rejections snapshot"),
            Vec::new()
        );
    }

    #[tokio::test]
    async fn next_tick_exception_drains_remaining_ticks_before_microtasks() {
        let mut core = RuntimeCore::new().expect("start runtime");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const queue = [];
              let scheduled = false;
              globalThis.seen = [];
              core.setReportExceptionCallback((error) => {
                seen.push(`reported:${error.message}`);
              });
              core.setNextTickCallback(() => {
                try {
                  while (queue.length > 0) queue.shift()();
                } finally {
                  if (queue.length > 0) core.scheduleNextTick();
                  else scheduled = false;
                }
              });
              const tick = (fn) => {
                queue.push(fn);
                if (!scheduled) {
                  scheduled = true;
                  core.scheduleNextTick();
                }
              };
              Promise.resolve().then(() => seen.push("promise"));
              tick(() => {
                seen.push("t1");
                throw new Error("boom");
              });
              tick(() => seen.push("t2"));
            })();
            0;
            "#,
        )
        .expect("setup throwing tick");

        assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
        assert_eq!(
            eval_text(&mut core, "seen.join(',')"),
            "t1,reported:boom,t2,promise"
        );
    }

    #[tokio::test]
    async fn next_tick_unreported_exception_propagates_and_clears_gracefully() {
        let mut core = RuntimeCore::new().expect("start runtime");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const queue = [];
              globalThis.afterThrow = false;
              core.setNextTickCallback(() => {
                try {
                  while (queue.length > 0) queue.shift()();
                } finally {
                  if (queue.length > 0) core.scheduleNextTick();
                }
              });
              queue.push(() => { throw new RangeError("tick fatal"); });
              queue.push(() => { globalThis.afterThrow = true; });
              core.scheduleNextTick();
            })();
            0;
            "#,
        )
        .expect("setup fatal tick");

        match core.run_until_idle().await.unwrap_err() {
            CoreError::Backend(RQuickJsError::JsException(exception)) => {
                assert_eq!(exception.name, "RangeError");
                assert_eq!(exception.message, "tick fatal");
            }
            other => panic!("expected JsException, got {other:?}"),
        }
        assert_eq!(
            core.evaluate("globalThis.afterThrow").expect("check flag"),
            OpValue::Bool(false)
        );
        // Continuing to drain executes the remaining queued tick.
        assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
        assert_eq!(
            core.evaluate("globalThis.afterThrow").expect("check flag"),
            OpValue::Bool(true)
        );

        // Clearing callback and validating non-function rejection.
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              let threw = false;
              try { core.setNextTickCallback("bad"); } catch (e) { threw = e instanceof TypeError; }
              if (!threw) throw new Error("expected TypeError");
              core.setNextTickCallback(null);
              core.scheduleNextTick();
            })();
            0;
            "#,
        )
        .expect("clear and validate");
        assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    }

    #[tokio::test]
    async fn next_tick_interleaves_with_vm_realm_microtasks() {
        let mut core = RuntimeCore::new().expect("start runtime");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const queue = [];
              let scheduled = false;
              core.setNextTickCallback(() => {
                try {
                  while (queue.length > 0) queue.shift()();
                } finally {
                  if (queue.length > 0) core.scheduleNextTick();
                  else scheduled = false;
                }
              });
              globalThis.events = [];
              const [realmId, realmGlobal] = core.realmCreate(true);
              realmGlobal.pushEvent = (label) => globalThis.events.push(label);
              realmGlobal.scheduleTick = (label) => {
                queue.push(() => globalThis.events.push(label));
                if (!scheduled) {
                  scheduled = true;
                  core.scheduleNextTick();
                }
              };
              const [threw] = core.realmRun(
                realmId,
                `
                  Promise.resolve().then(() => {
                    pushEvent("realm-p1");
                    scheduleTick("realm-nt");
                  });
                  Promise.resolve().then(() => pushEvent("realm-p2"));
                `,
                "realm-test.js",
                0,
                0,
                0,
              );
              if (threw) throw new Error("realm eval threw");
            })();
            0;
            "#,
        )
        .expect("setup realm microtasks");

        assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
        assert_eq!(
            eval_text(&mut core, "events.join(',')"),
            "realm-p1,realm-p2,realm-nt"
        );
    }

    #[test]
    fn computes_js_stack_limit_within_thread_bounds() {
        const MIB: usize = 1024 * 1024;
        const KIB: usize = 1024;
        let low = 0x0010_0000_usize;

        // 8 MiB main thread caps at 7 MiB, leaving ~960 KiB reserve.
        assert_eq!(
            super::compute_max_stack_size(low + 8 * MIB - 64 * KIB, low, low + 8 * MIB),
            Some(7 * MIB)
        );
        // 2 MiB worker / cargo-test thread keeps 512 KiB reserve (~1.44 MiB JS stack).
        assert_eq!(
            super::compute_max_stack_size(low + 2 * MIB - 64 * KIB, low, low + 2 * MIB),
            Some(2 * MIB - 64 * KIB - 512 * KIB)
        );
        // Small stacks reserve half of available space instead of underflowing.
        assert_eq!(
            super::compute_max_stack_size(low + 512 * KIB, low, low + 512 * KIB),
            Some(256 * KIB)
        );
        // Invalid or out-of-range stack pointers fall back to QuickJS's default.
        assert_eq!(super::compute_max_stack_size(low, low, low + MIB), None);
        assert_eq!(
            super::compute_max_stack_size(low + MIB + 1, low, low + MIB),
            None
        );
    }

    #[tokio::test]
    async fn next_tick_matches_node_microtask_checkpoint_ordering() {
        let mut core = RuntimeCore::new().expect("start runtime");
        core.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const queue = [];
              let scheduled = false;
              const nextTick = (fn) => {
                queue.push(fn);
                if (!scheduled) {
                  scheduled = true;
                  core.scheduleNextTick();
                }
              };
              core.setNextTickCallback(() => {
                try {
                  while (queue.length > 0) queue.shift()();
                } finally {
                  if (queue.length > 0) core.scheduleNextTick();
                  else scheduled = false;
                }
              });

              globalThis.order = [];
              setTimeout(() => globalThis.order.push("timeout0"), 0);
              setImmediate(() => globalThis.order.push("immediate"));
              Promise.resolve().then(() => {
                globalThis.order.push("promise1");
                nextTick(() => globalThis.order.push("nextTick-in-promise"));
              });
              queueMicrotask(() => globalThis.order.push("microtask"));
              Promise.resolve().then(() => globalThis.order.push("promise2"));
              nextTick(() => globalThis.order.push("nextTick1"));
              nextTick(() => globalThis.order.push("nextTick2"));
            })();
            0;
            "#,
        )
        .expect("schedule ordering repro");

        assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
        let order = eval_text(&mut core, "order.join(',')");
        // Top-level `setTimeout(..., 0)` (1 ms clamp) vs `setImmediate` depends on
        // whether >= 1 ms elapsed before the loop enters the timer phase, matching
        // Node.js; the microtask/nextTick checkpoint prefix is strictly ordered.
        assert!(
            matches!(
                order.as_str(),
                "nextTick1,nextTick2,promise1,microtask,promise2,nextTick-in-promise,immediate,timeout0"
                    | "nextTick1,nextTick2,promise1,microtask,promise2,nextTick-in-promise,timeout0,immediate"
            ),
            "unexpected ordering: {order}"
        );
    }

    #[test]
    fn cross_platform_stack_depth_exceeds_default_without_overflow_ub() {
        const RECURSE_JS: &str = r"
            let depth = 0;
            function recurse() {
              depth++;
              return recurse();
            }
            try {
              recurse();
            } catch (error) {
              JSON.stringify([depth, error.name]);
            }
        ";

        fn parse_result(json: &str) -> (i64, String) {
            let (depth_str, rest) = json
                .trim_start_matches('[')
                .trim_end_matches(']')
                .split_once(',')
                .expect("two-element JSON array");
            let depth = depth_str.parse::<i64>().expect("numeric depth");
            let name = rest.trim_matches('"').to_owned();
            (depth, name)
        }

        fn measure_on_thread(stack_bytes: usize, use_default_limit: bool) -> (i64, String) {
            std::thread::Builder::new()
                .stack_size(stack_bytes)
                .spawn(move || {
                    let json = if use_default_limit {
                        let rt = rquickjs::Runtime::new().expect("start default runtime");
                        let ctx = rquickjs::Context::full(&rt).expect("create default context");
                        ctx.with(|ctx| {
                            ctx.eval::<String, _>(RECURSE_JS)
                                .expect("default stack overflow caught cleanly in JS")
                        })
                    } else {
                        let mut core = RuntimeCore::new().expect("start runtime");
                        let result = core
                            .evaluate(RECURSE_JS)
                            .expect("stack overflow caught cleanly in JS");
                        let OpValue::Text(json) = result else {
                            panic!("expected JSON text, got {result:?}");
                        };
                        json
                    };
                    parse_result(&json)
                })
                .expect("spawn stack test thread")
                .join()
                .expect("stack test thread must not abort with stack overflow")
        }

        // Measure the smaller stack first so glibc's pthread stack cache cannot
        // hand it a previously freed 8 MiB stack.
        let (depth_2m, err_2m) = measure_on_thread(2 * 1024 * 1024, false);
        assert_eq!(err_2m, "RangeError");

        // Measure QuickJS's unmodified 1 MiB default on an 8 MiB thread so the
        // relative assertions below hold regardless of compiler frame size
        // (MSVC `/Od` debug builds emit ~15 KiB `JS_CallInternal` frames).
        let (depth_default, err_default) = measure_on_thread(8 * 1024 * 1024, true);
        assert_eq!(err_default, "RangeError");

        let (depth_8m, err_8m) = measure_on_thread(8 * 1024 * 1024, false);
        assert_eq!(err_8m, "RangeError");
        assert!(
            depth_default > 0 && depth_8m >= depth_default * 4,
            "expected 6 MiB JS stack limit to multiply recursion depth over QuickJS's 1 MiB \
             default, got {depth_8m} vs default {depth_default}"
        );
        assert!(
            depth_2m > 0 && depth_8m >= depth_2m * 2,
            "expected safe bounded recursion on 2 MiB stack, got {depth_2m} (vs {depth_8m} on 8 MiB)"
        );
        // Unoptimized debug builds (MSVC `/Od` ~15 KiB frames, Apple Clang `-O0`
        // ~9 KiB frames) inflate `JS_CallInternal` stack frames far beyond
        // optimized builds; the relative assertions above verify the 6 MiB limit
        // across every compiler, while release builds assert the absolute floor.
        #[cfg(not(debug_assertions))]
        {
            assert!(
                depth_8m >= 8_000,
                "expected deep JS recursion on 8 MiB stack, got only {depth_8m} frames"
            );
            assert!(
                depth_2m >= 1_500,
                "expected safe bounded recursion on 2 MiB stack, got {depth_2m} (vs {depth_8m} on 8 MiB)"
            );
        }
    }

    #[tokio::test]
    async fn is_module_pending_tracks_unsettled_and_settled_tla() {
        let mut core = RuntimeCore::new().expect("start runtime");
        core.register_module("test:unsettled", "await new Promise(() => {});")
            .expect("register unsettled module");
        core.register_module("test:settled", "await Promise.resolve(42);")
            .expect("register settled module");

        core.evaluate_module("test:unsettled")
            .expect("start unsettled module");
        core.evaluate_module("test:settled")
            .expect("start settled module");
        assert_eq!(run_idle(&mut core).await, LoopExit::Idle);

        assert_eq!(
            core.evaluate("__engineCore.isModulePending('test:unsettled')")
                .expect("check unsettled"),
            OpValue::Bool(true)
        );
        assert_eq!(
            core.evaluate("__engineCore.isModulePending('test:settled')")
                .expect("check settled"),
            OpValue::Bool(false)
        );
        assert_eq!(
            core.evaluate("__engineCore.isModulePending('test:unknown')")
                .expect("check unknown"),
            OpValue::Bool(false)
        );
    }
}
