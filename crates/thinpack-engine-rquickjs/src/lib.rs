//! Native `rquickjs` backend for the engine-agnostic `thinpack-engine` core seam.
//!
//! The crate implements [`EngineBackend`] over a single `rquickjs` runtime/context:
//! atomic hidden `__thinpack.ops` installation, promise stubs keyed by core-allocated
//! [`PromiseId`]s with hidden cancel/ref/unref lifecycle helpers, job draining,
//! structured exception reporting, and the shared JavaScript-visible composition contract
//! (no public `Deno` global). It runs the `thinpack-engine-contract` suite in its tests.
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
//!   Values are copied across; [`OpValue::MutableBytes`] is converted to a copied
//!   `Uint8Array` if an op returns it.
//! - Ops marked with a mutable-buffer mask accept any `ArrayBuffer` view
//!   (`Uint8Array`, typed arrays, `DataView`) for those argument positions, copy the
//!   view into an ephemeral [`OpValue::MutableBytes`] cell, and after the synchronous
//!   call copy the mutated bytes back into the original view's `byteOffset..byteLength`
//!   range (even when the handler returned an error). Non-view arguments and detached
//!   views throw `TypeError`; length changes during the handler throw an `Error` before
//!   any out-of-bounds write.
//! - Script, op and job exceptions surface as [`RQuickJsError::JsException`] carrying
//!   [`ExceptionInfo`] (name, message, stack, and structured own properties captured via
//!   `Symbol.for("errorAdditionalPropertyKeys")` plus a fallback `code` property);
//!   later-handled promise rejections are removed from
//!   [`EngineBackend::unhandled_rejections`] snapshots.
//! - Errors built from [`OpError`] assign additional string properties as own properties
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
//!   `Evaluated`/`Rejected(ExceptionInfo)` from observed evaluation promises.
//! - Host module loading: [`EngineBackend::set_module_loader`] installs a synchronous
//!   [`thinpack_engine::ModuleLoader`] consulted only for specifiers absent from the
//!   registered source store (registered sources always win). Resolution normalizes
//!   registered specifiers first, then calls the loader with raw `(specifier, referrer)`
//!   and stores an optional `ResolvedModule::source` once for the following load; loading
//!   calls `loader.load` only when no source was registered or preloaded. The loader can
//!   call same-realm JavaScript helpers synchronously through
//!   [`thinpack_engine::ModuleHost::call_global`]; re-entrant resolution or loading from
//!   inside that call fails cleanly with a `ModuleError` instead of panicking. Loader
//!   failures become thrown JS exceptions preserving name, message, `code`, `stack` and
//!   additional string properties (such as `url`), and evaluation status becomes
//!   `Rejected(ExceptionInfo)` with those details.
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
//!   rejection handled and removes it from [`EngineBackend::unhandled_rejections`].
//!   `setReportExceptionCallback` receives callback exceptions from timers, immediates and
//!   `queueMicrotask` (when unset, those exceptions propagate to the host as before).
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

#![deny(missing_docs)]

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::CString;
use std::fmt;
use std::rc::Rc;
use std::sync::LazyLock;
use std::time::Instant;

use rquickjs::{Ctx, Function, Object, Persistent, Runtime, Value, qjs};
use thinpack_engine::{
    EngineBackend, ExceptionInfo, ExtensionFileSource, HostCallbacks, InstalledOp, ModuleLoader,
    ModuleStatus, OpDispatcher, OpError, OpValue, PromiseId,
};

mod convert;
mod core;
mod error;
mod host;
mod modules;
mod napi;
mod ops;
mod sab;
mod secure_fs;
mod structured_clone;
#[cfg(test)]
mod tests;
mod timers;
mod wasm;

pub use crate::core::set_bytecode_cache_dir;
pub use crate::error::RQuickJsError;

/// Registers embedded WAMR shared-library bytes for `WebAssembly`.
pub fn install_wasm_library(bytes: Vec<u8>) {
    thinpack_wasm::install_embedded_library(bytes);
}

/// Registers a host path to a WAMR shared library for `WebAssembly`.
pub fn install_wasm_library_path(path: std::path::PathBuf) {
    thinpack_wasm::install_library_path(path);
}

