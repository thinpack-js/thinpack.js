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
//! - [`OpValue`] converts back to `undefined`, `null`, booleans, numbers, bigints parsed
//!   by JS `BigInt` (malformed strings surface as `SyntaxError`), strings, `Uint8Array`,
//!   `ArrayBuffer`, arrays, plain objects and JS errors preserving name/message and
//!   additional string properties. Values are copied across; [`OpValue::MutableBytes`]
//!   is converted to a copied `Uint8Array` if an op returns it.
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
//!   resolve/load/declare step without evaluation.
//! - Synchronous `require(esm)`: the hidden `__thinpack.core.requireEsm(specifier)`
//!   helper resolves, loads, declares and evaluates an ES module graph through the same
//!   `QuickJS` module cache as static/dynamic imports and returns the live module
//!   namespace object. While loading it notifies the host loader through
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
//!   evaluates an ES module through the installed host loader and returns its namespace
//!   object (see the synchronous `require(esm)` notes above).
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
//! - `loadExtScript(specifier)` evaluates and caches a registered module source as a
//!   classic script. Because the backend has no lazy extension-source registry it throws a
//!   clear unsupported error for unknown specifiers.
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
//! - Lazy extension sources (`Extension::lazy_loaded_js_files`) are not exposed to backends
//!   by `thinpack-engine` yet, so `loadExtScript` only covers registered module sources.

#![deny(missing_docs)]

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::ffi::{CString, c_char};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::mem::MaybeUninit;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use percent_encoding::percent_decode_str;
use url::Url;

mod core;
mod host;
mod napi;
mod sab;
mod structured_clone;
#[cfg(test)]
mod tests;
mod wasm;

use rquickjs::context::EvalOptions;
use rquickjs::function::Rest;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::object::Property;
use rquickjs::promise::PromiseState;
use rquickjs::{
    Array, ArrayBuffer, Coerced, Ctx, Exception, Filter, FromJs, Function, Module, Object, Promise,
    Runtime, String as JsString, Symbol, TypedArray, Value, qjs,
};
use thinpack_engine::{
    EngineBackend, EngineError, ExceptionInfo, ExtensionFileSource, HostCallbacks, InstalledOp,
    ModuleError, ModuleFormat, ModuleHost, ModuleLoader, ModuleSource, ModuleStatus, OpDispatcher,
    OpError, OpOutcome, OpValue, PromiseId,
};

const BOOTSTRAP: ExtensionFileSource = ExtensionFileSource::new_compressed(
    "thinpack:engine/bootstrap",
    thinpack_js::js_script!("bootstrap.js"),
);

fn bootstrap_source() -> &'static str {
    static SOURCE: OnceLock<String> = OnceLock::new();
    SOURCE.get_or_init(|| {
        BOOTSTRAP
            .load()
            .expect("embedded engine bootstrap source is valid")
    })
}

/// Backend failure surfaced through the core's backend error variant.
#[derive(Debug)]
pub enum RQuickJsError {
    /// An engine-level failure reported by `rquickjs`.
    Engine(rquickjs::Error),
    /// A JavaScript exception with engine-neutral structured details.
    JsException(ExceptionInfo),
    /// A JavaScript value that cannot cross the engine-neutral op boundary.
    UnsupportedValue(String),
    /// A module specifier that is not present in the registered module store.
    UnknownModule(String),
    /// Test-only injected op installation failure at the given batch index.
    #[cfg(test)]
    InstallFailure(usize),
}

impl fmt::Display for RQuickJsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine(error) => write!(f, "quickjs error: {error}"),
            Self::JsException(exception) => write!(f, "{exception}"),
            Self::UnsupportedValue(message) => write!(f, "unsupported JavaScript value: {message}"),
            Self::UnknownModule(specifier) => write!(f, "module `{specifier}` is not registered"),
            #[cfg(test)]
            Self::InstallFailure(index) => {
                write!(f, "injected op installation failure at index {index}")
            }
        }
    }
}

impl std::error::Error for RQuickJsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        if let Self::Engine(error) = self {
            Some(error)
        } else {
            None
        }
    }
}

impl EngineError for RQuickJsError {
    fn exception(&self) -> Option<&ExceptionInfo> {
        if let Self::JsException(exception) = self {
            Some(exception)
        } else {
            None
        }
    }
}

/// Currently unhandled promise rejections keyed by promise identity.
#[derive(Default)]
struct RejectionState {
    entries: Vec<(u64, ExceptionInfo)>,
}

impl RejectionState {
    fn record_unhandled(&mut self, key: u64, exception: ExceptionInfo) {
        if let Some((_, existing)) = self.entries.iter_mut().find(|(entry, _)| *entry == key) {
            *existing = exception;
        } else {
            self.entries.push((key, exception));
        }
    }

    fn mark_handled(&mut self, key: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|(entry, _)| *entry != key);
        self.entries.len() != before
    }

    fn snapshot(&self) -> Vec<ExceptionInfo> {
        self.entries
            .iter()
            .map(|(_, exception)| exception.clone())
            .collect()
    }
}

/// Registered and host-loaded module sources, evaluation status and `QuickJS`
/// declaration cache.
#[derive(Clone)]
struct Dependency {
    resolved: String,
    specifier: String,
}

#[derive(Default)]
pub(crate) struct ModuleStore {
    sources: HashMap<String, ModuleSource>,
    statuses: HashMap<String, ModuleStatus>,
    /// `QuickJS` module definitions compiled in this context, keyed by module name.
    declared: HashMap<String, NonNull<qjs::JSModuleDef>>,
    /// Static import edges recorded by the resolver for active-cycle detection and
    /// Node-style link diagnostics.
    dependencies: HashMap<String, Vec<Dependency>>,
    /// Graphs currently being linked/evaluated synchronously by this backend.
    eval_graphs: Vec<HashSet<String>>,
}

impl ModuleStore {
    fn register_source(&mut self, specifier: &str, source: &str) {
        self.sources
            .insert(specifier.to_owned(), ModuleSource::javascript(source));
        self.statuses
            .insert(specifier.to_owned(), ModuleStatus::Pending);
    }

    fn store_source_once(&mut self, specifier: &str, source: ModuleSource) {
        if self.sources.contains_key(specifier) {
            return;
        }
        self.sources.insert(specifier.to_owned(), source);
        self.statuses
            .entry(specifier.to_owned())
            .or_insert(ModuleStatus::Pending);
    }

    fn store_loaded_source(&mut self, specifier: &str, source: ModuleSource) {
        self.sources.insert(specifier.to_owned(), source);
        self.statuses
            .entry(specifier.to_owned())
            .or_insert(ModuleStatus::Pending);
    }

    fn forget_source(&mut self, specifier: &str) {
        self.sources.remove(specifier);
        self.statuses.remove(specifier);
        self.dependencies.remove(specifier);
    }

    pub(crate) fn source(&self, specifier: &str) -> Option<String> {
        self.sources
            .get(specifier)
            .map(|source| source.code.clone())
    }

    fn set_status(&mut self, specifier: &str, status: ModuleStatus) {
        self.statuses.insert(specifier.to_owned(), status);
    }

    fn record_dependency(&mut self, referrer: &str, resolved: &str, specifier: &str) {
        if referrer.is_empty() {
            return;
        }
        let Some(dependencies) = self.dependencies.get_mut(referrer) else {
            self.dependencies.insert(
                referrer.to_owned(),
                vec![Dependency {
                    resolved: resolved.to_owned(),
                    specifier: specifier.to_owned(),
                }],
            );
            return;
        };
        if let Some(existing) = dependencies
            .iter_mut()
            .find(|entry| entry.resolved == resolved)
        {
            specifier.clone_into(&mut existing.specifier);
        } else {
            dependencies.push(Dependency {
                resolved: resolved.to_owned(),
                specifier: specifier.to_owned(),
            });
        }
    }

    fn module_graph(&self, root: &str) -> HashSet<String> {
        let mut graph = HashSet::new();
        let mut pending = vec![root.to_owned()];
        while let Some(specifier) = pending.pop() {
            if !graph.insert(specifier.clone()) {
                continue;
            }
            if let Some(dependencies) = self.dependencies.get(&specifier) {
                pending.extend(
                    dependencies
                        .iter()
                        .map(|dependency| dependency.resolved.clone()),
                );
            }
        }
        graph
    }

    fn specifier_line(&self, importer: &str, specifier: &str) -> usize {
        let Some(source) = self.sources.get(importer) else {
            return 1;
        };
        let needle = specifier.trim_end_matches('\0');
        source
            .code
            .lines()
            .position(|line| !needle.is_empty() && line.contains(needle))
            .map_or(1, |line| line + 1)
    }

    fn normalize_link_error(&self, message: &str) -> Option<(String, String)> {
        let rest = message.strip_prefix("Could not find export '")?;
        let (export, rest) = rest.split_once("' in module '")?;
        let target = rest.strip_suffix('\'')?;
        let mut candidates = Vec::new();
        for (referrer, dependencies) in &self.dependencies {
            let Some(dependency) = dependencies
                .iter()
                .rev()
                .find(|dependency| dependency.resolved == target)
            else {
                continue;
            };
            let line = self.specifier_line(referrer, &dependency.specifier);
            let source = self
                .sources
                .get(referrer)
                .map_or("", |source| source.code.as_str());
            let line_mentions = source
                .lines()
                .nth(line.saturating_sub(1))
                .is_some_and(|text| contains_identifier(text, export));
            let mentions = contains_identifier(source, export);
            candidates.push((
                !line_mentions,
                !mentions,
                referrer.as_str(),
                dependency.specifier.as_str(),
                line,
            ));
        }
        candidates.sort_unstable();
        let (_, _, referrer, specifier, line) = candidates.into_iter().next()?;
        let message = format!(
            "The requested module '{specifier}' does not provide an export named '{export}'"
        );
        let stack = format!("    at {referrer}:{line}:1\n");
        Some((message, stack))
    }

    fn is_in_active_graph(&self, specifier: &str) -> bool {
        self.eval_graphs
            .iter()
            .any(|graph| graph.contains(specifier))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerKind {
    Timeout,
    Interval,
    Immediate,
}

struct TimerEntry {
    kind: TimerKind,
    delay: Duration,
    due: Option<Instant>,
    refed: bool,
}

/// Engine-side timer/immediate metadata shared with bootstrap bridge closures; callbacks
/// stay in the JS Map so no non-`'static` handles are retained. Borrows span only metadata
/// transitions, keeping callback re-entry into `clearTimeout`/`refresh` safe.
#[derive(Default)]
struct TimerStore {
    next_id: u32,
    timers: HashMap<u32, TimerEntry>,
    /// Deadlines ordered by `(due, id)` to keep lookup and expiry O(log N).
    due_order: BTreeSet<(Instant, u32)>,
    /// Number of active timer/immediate entries currently refed for loop liveness.
    refed_count: usize,
    /// FIFO immediate queue; cleared entries are skipped lazily in `take_immediate`.
    immediates: VecDeque<u32>,
}

impl TimerStore {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u32, refed: bool) -> u32 {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("timer id space exhausted");
        let (delay, due) = match kind {
            TimerKind::Timeout | TimerKind::Interval => {
                let delay = Duration::from_millis(u64::from(delay_ms));
                (delay, Some(Instant::now() + delay))
            }
            TimerKind::Immediate => (Duration::ZERO, None),
        };
        if let Some(due) = due {
            self.due_order.insert((due, id));
        }
        if refed {
            self.refed_count += 1;
        }
        self.timers.insert(
            id,
            TimerEntry {
                kind,
                delay,
                due,
                refed,
            },
        );
        if kind == TimerKind::Immediate {
            self.immediates.push_back(id);
        }
        id
    }

    fn clear(&mut self, id: u32) -> bool {
        let Some(entry) = self.timers.remove(&id) else {
            return false;
        };
        if let Some(due) = entry.due {
            self.due_order.remove(&(due, id));
        }
        if entry.refed {
            self.refed_count -= 1;
        }
        true
    }

    fn set_refed(&mut self, id: u32, refed: bool) -> bool {
        let Some(entry) = self.timers.get_mut(&id) else {
            return false;
        };
        if entry.refed != refed {
            entry.refed = refed;
            if refed {
                self.refed_count += 1;
            } else {
                self.refed_count -= 1;
            }
        }
        true
    }

    fn has_ref(&self, id: u32) -> bool {
        self.timers.get(&id).is_some_and(|entry| entry.refed)
    }

    fn refresh(&mut self, id: u32) -> bool {
        let Some(entry) = self.timers.get_mut(&id) else {
            return false;
        };
        if entry.kind == TimerKind::Immediate {
            return false;
        }
        let previous = entry.due.replace(Instant::now() + entry.delay);
        if let Some(previous) = previous {
            self.due_order.remove(&(previous, id));
        }
        let due = entry.due.expect("refreshed timer has a deadline");
        self.due_order.insert((due, id));
        true
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.due_order.first().map(|(due, _)| *due)
    }

    const fn has_refed(&self) -> bool {
        self.refed_count != 0
    }

    fn take_due_timer(&mut self, now: Instant) -> Option<(u32, bool)> {
        let &(due, id) = self.due_order.first()?;
        if due > now {
            return None;
        }
        self.due_order.remove(&(due, id));
        let kind = self.timers.get(&id)?.kind;
        if kind == TimerKind::Interval {
            let entry = self.timers.get_mut(&id)?;
            let next_due = Instant::now().max(now) + entry.delay;
            entry.due = Some(next_due);
            self.due_order.insert((next_due, id));
            Some((id, true))
        } else {
            let entry = self.timers.remove(&id)?;
            if entry.refed {
                self.refed_count -= 1;
            }
            Some((id, false))
        }
    }

    fn take_immediate(&mut self) -> Option<u32> {
        while let Some(id) = self.immediates.pop_front() {
            let Some(entry) = self.timers.remove(&id) else {
                continue;
            };
            if entry.kind == TimerKind::Immediate {
                if entry.refed {
                    self.refed_count -= 1;
                }
                return Some(id);
            }
            self.timers.insert(id, entry);
        }
        None
    }
}

/// Resolves and loads registered or host-loaded module sources into `QuickJS`.
#[derive(Clone)]
pub(crate) struct RegisteredModules {
    modules: Rc<RefCell<ModuleStore>>,
    loader: Rc<RefCell<Option<Rc<dyn ModuleLoader>>>>,
    in_host_call: Rc<Cell<bool>>,
}

impl RegisteredModules {
    fn host_loader(&self) -> Option<Rc<dyn ModuleLoader>> {
        self.loader.borrow().clone()
    }

    fn host_guard(&self) -> Result<HostCallGuard, ModuleError> {
        HostCallGuard::enter(&self.in_host_call).ok_or_else(reentrant_module_error)
    }

    pub(crate) fn require_esm<'js>(
        &self,
        ctx: &Ctx<'js>,
        specifier: &str,
    ) -> rquickjs::Result<Value<'js>> {
        require_esm_in_ctx(ctx, self, specifier)
    }

    pub(crate) const fn modules(&self) -> &Rc<RefCell<ModuleStore>> {
        &self.modules
    }
}

struct HostCallGuard {
    active: Rc<Cell<bool>>,
}

impl HostCallGuard {
    fn enter(active: &Rc<Cell<bool>>) -> Option<Self> {
        if active.replace(true) {
            None
        } else {
            Some(Self {
                active: Rc::clone(active),
            })
        }
    }
}

impl Drop for HostCallGuard {
    fn drop(&mut self) {
        self.active.set(false);
    }
}

fn reentrant_module_error() -> ModuleError {
    ModuleError::generic("re-entrant module resolution or loading is not supported")
}

fn import_attribute_pairs(
    attributes: Option<ImportAttributes<'_>>,
) -> rquickjs::Result<Vec<(String, String)>> {
    let Some(attributes) = attributes else {
        return Ok(Vec::new());
    };
    let keys = attributes
        .keys()
        .collect::<rquickjs::Result<Vec<String>>>()?;
    let mut pairs = Vec::with_capacity(keys.len());
    for key in keys {
        if let Some(value) = attributes.get(&key)? {
            pairs.push((key, value));
        }
    }
    Ok(pairs)
}

impl Resolver for RegisteredModules {
    fn resolve<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if name.contains('\0') {
            let line = self.modules.borrow().specifier_line(base, name);
            let error = ModuleError::new(
                "Error",
                format!(
                    "Invalid ESM import specifier at {base}:{line}:1: specifier contains a null byte"
                ),
            );
            return Err(throw_module_error(ctx, &error));
        }
        let specifier = resolve_specifier(base, name).ok_or_else(|| {
            rquickjs::Error::new_resolving_message(
                base,
                name,
                "module specifier escapes the module root",
            )
        })?;
        {
            let mut modules = self.modules.borrow_mut();
            if modules.sources.contains_key(&specifier) {
                modules.record_dependency(base, &specifier, name);
                return Ok(specifier);
            }
        }
        let Some(loader) = self.host_loader() else {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                format!("module `{specifier}` is not registered"),
            ));
        };
        let _guard = self
            .host_guard()
            .map_err(|error| throw_module_error(ctx, &error))?;
        let attributes = import_attribute_pairs(attributes)?;
        let host = JsModuleHost { ctx };
        let resolved = loader
            .resolve_with_attributes(name, base, &attributes, &host)
            .map_err(|error| throw_module_error(ctx, &error))?;
        if let Some(source) = resolved.source {
            self.modules
                .borrow_mut()
                .store_source_once(&resolved.specifier, source);
        }
        self.modules
            .borrow_mut()
            .record_dependency(base, &resolved.specifier, name);
        Ok(resolved.specifier)
    }
}

impl Loader for RegisteredModules {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        if let Some(ptr) = self.modules.borrow().declared.get(name).copied() {
            return wrap_declared_module(ctx, name, ptr);
        }
        let stored = self.modules.borrow().sources.get(name).cloned();
        let (source, loaded_now) = if let Some(source) = stored {
            (source, false)
        } else {
            let Some(loader) = self.host_loader() else {
                return Err(rquickjs::Error::new_loading_message(
                    name,
                    "module is not registered",
                ));
            };
            let _guard = self
                .host_guard()
                .map_err(|error| throw_module_error(ctx, &error))?;
            let host = JsModuleHost { ctx };
            let module_source = loader
                .load(name, &host)
                .map_err(|error| throw_module_error(ctx, &error))?;
            self.modules
                .borrow_mut()
                .store_loaded_source(name, module_source.clone());
            (module_source, true)
        };
        match declare_module_source(ctx, name, &source) {
            Ok(ptr) => {
                self.modules
                    .borrow_mut()
                    .declared
                    .insert(name.to_owned(), ptr);
                wrap_declared_module(ctx, name, ptr)
            }
            Err(error) => {
                if loaded_now {
                    self.modules.borrow_mut().forget_source(name);
                }
                Err(error)
            }
        }
    }
}

thread_local! {
    static PENDING_MODULE_PTR: Cell<*mut qjs::JSModuleDef> = const { Cell::new(std::ptr::null_mut()) };
}

unsafe extern "C" fn take_pending_module_ptr(
    _ctx: *mut qjs::JSContext,
    _name: *const c_char,
) -> *mut qjs::JSModuleDef {
    PENDING_MODULE_PTR.with(Cell::take)
}

/// Compiles a module source in `ctx` and registers it in `QuickJS`'s loaded module list.
fn invalid_import_specifier_line(source: &str) -> Option<usize> {
    // Most sources contain none of the null-byte spellings; avoid scanning every line.
    if !(source.contains('\0')
        || source.contains("\\u0000")
        || source.contains("\\x00")
        || source.contains("\\u{0}"))
    {
        return None;
    }
    for (index, line) in source.lines().enumerate() {
        if !(line.contains("import") || line.contains("export")) {
            continue;
        }
        if line.contains('\0')
            || line.contains("\\u0000")
            || line.contains("\\x00")
            || line.contains("\\u{0}")
        {
            return Some(index + 1);
        }
    }
    None
}

/// Returns `source` with a trailing NUL as required by `QuickJS`'s `JS_Eval` input contract.
pub(crate) fn nul_terminated_source(source: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(source.len() + 1);
    bytes.extend_from_slice(source.as_bytes());
    bytes.push(0);
    bytes
}