use crate::convert::{engine_helpers, js_value_to_op_value, map_conversion_error};
use crate::error::{
    PendingRejection, RejectionState, exception_details, flush_pending_rejections,
    flush_pending_rejections_when_idle, map_engine_error, promise_key,
};
use crate::modules::{
    ModuleStore, RegisteredModules, evaluate_module_in_ctx, install_module_hooks,
    precompile_module_in_ctx,
};
use crate::ops::{
    commit_op_functions, install_promise_bridge, prepare_op_functions, reject_promise_in_ctx,
    resolve_promise_in_ctx,
};
use crate::timers::{TimerStore, fire_timer, install_timer_bridge};

const BOOTSTRAP: ExtensionFileSource = ExtensionFileSource::new_compressed(
    "thinpack:engine/bootstrap",
    thinpack_js::js_script!("bootstrap.js"),
);

fn bootstrap_source() -> &'static str {
    static SOURCE: LazyLock<Cow<'static, str>> = LazyLock::new(|| {
        BOOTSTRAP
            .load()
            .expect("embedded engine bootstrap source is valid")
    });
    &SOURCE
}

#[derive(Default)]
pub(crate) struct BridgeHelpers {
    resolve_promise: Option<Persistent<Function<'static>>>,
    reject_promise: Option<Persistent<Function<'static>>>,
    invoke_timer: Option<Persistent<Function<'static>>>,
    make_error: Option<Persistent<Function<'static>>>,
    big_int_from_string: Option<Persistent<Function<'static>>>,
    notify_unhandled_rejection: Option<Persistent<Function<'static>>>,
    notify_handled_rejection: Option<Persistent<Function<'static>>>,
}

impl BridgeHelpers {
    fn load<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Self> {
        let helpers: Object<'js> = engine_helpers(ctx)?;
        let save_fn = |name: &str| -> rquickjs::Result<Persistent<Function<'static>>> {
            let func: Function<'js> = helpers.get(name)?;
            Ok(Persistent::save(ctx, func))
        };
        Ok(Self {
            resolve_promise: Some(save_fn("resolvePromise")?),
            reject_promise: Some(save_fn("rejectPromise")?),
            invoke_timer: Some(save_fn("invokeTimer")?),
            make_error: Some(save_fn("makeError")?),
            big_int_from_string: Some(save_fn("bigIntFromString")?),
            notify_unhandled_rejection: Some(save_fn("notifyUnhandledRejection")?),
            notify_handled_rejection: Some(save_fn("notifyHandledRejection")?),
        })
    }

    fn clear(&mut self) {
        self.resolve_promise = None;
        self.reject_promise = None;
        self.invoke_timer = None;
        self.make_error = None;
        self.big_int_from_string = None;
        self.notify_unhandled_rejection = None;
        self.notify_handled_rejection = None;
    }

    pub(crate) fn resolve_promise<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
        self.resolve_promise
            .as_ref()
            .expect("resolvePromise helper is installed")
            .clone()
            .restore(ctx)
    }

    pub(crate) fn reject_promise<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
        self.reject_promise
            .as_ref()
            .expect("rejectPromise helper is installed")
            .clone()
            .restore(ctx)
    }

    pub(crate) fn invoke_timer<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
        self.invoke_timer
            .as_ref()
            .expect("invokeTimer helper is installed")
            .clone()
            .restore(ctx)
    }

    pub(crate) fn make_error<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
        self.make_error
            .as_ref()
            .expect("makeError helper is installed")
            .clone()
            .restore(ctx)
    }

    pub(crate) fn big_int_from_string<'js>(
        &self,
        ctx: &Ctx<'js>,
    ) -> rquickjs::Result<Function<'js>> {
        self.big_int_from_string
            .as_ref()
            .expect("bigIntFromString helper is installed")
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