fn declare_module_source(
    ctx: &Ctx<'_>,
    name: &str,
    source: &ModuleSource,
) -> rquickjs::Result<NonNull<qjs::JSModuleDef>> {
    match source.format {
        ModuleFormat::JavaScript => declare_module_ptr(ctx, name, &source.code),
        ModuleFormat::Json => {
            let declaration = json_module_source(&source.code);
            declare_module_ptr(ctx, name, &declaration)
        }
    }
}

fn declare_module_ptr(
    ctx: &Ctx<'_>,
    name: &str,
    source: &str,
) -> rquickjs::Result<NonNull<qjs::JSModuleDef>> {
    if let Some(line) = invalid_import_specifier_line(source) {
        let error = ModuleError::new(
            "SyntaxError",
            format!(
                "Invalid ESM import specifier at {name}:{line}:1: specifier contains a null byte"
            ),
        );
        return Err(throw_module_error(ctx, &error));
    }
    let filename = CString::new(name)?;
    let flags = i32::try_from(
        qjs::JS_EVAL_TYPE_MODULE | qjs::JS_EVAL_FLAG_STRICT | qjs::JS_EVAL_FLAG_COMPILE_ONLY,
    )
    .expect("module eval flags fit in i32");
    let source_len = source
        .len()
        .try_into()
        .expect("module source length fits QuickJS size_t");
    let bytes = nul_terminated_source(source);
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is the live context owned by `ctx`; `bytes` is NUL-terminated
    // and stays alive for the call, `filename` is NUL-terminated, and compile-only
    // `JS_Eval` copies the source before returning.
    let value = unsafe {
        qjs::JS_Eval(
            ctx_ptr,
            bytes.as_ptr().cast::<c_char>(),
            source_len,
            filename.as_ptr(),
            flags,
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    let tag = unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) };
    if tag == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `JS_VALUE_GET_PTR` reads the pointer payload of a module-tagged value.
    let ptr = (tag == qjs::JS_TAG_MODULE)
        .then(|| unsafe { qjs::JS_VALUE_GET_PTR(value) }.cast::<qjs::JSModuleDef>());
    // SAFETY: the compile result owns a reference to the module value; the module
    // definition itself stays owned by the context's loaded module list.
    unsafe { qjs::JS_FreeValue(ctx_ptr, value) };
    let ptr = ptr.ok_or(rquickjs::Error::Unknown)?;
    let ptr = NonNull::new(ptr).ok_or(rquickjs::Error::Unknown)?;
    populate_import_meta(ctx, name, ptr)?;
    Ok(ptr)
}