/// Engine state owned by [`thinpack_engine::RuntimeCore`].
pub struct RQuickJsRuntime {
    pub(crate) runtime: Runtime,
    pub(crate) context: rquickjs::Context,
    pub(crate) unhandled_rejections: Rc<RefCell<RejectionState>>,
    pub(crate) pending_rejections: Rc<RefCell<VecDeque<PendingRejection>>>,
    registered: RegisteredModules,
    /// Owns the `RegisteredModules` value pointed to by the runtime's dynamic
    /// import hook opaque pointer.
    _dynamic_import_state: Box<RegisteredModules>,
    pub(crate) timers: Rc<RefCell<TimerStore>>,
    dispatcher: Rc<RefCell<Option<OpDispatcher>>>,
    callbacks: Rc<RefCell<host::CallbackTable>>,
    host: Rc<host::RQuickJsHost>,
    realms: Rc<RefCell<core::RealmTable>>,
    promise_hooks: Rc<RefCell<core::PromiseHooksState>>,
    wasm: Rc<RefCell<wasm::WasmState>>,
    napi: Rc<RefCell<napi::NativeAddonState>>,
    pub(crate) bridge: Rc<RefCell<BridgeHelpers>>,
}

impl Drop for RQuickJsRuntime {
    fn drop(&mut self) {
        self.bridge.borrow_mut().clear();
        self.pending_rejections.borrow_mut().clear();
        self.callbacks.borrow_mut().clear();
        self.registered.clear_compile_import_callbacks();
        if let Ok(mut wasm) = self.wasm.try_borrow_mut() {
            wasm.clear();
        }
        if let Ok(mut hooks) = self.promise_hooks.try_borrow_mut() {
            hooks.clear();
        }
        if let Ok(mut realms) = self.realms.try_borrow_mut() {
            realms.clear();
        }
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

/// Native `rquickjs` implementation of [`EngineBackend`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RQuickJsBackend {
    #[cfg(test)]
    fail_install_after: Option<usize>,
}

impl RQuickJsBackend {
    /// Creates a new native `rquickjs` backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl EngineBackend for RQuickJsBackend {
    type Runtime = RQuickJsRuntime;
    type Error = RQuickJsError;

    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error> {
        let runtime = Runtime::new().map_err(RQuickJsError::Engine)?;
        let unhandled_rejections = Rc::new(RefCell::new(RejectionState::default()));
        let pending_rejections: Rc<RefCell<VecDeque<PendingRejection>>> =
            Rc::new(RefCell::new(VecDeque::new()));
        let bridge = Rc::new(RefCell::new(BridgeHelpers::default()));
        install_rejection_tracker(
            &runtime,
            Rc::clone(&unhandled_rejections),
            Rc::clone(&pending_rejections),
            Rc::clone(&bridge),
        );
        let modules = Rc::new(RefCell::new(ModuleStore::default()));
        let module_loader = Rc::new(RefCell::new(None));
        let timers = Rc::new(RefCell::new(TimerStore::default()));
        let dispatcher = Rc::new(RefCell::new(None));
        let callbacks = Rc::new(RefCell::new(host::CallbackTable::default()));
        let host_handle = Rc::new(host::RQuickJsHost::new(Rc::clone(&callbacks)));
        let realms = Rc::new(RefCell::new(core::RealmTable::default()));
        let promise_hooks = Rc::new(RefCell::new(core::PromiseHooksState::default()));
        let wasm_state = Rc::new(RefCell::new(wasm::WasmState::default()));
        let napi_state = Rc::new(RefCell::new(napi::NativeAddonState::default()));
        let registered = RegisteredModules {
            modules: Rc::clone(&modules),
            loader: Rc::clone(&module_loader),
            in_host_call: Rc::new(Cell::new(false)),
            compile_callbacks: Rc::new(RefCell::new(rustc_hash::FxHashMap::default())),
        };
        runtime.set_loader(registered.clone(), registered.clone());
        let promise_hooks_active = Rc::new(Cell::new(false));
        core::install_promise_hook(
            &runtime,
            Rc::clone(&modules),
            Rc::clone(&promise_hooks),
            Rc::clone(&promise_hooks_active),
        );
        let context = rquickjs::Context::full(&runtime).map_err(RQuickJsError::Engine)?;
        let dynamic_import_state = Box::new(registered.clone());
        let dynamic_import_opaque = (&raw const *dynamic_import_state)
            .cast_mut()
            .cast::<std::ffi::c_void>();
        let loaded_bridge = context.with(|ctx| {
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
                sab::install_shared_array_buffer_hooks(&ctx);
                ctx.eval::<(), _>(bootstrap_source())?;
                install_promise_bridge(&ctx, &dispatcher)?;
                install_module_hooks(&ctx, &modules)?;
                install_timer_bridge(&ctx, &timers)?;
                core::install_core_facade(
                    &ctx,
                    &registered,
                    &callbacks,
                    &realms,
                    &runtime,
                    &promise_hooks,
                    &promise_hooks_active,
                    &wasm_state,
                    &napi_state,
                )?;
                BridgeHelpers::load(&ctx)
            };
            install().map_err(|error| map_engine_error(&ctx, error))
        })?;
        *bridge.borrow_mut() = loaded_bridge;
        Ok(RQuickJsRuntime {
            runtime,
            context,
            unhandled_rejections,
            pending_rejections,
            registered,
            timers,
            dispatcher,
            callbacks,
            host: host_handle,
            realms,
            promise_hooks,
            wasm: wasm_state,
            napi: napi_state,
            bridge,
            _dynamic_import_state: dynamic_import_state,
        })
    }

    fn host(&self, runtime: &Self::Runtime) -> Option<Rc<dyn HostCallbacks>> {
        let host: Rc<host::RQuickJsHost> = Rc::clone(&runtime.host);
        let host: Rc<dyn HostCallbacks> = host;
        Some(host)
    }

    fn install_ops(
        &mut self,
        runtime: &mut Self::Runtime,
        bindings: &[InstalledOp],
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            let prepared = prepare_op_functions(&ctx, bindings)
                .map_err(|error| map_engine_error(&ctx, error))?;
            #[cfg(test)]
            if let Some(index) = self.fail_install_after
                && index < prepared.len()
            {
                self.fail_install_after = None;
                return Err(RQuickJsError::InstallFailure(index));
            }
            commit_op_functions(&ctx, prepared).map_err(|error| map_engine_error(&ctx, error))
        })?;
        if let Some(binding) = bindings.first() {
            *runtime.dispatcher.borrow_mut() = Some(binding.dispatcher().clone());
        }
        Ok(())
    }

    fn eval_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<OpValue, Self::Error> {
        let value = runtime.context.with(|ctx| {
            let value = ctx
                .eval::<Value<'_>, _>(source)
                .map_err(|error| map_engine_error(&ctx, error))?;
            js_value_to_op_value(value).map_err(|error| map_conversion_error(&ctx, error))
        })?;
        flush_pending_rejections_when_idle(runtime)?;
        Ok(value)
    }

    fn execute_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            ctx.eval::<Value<'_>, _>(source)
                .map(|_| ())
                .map_err(|error| map_engine_error(&ctx, error))
        })?;
        flush_pending_rejections_when_idle(runtime)
    }

    fn eval_script_named(
        &mut self,
        runtime: &mut Self::Runtime,
        name: &str,
        source: &str,
    ) -> Result<OpValue, Self::Error> {
        let value = runtime.context.with(|ctx| {
            let value = eval_script_with_name(&ctx, name, source)
                .map_err(|error| map_engine_error(&ctx, error))?;
            js_value_to_op_value(value).map_err(|error| map_conversion_error(&ctx, error))
        })?;
        flush_pending_rejections_when_idle(runtime)?;
        Ok(value)
    }

    fn execute_script_named(
        &mut self,
        runtime: &mut Self::Runtime,
        name: &str,
        source: &str,
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            eval_script_with_name(&ctx, name, source)
                .map(|_| ())
                .map_err(|error| map_engine_error(&ctx, error))
        })?;
        flush_pending_rejections_when_idle(runtime)
    }

    fn precompile_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<(), Self::Error> {
        let registered = runtime.registered.clone();
        runtime
            .context
            .with(|ctx| precompile_module_in_ctx(&ctx, &registered, specifier))
    }

    fn register_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
        source: &str,
    ) -> Result<(), Self::Error> {
        runtime
            .registered
            .modules
            .borrow_mut()
            .register_source(specifier, source);
        Ok(())
    }

    fn evaluate_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<(), Self::Error> {
        let registered = runtime.registered.clone();
        runtime
            .context
            .with(|ctx| evaluate_module_in_ctx(&ctx, &registered, specifier))
    }

    fn module_status(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<ModuleStatus, Self::Error> {
        Ok(runtime.registered.modules.borrow().status(specifier))
    }

    fn set_module_loader(
        &mut self,
        runtime: &mut Self::Runtime,
        loader: Rc<dyn ModuleLoader>,
    ) -> Result<(), Self::Error> {
        *runtime.registered.loader.borrow_mut() = Some(loader);
        Ok(())
    }

    fn set_main_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<(), Self::Error> {
        runtime
            .registered
            .modules
            .borrow_mut()
            .set_main_module(specifier);
        Ok(())
    }

    fn resolve_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        value: OpValue,
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            resolve_promise_in_ctx(&ctx, &runtime.bridge, promise, value)
                .map_err(|error| map_engine_error(&ctx, error))
        })
    }

    fn reject_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        error: OpError,
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            reject_promise_in_ctx(&ctx, &runtime.bridge, promise, &error)
                .map_err(|error| map_engine_error(&ctx, error))
        })
    }

    fn drain_jobs(&mut self, runtime: &mut Self::Runtime) -> Result<usize, Self::Error> {
        let had_jobs = runtime.runtime.is_job_pending();
        runtime.context.with(|ctx| match ctx.drain_jobs() {
            Ok(()) => Ok(usize::from(had_jobs)),
            Err(job_error) => {
                let value = job_error
                    .into_value(&ctx)
                    .map_err(|error| map_engine_error(&ctx, error))?;
                Err(RQuickJsError::JsException(exception_details(&value)))
            }
        })?;
        flush_pending_rejections(runtime)?;
        Ok(usize::from(had_jobs))
    }

    fn next_timer_deadline(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<Option<Instant>, Self::Error> {
        Ok(runtime.timers.borrow().next_deadline())
    }

    fn has_refed_timers_or_immediates(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<bool, Self::Error> {
        Ok(runtime.timers.borrow().has_refed())
    }

    fn run_due_timer(
        &mut self,
        runtime: &mut Self::Runtime,
        now: Instant,
    ) -> Result<bool, Self::Error> {
        let Some((id, repeating)) = runtime.timers.borrow_mut().take_due_timer(now) else {
            return Ok(false);
        };
        fire_timer(runtime, id, repeating)
    }

    fn run_immediate(&mut self, runtime: &mut Self::Runtime) -> Result<bool, Self::Error> {
        let Some(id) = runtime.timers.borrow_mut().take_immediate() else {
            return Ok(false);
        };
        fire_timer(runtime, id, false)
    }

    fn unhandled_rejections(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<Vec<ExceptionInfo>, Self::Error> {
        Ok(runtime.unhandled_rejections.borrow().snapshot())
    }
}

fn install_rejection_tracker(
    runtime: &Runtime,
    tracked: Rc<RefCell<RejectionState>>,
    pending: Rc<RefCell<VecDeque<PendingRejection>>>,
    bridge: Rc<RefCell<BridgeHelpers>>,
) {
    runtime.set_host_promise_rejection_tracker(Some(Box::new(
        move |ctx, promise, reason, is_handled| {
            let key = promise_key(&promise);
            if is_handled {
                let was_unhandled = tracked.borrow_mut().mark_handled(key);
                if was_unhandled {
                    let removed = {
                        let mut entries = pending.borrow_mut();
                        entries
                            .iter()
                            .position(|entry| entry.key == key)
                            .and_then(|index| entries.remove(index))
                    };
                    // A rejection handled before the end of the current turn was
                    // never reported as unhandled, so it does not emit a
                    // `rejectionHandled` event.
                    if removed.is_none() {
                        notify_handled_rejection(&ctx, &bridge, promise);
                    }
                }
            } else {
                let exception = exception_details(&reason);
                tracked.borrow_mut().record_unhandled(key, exception);
                let mut entries = pending.borrow_mut();
                if !entries.iter().any(|entry| entry.key == key) {
                    entries.push_back(PendingRejection {
                        key,
                        promise: Persistent::save(&ctx, promise),
                        reason: Persistent::save(&ctx, reason),
                    });
                }
            }
        },
    )));
}

fn eval_script_with_name<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    source: &str,
) -> rquickjs::Result<Value<'js>> {
    let filename = CString::new(name)?;
    let compiled = core::compile_script(ctx, &filename, name, source)?;
    core::eval_compiled_script(ctx, compiled)
}