fn populate_import_meta(
    ctx: &Ctx<'_>,
    name: &str,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<()> {
    // SAFETY: `ctx` and `ptr` are live in the same context; `JS_GetImportMeta`
    // returns the module's lazily-created import.meta object as an owned value.
    let value = unsafe { qjs::JS_GetImportMeta(ctx.as_raw().as_ptr(), ptr.as_ptr()) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned value.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: the returned value is owned and belongs to `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), value) };
    let Some(meta) = value.into_object() else {
        return Ok(());
    };
    meta.set("url", name)?;
    if let Ok(url) = Url::parse(name)
        && url.scheme() == "file"
        && let Some(path) = file_url_path(&url)
    {
        if let Some(text) = path.to_str() {
            meta.set("filename", text)?;
        }
        if let Some(parent) = path.parent().and_then(std::path::Path::to_str) {
            meta.set("dirname", parent)?;
        }
    }
    let base = name.to_owned();
    let resolve = Function::new(ctx.clone(), move |specifier: String| -> String {
        if let Ok(url) = Url::parse(&specifier) {
            return url.to_string();
        }
        if (specifier.starts_with("./")
            || specifier.starts_with("../")
            || specifier.starts_with('/'))
            && let Ok(base) = Url::parse(&base)
            && let Ok(url) = base.join(&specifier)
        {
            return url.to_string();
        }
        specifier
    })?;
    meta.set("resolve", resolve)?;
    Ok(())
}

fn file_url_path(url: &Url) -> Option<PathBuf> {
    url.to_file_path().ok().or_else(|| {
        (url.scheme() == "file").then(|| {
            let decoded = percent_decode_str(url.path()).decode_utf8_lossy();
            PathBuf::from(decoded.as_ref())
        })
    })
}

fn wrap_declared_module<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<Module<'js, Declared>> {
    let filename = CString::new(name)?;
    PENDING_MODULE_PTR.with(|slot| slot.set(ptr.as_ptr()));
    // SAFETY: `ptr` is a live module definition in `ctx`; `take_pending_module_ptr`
    // returns it once to `Module::from_load_fn`, which wraps it without taking
    // ownership away from the context's loaded module list.
    let result = unsafe { Module::from_load_fn(ctx.clone(), filename, take_pending_module_ptr) };
    PENDING_MODULE_PTR.with(|slot| slot.set(std::ptr::null_mut()));
    result
}

fn eval_module_ptr<'js>(
    ctx: &Ctx<'js>,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<Value<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ptr` is a live module definition in `ctx`; duplicating the module
    // value accounts for the reference consumed by `JS_EvalFunction`.
    let module_value = unsafe {
        let value = qjs::JS_MKPTR(qjs::JS_TAG_MODULE, ptr.as_ptr().cast());
        qjs::JS_DupValue(ctx_ptr, value)
    };
    // SAFETY: `module_value` is an owned reference to the live module in `ctx`;
    // `JS_EvalFunction` consumes that reference and returns an owned promise value
    // or an exception tag with the context exception set.
    let result = unsafe { qjs::JS_EvalFunction(ctx_ptr, module_value) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(result) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `result` is an owned non-exception value returned by `JS_EvalFunction`;
    // `Value::from_raw` ties its lifetime to `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), result) })
}

fn module_namespace<'js>(
    ctx: &Ctx<'js>,
    ptr: NonNull<qjs::JSModuleDef>,
) -> rquickjs::Result<Value<'js>> {
    // SAFETY: `ptr` is a live module definition in `ctx`; `JS_GetModuleNamespace`
    // returns an owned reference to the namespace object or an exception tag.
    let value = unsafe { qjs::JS_GetModuleNamespace(ctx.as_raw().as_ptr(), ptr.as_ptr()) };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of the returned `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(value) } == qjs::JS_TAG_EXCEPTION {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `value` is an owned non-exception namespace value in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), value) })
}

fn json_module_source(json: &str) -> String {
    use std::fmt::Write as _;

    let mut js = String::with_capacity(json.len() + 48);
    js.push_str("export default JSON.parse(\"");
    for ch in json.chars() {
        match ch {
            '"' => js.push_str("\\\""),
            '\\' => js.push_str("\\\\"),
            '\n' => js.push_str("\\n"),
            '\r' => js.push_str("\\r"),
            '\t' => js.push_str("\\t"),
            '\u{08}' => js.push_str("\\b"),
            '\u{0c}' => js.push_str("\\f"),
            '\u{2028}' => js.push_str("\\u2028"),
            '\u{2029}' => js.push_str("\\u2029"),
            ch if ch.is_control() => {
                let _ = write!(js, "\\u{:04x}", u32::from(ch));
            }
            ch => js.push(ch),
        }
    }
    js.push_str("\");\n");
    js
}

struct JsModuleHost<'a, 'js> {
    ctx: &'a Ctx<'js>,
}

impl ModuleHost for JsModuleHost<'_, '_> {
    fn call_global(&self, name: &str, args: &[&str]) -> Result<String, ModuleError> {
        let ctx = self.ctx;
        let value: Value<'_> = ctx
            .globals()
            .get(name)
            .map_err(|error| js_error_to_module_error(ctx, &error))?;
        if value.is_undefined() {
            return Err(ModuleError::new(
                "TypeError",
                format!("global `{name}` is not defined"),
            ));
        }
        let function = Function::from_value(value).map_err(|_| {
            ModuleError::new("TypeError", format!("global `{name}` is not a function"))
        })?;
        let mut call_args = rquickjs::function::Args::new_unsized(ctx.clone());
        for argument in args {
            call_args
                .push_arg(*argument)
                .map_err(|error| js_error_to_module_error(ctx, &error))?;
        }
        let result: Value<'_> = function
            .call_arg(call_args)
            .map_err(|error| js_error_to_module_error(ctx, &error))?;
        let Some(text) = result.as_string() else {
            return Err(ModuleError::new(
                "TypeError",
                format!("global `{name}` must return a string"),
            ));
        };
        text.to_string().map_err(|error| {
            ModuleError::generic(format!(
                "cannot decode string result from global `{name}`: {error}"
            ))
        })
    }
}

fn js_error_to_module_error(ctx: &Ctx<'_>, error: &rquickjs::Error) -> ModuleError {
    if matches!(error, rquickjs::Error::Exception) {
        module_error_from_exception(exception_details(&ctx.catch()))
    } else {
        ModuleError::generic(format!("JavaScript call failed: {error}"))
    }
}

fn module_error_from_exception(info: ExceptionInfo) -> ModuleError {
    let ExceptionInfo {
        name,
        message,
        code,
        stack,
        properties,
    } = info;
    let code = code.or_else(|| {
        properties
            .iter()
            .rev()
            .find(|(key, _)| key == "code")
            .map(|(_, value)| value.clone())
    });
    let mut error = ModuleError::new(name, message);
    if let Some(code) = code {
        error = error.with_code(code);
    }
    let has_stack = stack.is_some();
    if let Some(stack) = stack {
        error = error.with_stack(stack);
    }
    error = error.with_properties(
        properties
            .into_iter()
            .filter(|(key, _)| key != "code" && (key != "stack" || !has_stack)),
    );
    error
}

pub(crate) fn rewrite_link_error_value(modules: &Rc<RefCell<ModuleStore>>, error: &Value<'_>) {
    let Some(object) = error.as_object() else {
        return;
    };
    let Ok(message) = object.get::<_, String>("message") else {
        return;
    };
    let Some((new_message, stack)) = modules.borrow().normalize_link_error(&message) else {
        return;
    };
    let _ = object.set("message", new_message);
    let _ = object.set("stack", stack);
}

fn throw_module_error(ctx: &Ctx<'_>, error: &ModuleError) -> rquickjs::Error {
    match module_error_to_js(ctx, error) {
        Ok(value) => ctx.throw(value),
        Err(error) => error,
    }
}

fn module_error_to_js<'js>(ctx: &Ctx<'js>, error: &ModuleError) -> rquickjs::Result<Value<'js>> {
    let make_error: Function<'js> = engine_helpers(ctx)?.get("makeError")?;
    let mut arguments = Vec::new();
    if let Some(code) = &error.code {
        arguments.push("code".to_owned());
        arguments.push(code.clone());
    }
    if let Some(stack) = &error.stack {
        arguments.push("stack".to_owned());
        arguments.push(stack.clone());
    }
    for (key, value) in &error.properties {
        if key != "code" && key != "stack" {
            arguments.push(key.clone());
            arguments.push(value.clone());
        }
    }
    make_error.call((error.name.as_str(), error.message.as_str(), arguments))
}

fn contains_identifier(text: &str, identifier: &str) -> bool {
    if identifier.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    let is_ident_byte =
        |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$' || byte >= 0x80;
    let mut offset = 0;
    while let Some(index) = text[offset..].find(identifier) {
        let start = offset + index;
        let end = start + identifier.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_ok = end == bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        offset = end;
    }
    false
}

fn is_relative_specifier(specifier: &str) -> bool {
    matches!(specifier, "." | "..") || specifier.starts_with("./") || specifier.starts_with("../")
}

fn resolve_specifier(base: &str, name: &str) -> Option<String> {
    let joined = if is_relative_specifier(name) {
        match base.rsplit_once('/') {
            Some((directory, _)) if !directory.is_empty() => format!("{directory}/{name}"),
            _ => name.to_owned(),
        }
    } else {
        name.to_owned()
    };
    normalize_specifier(&joined)
}

fn normalize_specifier(path: &str) -> Option<String> {
    let (scheme, path) = match path.split_once("://") {
        Some((scheme, rest))
            if scheme
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) =>
        {
            (Some(scheme), rest)
        }
        _ => (None, path),
    };
    let absolute = path.starts_with('/');
    let mut segments = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment),
        }
    }
    let joined = segments.join("/");
    if let Some(scheme) = scheme {
        let slash = if absolute { "/" } else { "" };
        return Some(format!("{scheme}://{slash}{joined}"));
    }
    if absolute {
        return Some(format!("/{joined}"));
    }
    Some(if joined.is_empty() {
        ".".to_owned()
    } else {
        joined
    })
}

struct PendingRejection {
    key: u64,
    promise: rquickjs::Persistent<Value<'static>>,
    reason: rquickjs::Persistent<Value<'static>>,
}

struct BridgeHelpers {
    resolve_promise: Option<rquickjs::Persistent<Function<'static>>>,
    reject_promise: Option<rquickjs::Persistent<Function<'static>>>,
    invoke_timer: Option<rquickjs::Persistent<Function<'static>>>,
}

impl BridgeHelpers {
    fn load<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Self> {
        let helpers: Object<'js> = engine_helpers(ctx)?;
        let resolve_promise: Function<'js> = helpers.get("resolvePromise")?;
        let reject_promise: Function<'js> = helpers.get("rejectPromise")?;
        let invoke_timer: Function<'js> = helpers.get("invokeTimer")?;
        Ok(Self {
            resolve_promise: Some(rquickjs::Persistent::save(ctx, resolve_promise)),
            reject_promise: Some(rquickjs::Persistent::save(ctx, reject_promise)),
            invoke_timer: Some(rquickjs::Persistent::save(ctx, invoke_timer)),
        })
    }

    fn clear(&mut self) {
        self.resolve_promise = None;
        self.reject_promise = None;
        self.invoke_timer = None;
    }

    fn resolve_promise<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
        self.resolve_promise
            .clone()
            .expect("resolvePromise helper is installed")
            .restore(ctx)
    }

    fn reject_promise<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
        self.reject_promise
            .clone()
            .expect("rejectPromise helper is installed")
            .restore(ctx)
    }

    fn invoke_timer<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<Function<'js>> {
        self.invoke_timer
            .clone()
            .expect("invokeTimer helper is installed")
            .restore(ctx)
    }
}

/// Engine state owned by [`thinpack_engine::RuntimeCore`].
pub struct RQuickJsRuntime {
    runtime: Runtime,
    context: rquickjs::Context,
    unhandled_rejections: Rc<RefCell<RejectionState>>,
    pending_rejections: Rc<RefCell<VecDeque<PendingRejection>>>,
    registered: RegisteredModules,
    timers: Rc<RefCell<TimerStore>>,
    dispatcher: Rc<RefCell<Option<OpDispatcher>>>,
    callbacks: Rc<RefCell<host::CallbackTable>>,
    host: Rc<host::RQuickJsHost>,
    realms: Rc<RefCell<core::RealmTable>>,
    promise_hooks: Rc<RefCell<core::PromiseHooksState>>,
    wasm: Rc<RefCell<wasm::WasmState>>,
    napi: Rc<RefCell<napi::NativeAddonState>>,
    bridge: BridgeHelpers,
}

impl Drop for RQuickJsRuntime {
    fn drop(&mut self) {
        self.bridge.clear();
        self.pending_rejections.borrow_mut().clear();
        self.callbacks.borrow_mut().clear();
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
        let tracked = Rc::clone(&unhandled_rejections);
        let pending = Rc::clone(&pending_rejections);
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
                            core::notify_handled_rejection(&ctx, promise);
                        }
                    }
                } else {
                    let exception = exception_details(&reason);
                    tracked.borrow_mut().record_unhandled(key, exception);
                    let mut entries = pending.borrow_mut();
                    if !entries.iter().any(|entry| entry.key == key) {
                        entries.push_back(PendingRejection {
                            key,
                            promise: rquickjs::Persistent::save(&ctx, promise),
                            reason: rquickjs::Persistent::save(&ctx, reason),
                        });
                    }
                }
            },
        )));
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
        };
        runtime.set_loader(registered.clone(), registered.clone());
        let promise_hooks_active = Rc::new(Cell::new(false));
        core::install_promise_hook(
            &runtime,
            Rc::clone(&promise_hooks),
            Rc::clone(&promise_hooks_active),
        );
        let context = rquickjs::Context::full(&runtime).map_err(RQuickJsError::Engine)?;
        let bridge = context.with(|ctx| {
            let install = || -> rquickjs::Result<BridgeHelpers> {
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
        Ok(runtime
            .registered
            .modules
            .borrow()
            .statuses
            .get(specifier)
            .cloned()
            .unwrap_or(ModuleStatus::Pending))
    }

    fn set_module_loader(
        &mut self,
        runtime: &mut Self::Runtime,
        loader: Rc<dyn ModuleLoader>,
    ) -> Result<(), Self::Error> {
        *runtime.registered.loader.borrow_mut() = Some(loader);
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

fn install_module_hooks<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;

    let evaluated_modules = Rc::clone(modules);
    let on_evaluated = Function::new(ctx.clone(), move |specifier: String| {
        evaluated_modules
            .borrow_mut()
            .set_status(&specifier, ModuleStatus::Evaluated);
    })?;

    let rejected_modules = Rc::clone(modules);
    let on_rejected = Function::new(ctx.clone(), move |specifier: String, reason: Value<'js>| {
        let exception = exception_details(&reason);
        rejected_modules
            .borrow_mut()
            .set_status(&specifier, ModuleStatus::Rejected(exception));
    })?;

    helpers.set("moduleEvaluated", on_evaluated)?;
    helpers.set("moduleRejected", on_rejected)
}

fn timer_control<'js>(
    ctx: &Ctx<'js>,
    timers: &Rc<RefCell<TimerStore>>,
    control: impl Fn(&mut TimerStore, u32) -> bool + 'static,
) -> rquickjs::Result<Function<'js>> {
    let timers = Rc::clone(timers);
    Function::new(ctx.clone(), move |id: f64| -> bool {
        js_u32_from_f64(id).is_some_and(|id| control(&mut timers.borrow_mut(), id))
    })
}

fn install_timer_bridge<'js>(
    ctx: &Ctx<'js>,
    timers: &Rc<RefCell<TimerStore>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;

    let schedule_timers = Rc::clone(timers);
    let schedule = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, kind: u32, delay_ms: u32, refed: bool| -> rquickjs::Result<u32> {
            let kind = match kind {
                0 => TimerKind::Timeout,
                1 => TimerKind::Interval,
                2 => TimerKind::Immediate,
                _ => return Err(Exception::throw_type(&call_ctx, "invalid timer kind")),
            };
            Ok(schedule_timers.borrow_mut().schedule(kind, delay_ms, refed))
        },
    )?;

    let set_ref_timers = Rc::clone(timers);
    let set_ref = Function::new(ctx.clone(), move |id: f64, refed: bool| -> bool {
        js_u32_from_f64(id).is_some_and(|id| set_ref_timers.borrow_mut().set_refed(id, refed))
    })?;

    helpers.set("scheduleTimer", schedule)?;
    helpers.set("clearTimer", timer_control(ctx, timers, TimerStore::clear)?)?;
    helpers.set("setTimerRef", set_ref)?;
    helpers.set(
        "timerHasRef",
        timer_control(ctx, timers, |store, id| store.has_ref(id))?,
    )?;
    helpers.set(
        "refreshTimer",
        timer_control(ctx, timers, TimerStore::refresh),
    )
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be a non-negative integral f64 within u32 range before the cast"
)]
fn js_u32_from_f64(value: f64) -> Option<u32> {
    if !value.is_finite() || value.fract() != 0.0 || value < 0.0 || value > f64::from(u32::MAX) {
        return None;
    }
    Some(value as u32)
}

fn invoke_timer_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &BridgeHelpers,
    id: u32,
    repeating: bool,
) -> Result<bool, RQuickJsError> {
    let invoke = bridge
        .invoke_timer(ctx)
        .map_err(|error| map_engine_error(ctx, error))?;
    invoke
        .call::<_, bool>((id, repeating))
        .map_err(|error| map_engine_error(ctx, error))
}

fn fire_timer(runtime: &RQuickJsRuntime, id: u32, repeating: bool) -> Result<bool, RQuickJsError> {
    match runtime
        .context
        .with(|ctx| invoke_timer_in_ctx(&ctx, &runtime.bridge, id, repeating))
    {
        Ok(true) => Ok(true),
        other => {
            runtime.timers.borrow_mut().clear(id);
            other
        }
    }
}

fn flush_pending_rejections(runtime: &RQuickJsRuntime) -> Result<(), RQuickJsError> {
    loop {
        let entry = {
            let mut pending = runtime.pending_rejections.borrow_mut();
            let Some(entry) = pending.pop_front() else {
                return Ok(());
            };
            entry
        };
        let key = entry.key;
        let result: rquickjs::Result<()> = runtime.context.with(|ctx| {
            let promise = entry.promise.restore(&ctx)?;
            let reason = entry.reason.restore(&ctx)?;
            if core::notify_unhandled_rejection(&ctx, promise, reason) {
                runtime.unhandled_rejections.borrow_mut().mark_handled(key);
            }
            Ok(())
        });
        result.map_err(RQuickJsError::Engine)?;
    }
}

fn flush_pending_rejections_when_idle(runtime: &RQuickJsRuntime) -> Result<(), RQuickJsError> {
    if runtime.runtime.is_job_pending() {
        return Ok(());
    }
    flush_pending_rejections(runtime)
}

fn eval_script_with_name<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    source: &str,
) -> rquickjs::Result<Value<'js>> {
    let mut options = EvalOptions::default();
    options.global = true;
    options.strict = false;
    options.filename = Some(name.to_owned());
    ctx.eval_with_options::<Value<'js>, _>(source, options)
}

enum EnsureModuleError {
    Module(ModuleError),
    Js(rquickjs::Error),
}

impl From<ModuleError> for EnsureModuleError {
    fn from(error: ModuleError) -> Self {
        Self::Module(error)
    }
}

impl From<rquickjs::Error> for EnsureModuleError {
    fn from(error: rquickjs::Error) -> Self {
        Self::Js(error)
    }
}

struct SyncRequireGuard(Option<Rc<dyn ModuleLoader>>);

impl Drop for SyncRequireGuard {
    fn drop(&mut self) {
        if let Some(loader) = &self.0 {
            loader.end_sync_require();
        }
    }
}

fn resolve_entry_source(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    specifier: &str,
) -> Result<(String, ModuleSource, bool), EnsureModuleError> {
    if let Some(source) = registered.modules.borrow().sources.get(specifier).cloned() {
        return Ok((specifier.to_owned(), source, false));
    }
    let Some(loader) = registered.host_loader() else {
        return Err(ModuleError::generic(format!("module `{specifier}` is not registered")).into());
    };
    let _guard = registered.host_guard()?;
    let host = JsModuleHost { ctx };
    let resolved = loader.resolve_with_attributes(specifier, "", &[], &host)?;
    let canonical = resolved.specifier;
    let existed = registered.modules.borrow().sources.contains_key(&canonical);
    if let Some(preloaded) = resolved.source {
        registered
            .modules
            .borrow_mut()
            .store_source_once(&canonical, preloaded);
    }
    if let Some(stored) = registered.modules.borrow().sources.get(&canonical).cloned() {
        return Ok((canonical, stored, !existed));
    }
    let source = loader.load(&canonical, &host)?;
    registered
        .modules
        .borrow_mut()
        .store_loaded_source(&canonical, source.clone());
    Ok((canonical, source, !existed))
}

fn ensure_entry_declared(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    specifier: &str,
) -> Result<(String, NonNull<qjs::JSModuleDef>), EnsureModuleError> {
    if let Some(ptr) = registered.modules.borrow().declared.get(specifier).copied() {
        return Ok((specifier.to_owned(), ptr));
    }
    let (canonical, source, inserted_source) = resolve_entry_source(ctx, registered, specifier)?;
    if let Some(ptr) = registered
        .modules
        .borrow()
        .declared
        .get(&canonical)
        .copied()
    {
        return Ok((canonical, ptr));
    }
    match declare_module_source(ctx, &canonical, &source) {
        Ok(ptr) => {
            let mut store = registered.modules.borrow_mut();
            store.declared.insert(canonical.clone(), ptr);
            store
                .statuses
                .entry(canonical.clone())
                .or_insert(ModuleStatus::Pending);
            Ok((canonical, ptr))
        }
        Err(error) => {
            if inserted_source {
                registered.modules.borrow_mut().forget_source(&canonical);
            }
            Err(error.into())
        }
    }
}

fn precompile_module_in_ctx(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    specifier: &str,
) -> Result<(), RQuickJsError> {
    let source_present = registered.modules.borrow().sources.contains_key(specifier);
    if !source_present && registered.loader.borrow().is_none() {
        return Err(RQuickJsError::UnknownModule(specifier.to_owned()));
    }
    match ensure_entry_declared(ctx, registered, specifier) {
        Ok(_) => Ok(()),
        Err(EnsureModuleError::Module(error)) => Err(RQuickJsError::JsException(error.into())),
        Err(EnsureModuleError::Js(error)) => Err(map_engine_error(ctx, error)),
    }
}

fn evaluate_module_in_ctx(
    ctx: &Ctx<'_>,
    registered: &RegisteredModules,
    specifier: &str,
) -> Result<(), RQuickJsError> {
    let source_present = registered.modules.borrow().sources.contains_key(specifier);
    if !source_present && registered.loader.borrow().is_none() {
        return Err(RQuickJsError::UnknownModule(specifier.to_owned()));
    }
    registered
        .modules
        .borrow_mut()
        .set_status(specifier, ModuleStatus::Pending);
    let (canonical, ptr) = match ensure_entry_declared(ctx, registered, specifier) {
        Ok(resolved) => resolved,
        Err(EnsureModuleError::Module(error)) => {
            let exception: ExceptionInfo = error.into();
            registered
                .modules
                .borrow_mut()
                .set_status(specifier, ModuleStatus::Rejected(exception));
            return Ok(());
        }
        Err(EnsureModuleError::Js(error)) => {
            return match map_engine_error(ctx, error) {
                RQuickJsError::JsException(exception) => {
                    registered
                        .modules
                        .borrow_mut()
                        .set_status(specifier, ModuleStatus::Rejected(exception));
                    Ok(())
                }
                other => Err(other),
            };
        }
    };
    evaluate_declared_module(ctx, &registered.modules, specifier, &canonical, ptr)
}

fn evaluate_declared_module(
    ctx: &Ctx<'_>,
    modules: &Rc<RefCell<ModuleStore>>,
    status_specifier: &str,
    graph_root: &str,
    ptr: NonNull<qjs::JSModuleDef>,
) -> Result<(), RQuickJsError> {
    let graph = modules.borrow().module_graph(graph_root);
    modules.borrow_mut().eval_graphs.push(graph);
    let evaluated = eval_module_ptr(ctx, ptr);
    let _ = modules.borrow_mut().eval_graphs.pop();
    let value = match evaluated {
        Ok(value) => value,
        Err(error) => {
            return match map_engine_error(ctx, error) {
                RQuickJsError::JsException(exception) => {
                    modules
                        .borrow_mut()
                        .set_status(status_specifier, ModuleStatus::Rejected(exception));
                    Ok(())
                }
                other => Err(other),
            };
        }
    };
    let promise = Promise::from_value(value).map_err(|error| map_engine_error(ctx, error))?;
    track_module_promise(ctx, modules, status_specifier, &promise)
}

fn require_esm_in_ctx<'js>(
    ctx: &Ctx<'js>,
    registered: &RegisteredModules,
    specifier: &str,
) -> rquickjs::Result<Value<'js>> {
    let loader = registered.host_loader();
    let _sync_guard = loader.as_ref().map(|loader| {
        loader.begin_sync_require();
        SyncRequireGuard(Some(Rc::clone(loader)))
    });
    let (canonical, ptr) = match ensure_entry_declared(ctx, registered, specifier) {
        Ok(resolved) => resolved,
        Err(EnsureModuleError::Module(error)) => return Err(throw_module_error(ctx, &error)),
        Err(EnsureModuleError::Js(error)) => return Err(error),
    };
    if registered.modules.borrow().is_in_active_graph(&canonical) {
        return module_namespace(ctx, ptr);
    }
    let graph = registered.modules.borrow().module_graph(&canonical);
    registered.modules.borrow_mut().eval_graphs.push(graph);
    let evaluated = eval_module_ptr(ctx, ptr);
    let _ = registered.modules.borrow_mut().eval_graphs.pop();
    let value = evaluated?;
    let promise = Promise::from_value(value)
        .map_err(|_| Exception::throw_message(ctx, "module evaluation did not return a promise"))?;
    match promise.state() {
        PromiseState::Resolved => {
            let namespace = module_namespace(ctx, ptr)?;
            registered
                .modules
                .borrow_mut()
                .set_status(&canonical, ModuleStatus::Evaluated);
            Ok(namespace)
        }
        PromiseState::Pending => {
            let _ = track_module_promise(ctx, &registered.modules, &canonical, &promise);
            let message = format!(
                "ERR_REQUIRE_ASYNC_MODULE\0module `{specifier}` has pending top-level await"
            );
            Err(Exception::throw_message(ctx, &message))
        }
        PromiseState::Rejected => {
            let _ = promise.result::<Value<'js>>();
            let reason = ctx.catch();
            let exception = exception_details(&reason);
            registered
                .modules
                .borrow_mut()
                .set_status(&canonical, ModuleStatus::Rejected(exception));
            Err(ctx.throw(reason))
        }
    }
}

fn track_module_promise<'js>(
    ctx: &Ctx<'js>,
    modules: &Rc<RefCell<ModuleStore>>,
    specifier: &str,
    promise: &Promise<'js>,
) -> Result<(), RQuickJsError> {
    match promise.state() {
        PromiseState::Resolved => {
            modules
                .borrow_mut()
                .set_status(specifier, ModuleStatus::Evaluated);
        }
        PromiseState::Rejected => {
            let _ = promise.result::<Value<'js>>();
            let exception = exception_details(&ctx.catch());
            modules
                .borrow_mut()
                .set_status(specifier, ModuleStatus::Rejected(exception));
        }
        PromiseState::Pending => {
            let track: Function<'js> = engine_helpers(ctx)
                .and_then(|helpers| helpers.get("trackModule"))
                .map_err(|error| map_engine_error(ctx, error))?;
            track
                .call::<_, ()>((specifier, promise.clone()))
                .map_err(|error| map_engine_error(ctx, error))?;
        }
    }
    Ok(())
}

fn promise_key(promise: &Value<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    promise.hash(&mut hasher);
    hasher.finish()
}

struct OpHelpers<'js> {
    create_promise: Function<'js>,
    make_error: Function<'js>,
    big_int_to_string: Function<'js>,
    big_int_from_string: Function<'js>,
    array_buffer_view_bytes: Function<'js>,
    write_array_buffer_view_bytes: Function<'js>,
}

impl<'js> OpHelpers<'js> {
    fn load(ctx: &Ctx<'js>) -> rquickjs::Result<Self> {
        let helpers = engine_helpers(ctx)?;
        Ok(Self {
            create_promise: helpers.get("createPromise")?,
            make_error: helpers.get("makeError")?,
            big_int_to_string: helpers.get("bigIntToString")?,
            big_int_from_string: helpers.get("bigIntFromString")?,
            array_buffer_view_bytes: helpers.get("arrayBufferViewBytes")?,
            write_array_buffer_view_bytes: helpers.get("writeArrayBufferViewBytes")?,
        })
    }
}

fn prepare_op_functions<'js>(
    ctx: &Ctx<'js>,
    bindings: &[InstalledOp],
) -> rquickjs::Result<Vec<(&'static str, Function<'js>)>> {
    if bindings.is_empty() {
        return Ok(Vec::new());
    }
    let helpers = Rc::new(OpHelpers::load(ctx)?);
    let mut prepared = Vec::with_capacity(bindings.len());
    for op in bindings {
        let binding = op.clone();
        let mutable_buffer_mask = binding.mutable_buffer_mask();
        let helpers = Rc::clone(&helpers);
        let function = Function::new(
            ctx.clone(),
            move |call_ctx: Ctx<'js>, raw_args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
                let (args, mutable_views) = convert_args(raw_args.0, mutable_buffer_mask, &helpers)
                    .map_err(|error| argument_error_to_js(&call_ctx, error))?;
                let _active = crate::host::ActiveContextGuard::enter(&call_ctx);
                let outcome = binding.invoke(args);
                write_mutable_views(&call_ctx, mutable_views, &helpers)?;
                match outcome {
                    Ok(OpOutcome::Value(OpValue::Error(error))) => {
                        throw_op_error(&call_ctx, &error, &helpers.make_error)
                    }
                    Ok(OpOutcome::Value(value)) => {
                        op_value_to_js_with(&call_ctx, value, Some(helpers.as_ref()))
                    }
                    Ok(OpOutcome::Promise(promise)) => helpers.create_promise.call((promise.0,)),
                    Err(error) => throw_op_error(
                        &call_ctx,
                        &OpError::new(error.to_string()),
                        &helpers.make_error,
                    ),
                }
            },
        )?;
        prepared.push((op.name(), function));
    }
    Ok(prepared)
}

struct MutableView<'js> {
    value: Value<'js>,
    bytes: Rc<RefCell<Vec<u8>>>,
}

fn write_mutable_views<'js>(
    ctx: &Ctx<'js>,
    views: Vec<MutableView<'js>>,
    helpers: &OpHelpers<'js>,
) -> rquickjs::Result<()> {
    for view in views {
        let MutableView { value, bytes } = view;
        let bytes = bytes.borrow();
        if let Some(raw) = uint8_array_raw(&value)
            && raw.len() == bytes.len()
        {
            // SAFETY: `raw` points to the live Uint8Array backing store in `ctx`,
            // and the copy does not run JavaScript or retain the pointer.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    raw.cast::<u8>().as_ptr(),
                    bytes.len(),
                );
            }
            continue;
        }
        let source = TypedArray::<u8>::new_copy(ctx.clone(), bytes.as_slice())?;
        let error: String = helpers
            .write_array_buffer_view_bytes
            .call((value, source))?;
        if !error.is_empty() {
            let value = make_js_error_with(&helpers.make_error, &OpError::new(error))?;
            return Err(ctx.throw(value));
        }
    }
    Ok(())
}

fn commit_op_functions<'js>(
    ctx: &Ctx<'js>,
    prepared: Vec<(&'static str, Function<'js>)>,
) -> rquickjs::Result<()> {
    if prepared.is_empty() {
        return Ok(());
    }
    let runtime: Object<'js> = ctx.globals().get("__thinpack")?;
    let ops: Object<'js> = runtime.get("ops")?;

    let mut previous = Vec::with_capacity(prepared.len());
    for (name, _) in &prepared {
        let existed = ops.contains_key(*name)?;
        let value = existed
            .then(|| ops.get::<_, Value<'js>>(*name))
            .transpose()?;
        previous.push((*name, existed, value));
    }

    for (applied, (name, function)) in prepared.into_iter().enumerate() {
        if let Err(error) = ops.set(name, function) {
            for (name, existed, value) in previous.into_iter().take(applied).rev() {
                let _ = if existed {
                    ops.set(name, value.expect("captured existing property"))
                } else {
                    ops.remove(name)
                };
            }
            return Err(error);
        }
    }
    Ok(())
}

type PromiseControl = fn(&OpDispatcher, PromiseId) -> bool;

fn promise_control<'js>(
    ctx: &Ctx<'js>,
    dispatcher: &Rc<RefCell<Option<OpDispatcher>>>,
    control: PromiseControl,
) -> rquickjs::Result<Function<'js>> {
    let dispatcher = Rc::clone(dispatcher);
    Function::new(ctx.clone(), move |promise_id: f64| -> bool {
        let Some(dispatcher) = dispatcher.borrow().clone() else {
            return false;
        };
        js_u32_from_f64(promise_id).is_some_and(|id| control(&dispatcher, PromiseId(id)))
    })
}

fn install_promise_bridge(
    ctx: &Ctx<'_>,
    dispatcher: &Rc<RefCell<Option<OpDispatcher>>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;
    let controls: [(&str, PromiseControl); 3] = [
        ("cancelPromise", OpDispatcher::cancel_promise),
        ("refPromise", OpDispatcher::ref_promise),
        ("unrefPromise", OpDispatcher::unref_promise),
    ];
    for (name, control) in controls {
        helpers.set(name, promise_control(ctx, dispatcher, control)?)?;
    }
    Ok(())
}

pub(crate) enum ConversionError {
    Unsupported(String),
    QuickJs(rquickjs::Error),
}

impl From<rquickjs::Error> for ConversionError {
    fn from(error: rquickjs::Error) -> Self {
        Self::QuickJs(error)
    }
}

fn map_conversion_error(ctx: &Ctx<'_>, error: ConversionError) -> RQuickJsError {
    match error {
        ConversionError::Unsupported(message) => RQuickJsError::UnsupportedValue(message),
        ConversionError::QuickJs(error) => map_engine_error(ctx, error),
    }
}

fn convert_args<'js>(
    values: Vec<Value<'js>>,
    mutable_buffer_mask: u64,
    helpers: &OpHelpers<'js>,
) -> Result<(Vec<OpValue>, Vec<MutableView<'js>>), ConversionError> {
    let mut args = Vec::with_capacity(values.len());
    let mut mutable_views = Vec::new();
    let mut mask = mutable_buffer_mask;
    for value in values {
        if mask & 1 != 0 {
            let bytes = mutable_view_bytes(&value, helpers)?;
            let cell = Rc::new(RefCell::new(bytes));
            mutable_views.push(MutableView {
                value,
                bytes: Rc::clone(&cell),
            });
            args.push(OpValue::MutableBytes(cell));
        } else {
            args.push(js_value_to_op_value_with(value, Some(helpers))?);
        }
        mask >>= 1;
    }
    Ok((args, mutable_views))
}

fn value_as_object<'a, 'js>(value: &'a Value<'js>) -> Option<&'a Object<'js>> {
    if !value.is_object() {
        return None;
    }
    // SAFETY: `is_object` verifies the value tag is `JS_TAG_OBJECT`; `ref_object`
    // only reinterprets the same value representation as an `Object`.
    Some(unsafe { value.ref_object() })
}

/// Returns a raw pointer to an `ArrayBuffer`'s bytes without copying.
///
/// Returns `None` for detached buffers, clearing any `QuickJS` exception raised
/// while checking the buffer.
fn array_buffer_raw(value: &Value<'_>) -> Option<NonNull<[u8]>> {
    let ctx = value.ctx();
    let mut len = MaybeUninit::<qjs::size_t>::uninit();
    // SAFETY: `JS_GetArrayBuffer` returns the backing store pointer and length for
    // an ArrayBuffer value, or throws for a detached buffer; it never runs JavaScript.
    let ptr =
        unsafe { qjs::JS_GetArrayBuffer(ctx.as_raw().as_ptr(), len.as_mut_ptr(), value.as_raw()) };
    // SAFETY: `JS_GetArrayBuffer` writes `len` on both success and failure.
    let len = usize::try_from(unsafe { len.assume_init() }).ok()?;
    if ptr.is_null() {
        if ctx.has_exception() {
            let _ = ctx.catch();
            return None;
        }
        return (len == 0).then(|| NonNull::slice_from_raw_parts(NonNull::dangling(), 0));
    }
    Some(NonNull::slice_from_raw_parts(NonNull::new(ptr)?, len))
}

fn typed_array_enum_i32(value: qjs::JSTypedArrayEnum) -> i32 {
    i32::try_from(i64::from(value)).unwrap_or(-1)
}

fn is_uint8_array_type(array_type: i32) -> bool {
    array_type == typed_array_enum_i32(qjs::JSTypedArrayEnum_JS_TYPED_ARRAY_UINT8)
}

/// Returns a raw pointer to a typed array's bytes without copying.
///
/// `array_type` must be the non-negative class value `JS_GetTypedArrayType`
/// returned for `value`. Returns `None` for detached or out-of-bounds views,
/// clearing any `QuickJS` exception raised while checking the view.
fn typed_array_raw_with_type(value: &Value<'_>, array_type: i32) -> Option<NonNull<[u8]>> {
    let ctx = value.ctx();
    let ctx_ptr = ctx.as_raw().as_ptr();
    if is_uint8_array_type(array_type)
        || array_type == typed_array_enum_i32(qjs::JSTypedArrayEnum_JS_TYPED_ARRAY_UINT8C)
    {
        let mut len = MaybeUninit::<qjs::size_t>::uninit();
        // SAFETY: `value` is a typed array in `ctx`; `JS_GetUint8Array` either
        // throws for a detached/out-of-bounds view or returns a pointer into the
        // live backing store and writes its byte length to `len`.
        let ptr = unsafe { qjs::JS_GetUint8Array(ctx_ptr, len.as_mut_ptr(), value.as_raw()) };
        // SAFETY: `JS_GetUint8Array` writes `len` on both success and failure.
        let len = usize::try_from(unsafe { len.assume_init() }).ok()?;
        if ptr.is_null() {
            if ctx.has_exception() {
                let _ = ctx.catch();
                return None;
            }
            return (len == 0).then(|| NonNull::slice_from_raw_parts(NonNull::dangling(), 0));
        }
        return Some(NonNull::slice_from_raw_parts(NonNull::new(ptr)?, len));
    }

    let mut offset = MaybeUninit::<qjs::size_t>::uninit();
    let mut len = MaybeUninit::<qjs::size_t>::uninit();
    // SAFETY: `value` is a typed array in `ctx`; `JS_GetTypedArrayBuffer` returns
    // an owned ArrayBuffer value or throws for a detached/out-of-bounds view.
    let buffer = unsafe {
        qjs::JS_GetTypedArrayBuffer(
            ctx_ptr,
            value.as_raw(),
            offset.as_mut_ptr(),
            len.as_mut_ptr(),
            std::ptr::null_mut(),
        )
    };
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only reads the tag of `buffer`.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(buffer) } == qjs::JS_TAG_EXCEPTION {
        let _ = ctx.catch();
        return None;
    }
    let mut buffer_len = MaybeUninit::<qjs::size_t>::uninit();
    // SAFETY: `buffer` is an owned ArrayBuffer value in `ctx`; fetching its current
    // backing store does not run JavaScript.
    let data = unsafe { qjs::JS_GetArrayBuffer(ctx_ptr, buffer_len.as_mut_ptr(), buffer) };
    // SAFETY: the offsets are initialized by the successful `JS_GetTypedArrayBuffer`
    // call and the buffer length is initialized by `JS_GetArrayBuffer`.
    let (offset, len, buffer_len) = unsafe {
        (
            offset.assume_init(),
            len.assume_init(),
            buffer_len.assume_init(),
        )
    };
    let result = if data.is_null() {
        if ctx.has_exception() {
            let _ = ctx.catch();
            None
        } else if len == 0 && buffer_len == 0 && offset == 0 {
            Some(NonNull::slice_from_raw_parts(NonNull::dangling(), 0))
        } else {
            None
        }
    } else {
        match (
            usize::try_from(offset).ok(),
            usize::try_from(len).ok(),
            usize::try_from(buffer_len).ok(),
        ) {
            (Some(offset), Some(len), Some(buffer_len))
                if offset.checked_add(len).is_some_and(|end| end <= buffer_len) =>
            {
                // SAFETY: `data` is non-null and the checked range lies within the buffer.
                NonNull::new(unsafe { data.add(offset) })
                    .map(|ptr| NonNull::slice_from_raw_parts(ptr, len))
            }
            _ => None,
        }
    };
    // SAFETY: `buffer` is an owned JSValue returned by `JS_GetTypedArrayBuffer`.
    unsafe { qjs::JS_FreeValue(ctx_ptr, buffer) };
    result
}

/// Returns a raw pointer to a `Uint8Array`'s bytes without copying.
///
/// Returns `None` for other values and for detached or out-of-bounds views,
/// clearing any `QuickJS` exception raised while checking the view.
fn uint8_array_raw(value: &Value<'_>) -> Option<NonNull<[u8]>> {
    if !value.is_object() {
        return None;
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the class of an object value.
    let array_type = unsafe { qjs::JS_GetTypedArrayType(value.as_raw()) };
    if !is_uint8_array_type(array_type) {
        return None;
    }
    typed_array_raw_with_type(value, array_type)
}

/// Returns a raw pointer to any typed array's bytes without copying.
///
/// Returns `None` for non-typed-array values and for detached or out-of-bounds
/// views, clearing any `QuickJS` exception raised while checking the view.
fn typed_array_raw(value: &Value<'_>) -> Option<NonNull<[u8]>> {
    if !value.is_object() {
        return None;
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the class of an object value.
    let array_type = unsafe { qjs::JS_GetTypedArrayType(value.as_raw()) };
    if array_type < 0 {
        return None;
    }
    typed_array_raw_with_type(value, array_type)
}

fn typed_array_bytes<'a>(value: &'a Value<'_>) -> Option<&'a [u8]> {
    let raw = typed_array_raw(value)?;
    // SAFETY: the backing store remains alive while `value` is borrowed; callers
    // copy from the slice before running any JavaScript.
    Some(unsafe { raw.as_ref() })
}

fn mutable_view_bytes<'js>(
    value: &Value<'js>,
    helpers: &OpHelpers<'js>,
) -> Result<Vec<u8>, ConversionError> {
    if let Some(bytes) = typed_array_bytes(value) {
        return Ok(bytes.to_vec());
    }
    let view: Value<'js> = helpers.array_buffer_view_bytes.call((value,))?;
    if view.is_null() || view.is_undefined() {
        return Err(ConversionError::Unsupported(
            "expected Uint8Array".to_owned(),
        ));
    }
    let typed = TypedArray::<u8>::from_value(view)?;
    // SAFETY: the bytes are copied into an owned Vec before any further JavaScript runs.
    unsafe { typed.as_bytes() }
        .map(<[u8]>::to_vec)
        .ok_or_else(|| ConversionError::Unsupported("detached ArrayBuffer view".to_owned()))
}

pub(crate) fn wtf8_to_string(bytes: &[u8]) -> String {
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
                if valid > 0
                    && let Ok(text) = std::str::from_utf8(&rest[..valid])
                {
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

pub(crate) fn js_string_to_rust(value: &JsString<'_>) -> rquickjs::Result<String> {
    js_string_into_rust(value.clone())
}

fn js_string_into_rust(value: JsString<'_>) -> rquickjs::Result<String> {
    let cstring = value.to_cstring()?;
    Ok(wtf8_to_string(cstring.as_bytes()))
}

pub(crate) fn js_value_to_op_value(value: Value<'_>) -> Result<OpValue, ConversionError> {
    js_value_to_op_value_with(value, None)
}

fn js_value_to_op_value_with<'js>(
    value: Value<'js>,
    helpers: Option<&OpHelpers<'js>>,
) -> Result<OpValue, ConversionError> {
    if value.is_undefined() {
        return Ok(OpValue::Void);
    }
    if value.is_null() {
        return Ok(OpValue::Null);
    }
    if let Some(value) = value.as_bool() {
        return Ok(OpValue::Bool(value));
    }
    if let Some(value) = value.as_number() {
        return Ok(OpValue::Number(value));
    }
    if value.is_string() {
        let string = value
            .try_into_string()
            .expect("string value converts to a JS string");
        return Ok(OpValue::Text(js_string_into_rust(string)?));
    }
    if value.is_big_int() {
        let text = if let Some(helpers) = helpers {
            big_int_to_string(value, &helpers.big_int_to_string)?
        } else {
            let ctx = value.ctx().clone();
            let to_string: Function<'js> = engine_helpers(&ctx)?.get("bigIntToString")?;
            big_int_to_string(value, &to_string)?
        };
        return Ok(OpValue::BigInt(text));
    }
    if value.is_array() {
        let array = value
            .try_into_array()
            .expect("array value converts to a JS array");
        let mut items = Vec::with_capacity(array.len());
        for item in array.iter::<Value<'_>>() {
            items.push(js_value_to_op_value_with(item?, helpers)?);
        }
        return Ok(OpValue::Array(items));
    }
    if let Some(object) = value_as_object(&value) {
        // SAFETY: `JS_IsArrayBuffer` only inspects the value's class without
        // throwing for non-ArrayBuffer objects.
        if unsafe { qjs::JS_IsArrayBuffer(value.as_raw()) } {
            let raw = array_buffer_raw(&value)
                .ok_or_else(|| ConversionError::Unsupported("detached ArrayBuffer".to_owned()))?;
            // SAFETY: the bytes are copied before any further JavaScript runs.
            let bytes = unsafe { raw.as_ref() }.to_vec();
            return Ok(OpValue::ArrayBuffer(bytes));
        }
        // SAFETY: `JS_GetTypedArrayType` only inspects the class of `value`.
        let array_type = unsafe { qjs::JS_GetTypedArrayType(value.as_raw()) };
        if array_type >= 0 {
            let is_u8 = is_uint8_array_type(array_type);
            let raw = typed_array_raw_with_type(&value, array_type).ok_or_else(|| {
                ConversionError::Unsupported(if is_u8 {
                    "detached Uint8Array".to_owned()
                } else {
                    "detached ArrayBuffer view".to_owned()
                })
            })?;
            // SAFETY: the bytes are copied before any further JavaScript runs.
            let bytes = unsafe { raw.as_ref() }.to_vec();
            return Ok(if is_u8 {
                OpValue::Bytes(bytes)
            } else {
                OpValue::ArrayBuffer(bytes)
            });
        }
        if is_plain_object(object) {
            let mut entries = Vec::new();
            for property in object.own_props::<String, Value<'_>>(Filter::default()) {
                let (key, item) = property?;
                entries.push((key, js_value_to_op_value_with(item, helpers)?));
            }
            return Ok(OpValue::Object(entries));
        }
        let view: Value<'js> = if let Some(helpers) = helpers {
            helpers.array_buffer_view_bytes.call((&value,))?
        } else {
            let ctx = value.ctx().clone();
            let to_bytes: Function<'js> = engine_helpers(&ctx)?.get("arrayBufferViewBytes")?;
            to_bytes.call((&value,))?
        };
        if !view.is_null() && !view.is_undefined() {
            let typed = TypedArray::<u8>::from_value(view)?;
            // SAFETY: the bytes are copied before any further JavaScript runs.
            return unsafe { typed.as_bytes() }
                .map(<[u8]>::to_vec)
                .map(OpValue::ArrayBuffer)
                .ok_or_else(|| {
                    ConversionError::Unsupported("detached ArrayBuffer view".to_owned())
                });
        }
    }

    Err(unsupported_value(&value))
}

fn unsupported_value(value: &Value<'_>) -> ConversionError {
    ConversionError::Unsupported(format!(
        "unsupported JavaScript value of type `{}`; expected undefined, null, \
         boolean, number, bigint, string, Uint8Array, ArrayBuffer, ArrayBuffer view, \
         array or plain object",
        describe_value_type(value)
    ))
}

fn is_plain_object(object: &Object<'_>) -> bool {
    object
        .get_prototype()
        .is_none_or(|prototype| prototype.get_prototype().is_none())
}

fn argument_error_to_js(ctx: &Ctx<'_>, error: ConversionError) -> rquickjs::Error {
    match error {
        ConversionError::Unsupported(message) => Exception::throw_type(ctx, &message),
        ConversionError::QuickJs(error) => error,
    }
}

pub(crate) fn op_value_to_js<'js>(ctx: &Ctx<'js>, value: OpValue) -> rquickjs::Result<Value<'js>> {
    op_value_to_js_with(ctx, value, None)
}

fn op_value_to_js_with<'js>(
    ctx: &Ctx<'js>,
    value: OpValue,
    helpers: Option<&OpHelpers<'js>>,
) -> rquickjs::Result<Value<'js>> {
    match value {
        OpValue::Void => Ok(Value::new_undefined(ctx.clone())),
        OpValue::Null => Ok(Value::new_null(ctx.clone())),
        OpValue::Bool(value) => Ok(Value::new_bool(ctx.clone(), value)),
        OpValue::Number(value) => {
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the value is checked to be an exact i32 before the cast"
            )]
            if value.fract() == 0.0
                && value >= f64::from(i32::MIN)
                && value <= f64::from(i32::MAX)
                && !(value == 0.0 && value.is_sign_negative())
            {
                Ok(Value::new_int(ctx.clone(), value as i32))
            } else {
                Ok(Value::new_number(ctx.clone(), value))
            }
        }
        OpValue::BigInt(text) => big_int_from_string(ctx, &text, helpers),
        OpValue::Text(text) => Ok(JsString::from_str(ctx.clone(), &text)?.into_value()),
        OpValue::Bytes(bytes) => Ok(TypedArray::<u8>::new(ctx.clone(), bytes)?.into_value()),
        OpValue::MutableBytes(bytes) => {
            let bytes = bytes.borrow();
            Ok(TypedArray::<u8>::new_copy(ctx.clone(), bytes.as_slice())?.into_value())
        }
        OpValue::ArrayBuffer(bytes) => Ok(ArrayBuffer::new(ctx.clone(), bytes)?.into_value()),
        OpValue::Array(items) => {
            let array = Array::new(ctx.clone())?;
            for (index, item) in items.into_iter().enumerate() {
                array.set(index, op_value_to_js_with(ctx, item, helpers)?)?;
            }
            Ok(array.into_value())
        }
        OpValue::Object(entries) => {
            let object = Object::new(ctx.clone())?;
            for (key, item) in entries {
                let item = op_value_to_js_with(ctx, item, helpers)?;
                object.prop(
                    key.as_str(),
                    Property::from(item).writable().enumerable().configurable(),
                )?;
            }
            Ok(object.into_value())
        }
        OpValue::Error(error) => helpers.map_or_else(
            || make_js_error(ctx, &error),
            |helpers| make_js_error_with(&helpers.make_error, &error),
        ),
    }
}

fn engine_helpers<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    ctx.globals().get("__engineCore")
}

fn big_int_to_string<'js>(
    value: Value<'js>,
    to_string: &Function<'js>,
) -> Result<String, ConversionError> {
    let text: JsString<'_> = to_string.call((value,))?;
    Ok(text.to_string()?)
}

fn big_int_from_string<'js>(
    ctx: &Ctx<'js>,
    text: &str,
    helpers: Option<&OpHelpers<'js>>,
) -> rquickjs::Result<Value<'js>> {
    if let Some(helpers) = helpers {
        return helpers.big_int_from_string.call((text,));
    }
    let from_string: Function<'js> = engine_helpers(ctx)?.get("bigIntFromString")?;
    from_string.call((text,))
}

fn error_property_arguments<'a>(
    properties: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<String> {
    let mut arguments = Vec::new();
    for (key, value) in properties {
        arguments.push(key.to_owned());
        arguments.push(value.to_owned());
    }
    arguments
}

fn make_js_error_with<'js>(
    make_error: &Function<'js>,
    error: &OpError,
) -> rquickjs::Result<Value<'js>> {
    make_error.call((
        error.name.as_str(),
        error.message.as_str(),
        error_property_arguments(
            error
                .properties
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        ),
    ))
}

fn make_js_error<'js>(ctx: &Ctx<'js>, error: &OpError) -> rquickjs::Result<Value<'js>> {
    let make_error: Function<'js> = engine_helpers(ctx)?.get("makeError")?;
    make_js_error_with(&make_error, error)
}

fn throw_op_error<'js>(
    ctx: &Ctx<'js>,
    error: &OpError,
    make_error: &Function<'js>,
) -> rquickjs::Result<Value<'js>> {
    let value = make_js_error_with(make_error, error)?;
    Err(ctx.throw(value))
}

fn resolve_promise_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &BridgeHelpers,
    promise: PromiseId,
    value: OpValue,
) -> rquickjs::Result<()> {
    if let OpValue::Error(error) = value {
        return reject_promise_in_ctx(ctx, bridge, promise, &error);
    }
    let resolve = bridge.resolve_promise(ctx)?;
    // Host-invoked ops have core promise ids but no JS promise stub; settlement
    // returns false for those and is intentionally ignored.
    let _: bool = resolve.call((promise.0, op_value_to_js(ctx, value)?))?;
    Ok(())
}

fn reject_promise_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &BridgeHelpers,
    promise: PromiseId,
    error: &OpError,
) -> rquickjs::Result<()> {
    let reject = bridge.reject_promise(ctx)?;
    let _: bool = reject.call((
        promise.0,
        error.name.as_str(),
        error.message.as_str(),
        error_property_arguments(
            error
                .properties
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        ),
    ))?;
    Ok(())
}

fn map_engine_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> RQuickJsError {
    if matches!(error, rquickjs::Error::Exception) {
        RQuickJsError::JsException(exception_details(&ctx.catch()))
    } else {
        RQuickJsError::Engine(error)
    }
}

pub(crate) fn exception_details(value: &Value<'_>) -> ExceptionInfo {
    let Some(exception) = value.as_exception() else {
        return ExceptionInfo::new("Error", thrown_value_message(value), None);
    };
    let name = exception
        .get::<_, Option<String>>("name")
        .ok()
        .flatten()
        .unwrap_or_else(|| "Error".to_owned());
    let properties = exception_properties(exception);
    ExceptionInfo::new(
        name,
        exception.message().unwrap_or_default(),
        exception.stack(),
    )
    .with_properties(properties)
}

fn exception_properties<'js>(exception: &Exception<'js>) -> Vec<(String, String)> {
    let object = exception.as_object();
    let ctx = object.ctx().clone();
    let mut properties = Vec::new();
    let mut seen = HashSet::new();
    if let Ok(symbol) = Symbol::new_global(ctx.clone(), "errorAdditionalPropertyKeys") {
        match object.get::<_, Value<'js>>(symbol.as_atom()) {
            Ok(keys_value) => {
                if let Some(keys) = keys_value.as_array() {
                    for index in 0..keys.len() {
                        let Ok(entry) = keys.get::<Value<'js>>(index) else {
                            let _ = ctx.catch();
                            continue;
                        };
                        let Some(key) = entry.as_string().and_then(|key| key.to_string().ok())
                        else {
                            continue;
                        };
                        if seen.contains(&key) {
                            continue;
                        }
                        if let Some(property_value) = own_property_string(&ctx, object, &key) {
                            seen.insert(key.clone());
                            properties.push((key, property_value));
                        }
                    }
                }
            }
            Err(_) => {
                let _ = ctx.catch();
            }
        }
    }
    if !seen.contains("code")
        && let Some(code) = string_property(&ctx, object, "code")
    {
        properties.push(("code".to_owned(), code));
    }
    properties
}

fn owns_string_property(object: &Object<'_>, name: &str) -> bool {
    object
        .own_keys::<String>(Filter::new().string())
        .filter_map(Result::ok)
        .any(|key| key == name)
}

fn own_property_value<'js>(ctx: &Ctx<'js>, object: &Object<'js>, name: &str) -> Option<Value<'js>> {
    if !owns_string_property(object, name) {
        return None;
    }
    let Ok(value) = object.get::<_, Value<'js>>(name) else {
        let _ = ctx.catch();
        return None;
    };
    Some(value)
}

fn own_property_string<'js>(ctx: &Ctx<'js>, object: &Object<'js>, name: &str) -> Option<String> {
    let value = own_property_value(ctx, object, name)?;
    if value.is_undefined() || value.is_null() {
        return None;
    }
    let Ok(value) = Coerced::<std::string::String>::from_js(ctx, value) else {
        let _ = ctx.catch();
        return None;
    };
    Some(value.0)
}

fn string_property<'js>(ctx: &Ctx<'js>, object: &Object<'js>, name: &str) -> Option<String> {
    let Ok(value) = object.get::<_, Value<'js>>(name) else {
        let _ = ctx.catch();
        return None;
    };
    value.as_string().and_then(|value| value.to_string().ok())
}

fn thrown_value_message(value: &Value<'_>) -> String {
    if let Some(value) = value.as_string() {
        return value
            .to_string()
            .unwrap_or_else(|_| "<invalid UTF-8 string>".to_owned());
    }
    if let Some(value) = value.as_number() {
        return value.to_string();
    }
    if let Some(value) = value.as_bool() {
        return value.to_string();
    }
    if value.is_null() {
        return "null".to_owned();
    }
    if value.is_undefined() {
        return "undefined".to_owned();
    }
    format!(
        "thrown JavaScript value of type `{}`",
        describe_value_type(value)
    )
}

fn describe_value_type(value: &Value<'_>) -> &'static str {
    match value.type_name() {
        "bool" => "boolean",
        "int" | "float" => "number",
        "big_int" => "bigint",
        "constructor" | "function" => "function",
        "exception" | "proxy" => "object",
        other => other,
    }
}
