//! Native `rquickjs` backend for the engine-agnostic `thinpack-engine` core seam.
//!
//! The crate implements [`EngineBackend`] on top of `rquickjs` 0.15 with a single
//! runtime/context, an explicit internal `__thinpack.ops` op installation path with atomic
//! batch installation, promise stubs keyed by core-allocated [`PromiseId`]s, hidden JS
//! promise lifecycle helpers, job draining, and exception reporting. Thinpack targets
//! Node.js; the bootstrap adds no public `Deno` global or Deno compatibility layer.
//! The backend implements the shared JavaScript-visible composition contract documented
//! on [`thinpack_engine::EngineBackend`] (hidden non-enumerable
//! `globalThis.__thinpack.ops` namespace, hidden promise lifecycle controls and
//! Node-style timer/immediate globals) and runs the `thinpack-engine-contract` suite in
//! its tests.
//!
//! Module state is held in an in-memory registry shared with `rquickjs`'s loader, and the
//! bootstrap installs Node-style timer/immediate globals backed by a backend-owned timer
//! store.
//!
//! Value mapping at the op boundary:
//!
//! - JS `undefined` maps to [`OpValue::Void`], `null` maps to [`OpValue::Null`],
//!   booleans/numbers/strings map directly, and `bigint` maps to
//!   [`OpValue::BigInt`] as an exact base-10 string. `Uint8Array` maps to
//!   [`OpValue::Bytes`]; `ArrayBuffer` maps to [`OpValue::ArrayBuffer`] copied bytes;
//!   `DataView` and other `ArrayBuffer` views map to copied [`OpValue::ArrayBuffer`]
//!   bytes with the view's byte offset and length preserved. Plain objects, arrays,
//!   symbols, functions and promises are unsupported and throw a `TypeError`.
//! - [`OpValue::Void`], `Null`, `Bool`, `Number`, `BigInt`, `Text`, `Bytes` and
//!   `ArrayBuffer` convert to JavaScript `undefined`, `null`, booleans, numbers,
//!   bigints, strings, `Uint8Array` and `ArrayBuffer` respectively. `BigInt` strings
//!   are parsed by JavaScript `BigInt`, so malformed strings surface as a JS
//!   `SyntaxError`; all values are copied across the boundary.
//!   [`OpValue::Error`] becomes a JavaScript error preserving its name/class and
//!   message: thrown from a sync op call or used to reject an async Promise.
//! - `eval_script` uses the same JS-to-`OpValue` mapping; unsupported script results
//!   surface as [`RQuickJsError::UnsupportedValue`]. JavaScript exceptions from script
//!   evaluation, op callbacks and queued jobs surface as
//!   [`RQuickJsError::JsException`] carrying thinpack-engine [`ExceptionInfo`] with name,
//!   message and stack when available; [`thinpack_engine::CoreError::exception`] exposes the
//!   same structured info through the core error.
//! - Each JS promise created for an async/lazy op carries its core [`PromiseId`] on a
//!   hidden non-enumerable symbol. Hidden `__thinpack.cancelPromise(promise)`,
//!   `__thinpack.refPromise(promise)` and `__thinpack.unrefPromise(promise)` helpers
//!   bridge to the shared dispatcher: cancellation drops the pending future, queues
//!   `AbortError` for the core flush after the backend call returns, and rejects the real
//!   JS promise; ref/unref update core loop liveness. Operations on unknown, settled or
//!   already-canceled promises return `false`.
//! - Promises allocated by host `RuntimeCore::invoke` calls have no JS-side stub; their
//!   settlements are still observable by the host through
//!   `RuntimeCore::take_promise_result`, and `RuntimeCore::cancel_promise` drops the
//!   driver future and rejects the promise with `AbortError`.
//! - The backend installs rquickjs's host promise rejection tracker and reports the
//!   current unhandled rejections as engine-neutral [`ExceptionInfo`] snapshots through
//!   [`EngineBackend::unhandled_rejections`]. Rejections that are later handled are
//!   removed from the snapshot.
//! - Registered modules live in an in-memory source map shared with a minimal
//!   `rquickjs::loader` resolver/loader. Relative specifiers resolve against the
//!   importing module's directory, absolute specifiers stay rooted and bare specifiers
//!   are treated as root specifiers; path normalization rejects escapes above the root.
//!   No filesystem or host module callbacks are involved. Root modules are declared and
//!   evaluated with `Module::declare`/`Module::eval`, while modules already loaded as
//!   static dependencies are retrieved through `Module::import` so `QuickJS`'s module
//!   cache executes each module once. Evaluation promises are observed through
//!   `__engineCore.trackModule` callbacks, updating `ModuleStatus` to `Evaluated` or
//!   `Rejected(ExceptionInfo)`; static and dynamic imports both go through the loader.
//! - The bootstrap installs Node-style timer globals: `setTimeout`/`clearTimeout`,
//!   `setInterval`/`clearInterval` and `setImmediate`/`clearImmediate`, including basic
//!   extra callback arguments and handle methods `ref`, `unref`, `hasRef` and
//!   `refresh` (timers only). Scheduling metadata lives in a backend-owned
//!   `Rc<RefCell<TimerStore>>`; callbacks stay in a JS-side Map and are invoked through
//!   a hidden bridge so no non-`'static` rquickjs handles are stored in Rust. Delays
//!   below 1 (including zero and non-finite values) are clamped to 1ms, repeating
//!   intervals reschedule relative to callback time, and each due timer/immediate
//!   callback returns to the core so jobs/microtasks drain after it. Callback
//!   exceptions surface through `RQuickJsError::JsException`; the failed timer is
//!   removed before the error propagates. Full Node timer coercion warnings,
//!   `process.nextTick`, `AsyncLocalStorage` propagation and numeric `Timeout` coercion are
//!   not implemented.

#![deny(missing_docs)]

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

use rquickjs::function::Rest;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::promise::PromiseState;
use rquickjs::{
    ArrayBuffer, Ctx, Exception, Function, Module, Object, Promise, Runtime, String as JsString,
    TypedArray, Value,
};
use thinpack_engine::{
    EngineBackend, EngineError, ExceptionInfo, InstalledOp, ModuleStatus, OpDispatcher, OpError,
    OpOutcome, OpValue, PromiseId,
};

const BOOTSTRAP: &str = r#"
(() => {
  const stubs = new Map();
  const timerCallbacks = new Map();
  const promiseIdSymbol = Symbol("thinpack.promiseId");
  const timerIdSymbol = Symbol("thinpack.timerId");
  const timerKindSymbol = Symbol("thinpack.timerKind");
  const TIMEOUT_TIMER = 0;
  const INTERVAL_TIMER = 1;
  const IMMEDIATE_TIMER = 2;
  const BigIntCtor = BigInt;
  const NumberCtor = Number;
  const StringCtor = String;
  const TypeErrorCtor = TypeError;
  const Uint8ArrayCtor = Uint8Array;
  const arrayBufferIsView = ArrayBuffer.isView;
  const numberIsFinite = Number.isFinite;
  const mathFloor = Math.floor;
  const builtinErrors = new Map([
    ["Error", Error],
    ["EvalError", EvalError],
    ["RangeError", RangeError],
    ["ReferenceError", ReferenceError],
    ["SyntaxError", SyntaxError],
    ["TypeError", TypeError],
    ["URIError", URIError],
  ]);
  const makeError = (name, message) => {
    const Ctor = builtinErrors.get(name);
    if (Ctor !== undefined) {
      return new Ctor(message);
    }
    const error = new Error(message);
    error.name = name;
    return error;
  };

  const core = {
    createPromise(id) {
      let resolve;
      let reject;
      const promise = new Promise((res, rej) => {
        resolve = res;
        reject = rej;
      });
      Object.defineProperty(promise, promiseIdSymbol, {
        value: id,
        writable: false,
        configurable: false,
        enumerable: false,
      });
      stubs.set(id, { resolve, reject });
      return promise;
    },
    resolvePromise(id, value) {
      const stub = stubs.get(id);
      if (stub === undefined) {
        return false;
      }
      stubs.delete(id);
      stub.resolve(value);
      return true;
    },
    rejectPromise(id, name, message) {
      const stub = stubs.get(id);
      if (stub === undefined) {
        return false;
      }
      stubs.delete(id);
      stub.reject(makeError(name, message));
      return true;
    },
    moduleEvaluated() {},
    moduleRejected() {},
    trackModule(specifier, promise) {
      promise.then(
        () => {
          core.moduleEvaluated(specifier);
        },
        (reason) => {
          core.moduleRejected(specifier, reason);
        },
      );
    },
    invokeTimer(id, repeating) {
      const entry = timerCallbacks.get(id);
      if (entry === undefined) {
        return false;
      }
      if (!repeating) {
        timerCallbacks.delete(id);
      }
      try {
        entry.callback.apply(entry.handle, entry.args);
      } catch (error) {
        timerCallbacks.delete(id);
        throw error;
      }
      return true;
    },
    makeError,
    bigIntToString(value) {
      return StringCtor(value);
    },
    bigIntFromString(text) {
      return BigIntCtor(text);
    },
    arrayBufferViewBytes(value) {
      if (!arrayBufferIsView(value)) {
        return null;
      }
      return new Uint8ArrayCtor(
        value.buffer,
        value.byteOffset,
        value.byteLength,
      );
    },
  };

  Object.defineProperty(globalThis, "__engineCore", {
    value: core,
    writable: false,
    configurable: false,
    enumerable: false,
  });

  const promiseIdOf = (promise) => {
    if (
      promise === null ||
      (typeof promise !== "object" && typeof promise !== "function")
    ) {
      return null;
    }
    const id = promise[promiseIdSymbol];
    return typeof id === "number" ? id : null;
  };

  const thinpack = { ops: {} };
  const defineHidden = (name, value) => {
    Object.defineProperty(thinpack, name, {
      value,
      writable: false,
      configurable: false,
      enumerable: false,
    });
  };
  defineHidden("cancelPromise", (promise) => {
    const id = promiseIdOf(promise);
    return id === null ? false : core.cancelPromise(id);
  });
  defineHidden("refPromise", (promise) => {
    const id = promiseIdOf(promise);
    return id === null ? false : core.refPromise(id);
  });
  defineHidden("unrefPromise", (promise) => {
    const id = promiseIdOf(promise);
    return id === null ? false : core.unrefPromise(id);
  });

  const normalizeTimerDelay = (value) => {
    const number = NumberCtor(value);
    if (!numberIsFinite(number) || number < 1) {
      return 1;
    }
    if (number > 2147483647) {
      return 2147483647;
    }
    return mathFloor(number);
  };

  const timerHandlePrototype = {
    ref() {
      core.setTimerRef(this[timerIdSymbol], true);
      return this;
    },
    unref() {
      core.setTimerRef(this[timerIdSymbol], false);
      return this;
    },
    hasRef() {
      return core.timerHasRef(this[timerIdSymbol]);
    },
    refresh() {
      core.refreshTimer(this[timerIdSymbol]);
      return this;
    },
  };

  const immediateHandlePrototype = {
    ref() {
      core.setTimerRef(this[timerIdSymbol], true);
      return this;
    },
    unref() {
      core.setTimerRef(this[timerIdSymbol], false);
      return this;
    },
    hasRef() {
      return core.timerHasRef(this[timerIdSymbol]);
    },
  };

  const makeTimerHandle = (id, kind) => {
    const handle = Object.create(
      kind === IMMEDIATE_TIMER ? immediateHandlePrototype : timerHandlePrototype,
    );
    Object.defineProperty(handle, timerIdSymbol, {
      value: id,
      writable: false,
      configurable: false,
      enumerable: false,
    });
    Object.defineProperty(handle, timerKindSymbol, {
      value: kind,
      writable: false,
      configurable: false,
      enumerable: false,
    });
    return handle;
  };

  const scheduleTimer = (kind, callback, delay, args) => {
    if (typeof callback !== "function") {
      throw new TypeErrorCtor("Callback must be a function");
    }
    const id = core.scheduleTimer(kind, delay, true);
    const handle = makeTimerHandle(id, kind);
    timerCallbacks.set(id, { callback, args, handle });
    return handle;
  };

  const clearTimerHandle = (handle, expectedImmediate) => {
    if (
      handle === null ||
      (typeof handle !== "object" && typeof handle !== "function")
    ) {
      return;
    }
    const id = handle[timerIdSymbol];
    if (typeof id !== "number") {
      return;
    }
    const isImmediate = handle[timerKindSymbol] === IMMEDIATE_TIMER;
    if (isImmediate !== expectedImmediate) {
      return;
    }
    timerCallbacks.delete(id);
    core.clearTimer(id);
  };

  globalThis.setTimeout = (callback, delay = 0, ...args) =>
    scheduleTimer(TIMEOUT_TIMER, callback, normalizeTimerDelay(delay), args);
  globalThis.setInterval = (callback, delay = 0, ...args) =>
    scheduleTimer(INTERVAL_TIMER, callback, normalizeTimerDelay(delay), args);
  globalThis.setImmediate = (callback, ...args) =>
    scheduleTimer(IMMEDIATE_TIMER, callback, 0, args);
  globalThis.clearTimeout = (handle) => {
    clearTimerHandle(handle, false);
  };
  globalThis.clearInterval = (handle) => {
    clearTimerHandle(handle, false);
  };
  globalThis.clearImmediate = (handle) => {
    clearTimerHandle(handle, true);
  };

  Object.defineProperty(globalThis, "__thinpack", {
    value: thinpack,
    writable: false,
    configurable: false,
    enumerable: false,
  });
})();
"#;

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
            Self::UnsupportedValue(message) => {
                write!(f, "unsupported JavaScript value: {message}")
            }
            Self::UnknownModule(specifier) => {
                write!(f, "module `{specifier}` is not registered")
            }
            #[cfg(test)]
            Self::InstallFailure(index) => {
                write!(f, "injected op installation failure at index {index}")
            }
        }
    }
}

impl std::error::Error for RQuickJsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Engine(error) => Some(error),
            _ => None,
        }
    }
}

impl EngineError for RQuickJsError {
    fn exception(&self) -> Option<&ExceptionInfo> {
        match self {
            Self::JsException(exception) => Some(exception),
            Self::Engine(_) | Self::UnsupportedValue(_) | Self::UnknownModule(_) => None,
            #[cfg(test)]
            Self::InstallFailure(_) => None,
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

    fn mark_handled(&mut self, key: u64) {
        self.entries.retain(|(entry, _)| *entry != key);
    }

    fn snapshot(&self) -> Vec<ExceptionInfo> {
        self.entries
            .iter()
            .map(|(_, exception)| exception.clone())
            .collect()
    }
}

/// Registered module sources, evaluation status and `QuickJS` declaration cache.
#[derive(Default)]
struct ModuleStore {
    sources: HashMap<String, String>,
    statuses: HashMap<String, ModuleStatus>,
    declared: HashSet<String>,
}

impl ModuleStore {
    fn register_source(&mut self, specifier: &str, source: &str) {
        self.sources.insert(specifier.to_owned(), source.to_owned());
        self.statuses
            .insert(specifier.to_owned(), ModuleStatus::Pending);
    }

    fn source(&self, specifier: &str) -> Option<String> {
        self.sources.get(specifier).cloned()
    }

    fn contains_source(&self, specifier: &str) -> bool {
        self.sources.contains_key(specifier)
    }

    fn is_declared(&self, specifier: &str) -> bool {
        self.declared.contains(specifier)
    }

    fn mark_declared(&mut self, specifier: &str) {
        self.declared.insert(specifier.to_owned());
    }

    fn set_status(&mut self, specifier: &str, status: ModuleStatus) {
        self.statuses.insert(specifier.to_owned(), status);
    }

    fn status(&self, specifier: &str) -> ModuleStatus {
        self.statuses
            .get(specifier)
            .cloned()
            .unwrap_or(ModuleStatus::Pending)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimerKind {
    Timeout,
    Interval,
    Immediate,
}

impl TimerKind {
    const fn from_code(code: u32) -> Option<Self> {
        match code {
            0 => Some(Self::Timeout),
            1 => Some(Self::Interval),
            2 => Some(Self::Immediate),
            _ => None,
        }
    }
}

struct TimerEntry {
    kind: TimerKind,
    delay: Duration,
    due: Option<Instant>,
    refed: bool,
}

/// Engine-side timer and immediate schedule shared with bootstrap bridge closures.
///
/// Callbacks stay in the JS-side Map; this store owns only scheduling metadata so no
/// non-`'static` rquickjs handle is retained in Rust. Holding the borrow only for
/// metadata transitions keeps callback re-entry into `clearTimeout`/`refresh` safe.
#[derive(Default)]
struct TimerStore {
    next_id: u32,
    timers: HashMap<u32, TimerEntry>,
    immediates: VecDeque<u32>,
}

impl TimerStore {
    fn schedule(&mut self, kind: TimerKind, delay_ms: u32, refed: bool) -> u32 {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("timer id space exhausted");
        let delay = Duration::from_millis(u64::from(delay_ms));
        let entry = match kind {
            TimerKind::Timeout | TimerKind::Interval => TimerEntry {
                kind,
                delay,
                due: Some(Instant::now() + delay),
                refed,
            },
            TimerKind::Immediate => TimerEntry {
                kind,
                delay: Duration::ZERO,
                due: None,
                refed,
            },
        };
        self.timers.insert(id, entry);
        if kind == TimerKind::Immediate {
            self.immediates.push_back(id);
        }
        id
    }

    fn clear(&mut self, id: u32) -> bool {
        match self.timers.remove(&id) {
            Some(entry) => {
                if entry.kind == TimerKind::Immediate {
                    self.immediates.retain(|queued| *queued != id);
                }
                true
            }
            None => false,
        }
    }

    fn set_refed(&mut self, id: u32, refed: bool) -> bool {
        match self.timers.get_mut(&id) {
            Some(entry) => {
                entry.refed = refed;
                true
            }
            None => false,
        }
    }

    fn has_ref(&self, id: u32) -> bool {
        self.timers.get(&id).is_some_and(|entry| entry.refed)
    }

    fn refresh(&mut self, id: u32) -> bool {
        let Some(entry) = self.timers.get_mut(&id) else {
            return false;
        };
        match entry.kind {
            TimerKind::Timeout | TimerKind::Interval => {
                entry.due = Some(Instant::now() + entry.delay);
                true
            }
            TimerKind::Immediate => false,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.timers.values().filter_map(|entry| entry.due).min()
    }

    fn has_refed(&self) -> bool {
        self.timers.values().any(|entry| entry.refed)
    }

    fn take_due_timer(&mut self, now: Instant) -> Option<(u32, bool)> {
        let (id, _) = self
            .timers
            .iter()
            .filter_map(|(id, entry)| {
                let due = entry.due?;
                (due <= now).then_some((*id, due))
            })
            .min_by_key(|(id, due)| (*due, *id))?;
        let repeating = match self.timers.get(&id)?.kind {
            TimerKind::Timeout => false,
            TimerKind::Interval => true,
            TimerKind::Immediate => return None,
        };
        if repeating {
            let delay = self.timers.get(&id)?.delay;
            let entry = self.timers.get_mut(&id)?;
            let base = Instant::now().max(now);
            entry.due = Some(base + delay);
        } else {
            self.timers.remove(&id);
        }
        Some((id, repeating))
    }

    fn take_immediate(&mut self) -> Option<u32> {
        while let Some(id) = self.immediates.pop_front() {
            if let Some(entry) = self.timers.get(&id)
                && entry.kind == TimerKind::Immediate
            {
                self.timers.remove(&id);
                return Some(id);
            }
        }
        None
    }
}

/// Resolves static and dynamic import specifiers against the registered module map.
struct RegisteredResolver {
    modules: Rc<RefCell<ModuleStore>>,
}

impl Resolver for RegisteredResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        let specifier = resolve_specifier(base, name).ok_or_else(|| {
            rquickjs::Error::new_resolving_message(
                base,
                name,
                "module specifier escapes the module root",
            )
        })?;
        if self.modules.borrow().contains_source(&specifier) {
            Ok(specifier)
        } else {
            Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                format!("module `{specifier}` is not registered"),
            ))
        }
    }
}

/// Loads registered module sources into `QuickJS` as declared modules.
struct RegisteredLoader {
    modules: Rc<RefCell<ModuleStore>>,
}

impl Loader for RegisteredLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let source = self.modules.borrow().source(name).ok_or_else(|| {
            rquickjs::Error::new_loading_message(name, "module is not registered")
        })?;
        let module = Module::declare(ctx.clone(), name, source)?;
        self.modules.borrow_mut().mark_declared(name);
        Ok(module)
    }
}

fn is_relative_specifier(specifier: &str) -> bool {
    specifier == "."
        || specifier == ".."
        || specifier.starts_with("./")
        || specifier.starts_with("../")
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
    let mut normalized = String::new();
    if absolute {
        normalized.push('/');
    }
    normalized.push_str(&segments.join("/"));
    if normalized.is_empty() {
        normalized.push('.');
    }
    Some(normalized)
}

/// Engine state owned by [`thinpack_engine::RuntimeCore`].
pub struct RQuickJsRuntime {
    runtime: Runtime,
    context: rquickjs::Context,
    unhandled_rejections: Rc<RefCell<RejectionState>>,
    modules: Rc<RefCell<ModuleStore>>,
    timers: Rc<RefCell<TimerStore>>,
    dispatcher: Rc<RefCell<Option<OpDispatcher>>>,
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
        {
            let tracked = Rc::clone(&unhandled_rejections);
            runtime.set_host_promise_rejection_tracker(Some(Box::new(
                move |_ctx, promise, reason, is_handled| {
                    let key = promise_key(&promise);
                    if is_handled {
                        tracked.borrow_mut().mark_handled(key);
                    } else {
                        let exception = exception_details(&reason);
                        tracked.borrow_mut().record_unhandled(key, exception);
                    }
                },
            )));
        }
        let modules = Rc::new(RefCell::new(ModuleStore::default()));
        let timers = Rc::new(RefCell::new(TimerStore::default()));
        let dispatcher = Rc::new(RefCell::new(None));
        runtime.set_loader(
            RegisteredResolver {
                modules: Rc::clone(&modules),
            },
            RegisteredLoader {
                modules: Rc::clone(&modules),
            },
        );
        let context = rquickjs::Context::full(&runtime).map_err(RQuickJsError::Engine)?;
        context.with(|ctx| {
            ctx.eval::<(), _>(BOOTSTRAP)
                .map_err(|error| map_engine_error(&ctx, error))?;
            install_promise_bridge(&ctx, Rc::clone(&dispatcher))
                .map_err(|error| map_engine_error(&ctx, error))?;
            install_module_hooks(&ctx, Rc::clone(&modules))
                .map_err(|error| map_engine_error(&ctx, error))?;
            install_timer_bridge(&ctx, Rc::clone(&timers))
                .map_err(|error| map_engine_error(&ctx, error))
        })?;
        Ok(RQuickJsRuntime {
            runtime,
            context,
            unhandled_rejections,
            modules,
            timers,
            dispatcher,
        })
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
        runtime
            .context
            .with(|ctx| match ctx.eval::<Value<'_>, _>(source) {
                Ok(value) => js_value_to_op_value(value).map_err(|error| match error {
                    ConversionError::Unsupported(message) => {
                        RQuickJsError::UnsupportedValue(message)
                    }
                    ConversionError::QuickJs(error) => map_engine_error(&ctx, error),
                }),
                Err(error) => Err(map_engine_error(&ctx, error)),
            })
    }

    fn register_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
        source: &str,
    ) -> Result<(), Self::Error> {
        runtime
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
        let modules = Rc::clone(&runtime.modules);
        runtime
            .context
            .with(|ctx| evaluate_module_in_ctx(&ctx, &modules, specifier))
    }

    fn module_status(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<ModuleStatus, Self::Error> {
        Ok(runtime.modules.borrow().status(specifier))
    }

    fn resolve_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        value: OpValue,
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            resolve_promise_in_ctx(&ctx, promise, value)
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
            reject_promise_in_ctx(&ctx, promise, &error)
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
        })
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
    modules: Rc<RefCell<ModuleStore>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;

    let evaluated_modules = Rc::clone(&modules);
    let on_evaluated = Function::new(ctx.clone(), move |specifier: String| {
        evaluated_modules
            .borrow_mut()
            .set_status(&specifier, ModuleStatus::Evaluated);
    })?;

    let rejected_modules = modules;
    let on_rejected = Function::new(ctx.clone(), move |specifier: String, reason: Value<'js>| {
        let exception = exception_details(&reason);
        rejected_modules
            .borrow_mut()
            .set_status(&specifier, ModuleStatus::Rejected(exception));
    })?;

    helpers.set("moduleEvaluated", on_evaluated)?;
    helpers.set("moduleRejected", on_rejected)?;
    Ok(())
}

fn install_timer_bridge<'js>(
    ctx: &Ctx<'js>,
    timers: Rc<RefCell<TimerStore>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;

    let schedule_timers = Rc::clone(&timers);
    let schedule = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, kind: u32, delay_ms: u32, refed: bool| -> rquickjs::Result<u32> {
            let Some(kind) = TimerKind::from_code(kind) else {
                return Err(Exception::throw_type(&call_ctx, "invalid timer kind"));
            };
            Ok(schedule_timers.borrow_mut().schedule(kind, delay_ms, refed))
        },
    )?;

    let clear_timers = Rc::clone(&timers);
    let clear = Function::new(ctx.clone(), move |id: f64| -> bool {
        timer_id_from_js(id).is_some_and(|id| clear_timers.borrow_mut().clear(id))
    })?;

    let ref_timers = Rc::clone(&timers);
    let set_ref = Function::new(ctx.clone(), move |id: f64, refed: bool| -> bool {
        timer_id_from_js(id).is_some_and(|id| ref_timers.borrow_mut().set_refed(id, refed))
    })?;

    let has_ref_timers = Rc::clone(&timers);
    let has_ref = Function::new(ctx.clone(), move |id: f64| -> bool {
        timer_id_from_js(id).is_some_and(|id| has_ref_timers.borrow().has_ref(id))
    })?;

    let refresh_timers = timers;
    let refresh = Function::new(ctx.clone(), move |id: f64| -> bool {
        timer_id_from_js(id).is_some_and(|id| refresh_timers.borrow_mut().refresh(id))
    })?;

    helpers.set("scheduleTimer", schedule)?;
    helpers.set("clearTimer", clear)?;
    helpers.set("setTimerRef", set_ref)?;
    helpers.set("timerHasRef", has_ref)?;
    helpers.set("refreshTimer", refresh)?;
    Ok(())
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

fn timer_id_from_js(value: f64) -> Option<u32> {
    js_u32_from_f64(value)
}

fn invoke_timer_in_ctx<'js>(
    ctx: &Ctx<'js>,
    id: u32,
    repeating: bool,
) -> Result<bool, RQuickJsError> {
    let helpers = engine_helpers(ctx).map_err(|error| map_engine_error(ctx, error))?;
    let invoke: Function<'js> = helpers
        .get("invokeTimer")
        .map_err(|error| map_engine_error(ctx, error))?;
    invoke
        .call::<_, bool>((id, repeating))
        .map_err(|error| map_engine_error(ctx, error))
}

fn fire_timer(runtime: &RQuickJsRuntime, id: u32, repeating: bool) -> Result<bool, RQuickJsError> {
    let result = runtime
        .context
        .with(|ctx| invoke_timer_in_ctx(&ctx, id, repeating));
    match result {
        Ok(true) => Ok(true),
        Ok(false) => {
            runtime.timers.borrow_mut().clear(id);
            Ok(false)
        }
        Err(error) => {
            runtime.timers.borrow_mut().clear(id);
            Err(error)
        }
    }
}

fn evaluate_module_in_ctx(
    ctx: &Ctx<'_>,
    modules: &Rc<RefCell<ModuleStore>>,
    specifier: &str,
) -> Result<(), RQuickJsError> {
    let (source, declared) = {
        let store = modules.borrow();
        (store.source(specifier), store.is_declared(specifier))
    };
    let source = source.ok_or_else(|| RQuickJsError::UnknownModule(specifier.to_owned()))?;
    modules
        .borrow_mut()
        .set_status(specifier, ModuleStatus::Pending);

    let promise = if declared {
        match Module::import(ctx, specifier) {
            Ok(promise) => promise,
            Err(error) => return record_module_exception(ctx, modules, specifier, error),
        }
    } else {
        let module = match Module::declare(ctx.clone(), specifier, source) {
            Ok(module) => module,
            Err(error) => return record_module_exception(ctx, modules, specifier, error),
        };
        modules.borrow_mut().mark_declared(specifier);
        let (_evaluated, promise) = match module.eval() {
            Ok(evaluated) => evaluated,
            Err(error) => return record_module_exception(ctx, modules, specifier, error),
        };
        promise
    };

    track_module_promise(ctx, modules, specifier, &promise)
}

fn record_module_exception(
    ctx: &Ctx<'_>,
    modules: &Rc<RefCell<ModuleStore>>,
    specifier: &str,
    error: rquickjs::Error,
) -> Result<(), RQuickJsError> {
    match map_engine_error(ctx, error) {
        RQuickJsError::JsException(exception) => {
            modules
                .borrow_mut()
                .set_status(specifier, ModuleStatus::Rejected(exception));
            Ok(())
        }
        other => Err(other),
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
            Ok(())
        }
        PromiseState::Rejected => {
            let _ = promise.result::<Value<'js>>();
            let reason = ctx.catch();
            let exception = exception_details(&reason);
            modules
                .borrow_mut()
                .set_status(specifier, ModuleStatus::Rejected(exception));
            Ok(())
        }
        PromiseState::Pending => {
            let track: Function<'js> = engine_helpers(ctx)
                .and_then(|helpers| helpers.get("trackModule"))
                .map_err(|error| map_engine_error(ctx, error))?;
            track
                .call::<_, ()>((specifier, promise.clone()))
                .map_err(|error| map_engine_error(ctx, error))?;
            Ok(())
        }
    }
}

fn promise_key(promise: &Value<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    promise.hash(&mut hasher);
    hasher.finish()
}

fn prepare_op_functions<'js>(
    ctx: &Ctx<'js>,
    bindings: &[InstalledOp],
) -> rquickjs::Result<Vec<(&'static str, Function<'js>)>> {
    let mut prepared = Vec::with_capacity(bindings.len());
    for op in bindings {
        let binding = op.clone();
        let function = Function::new(
            ctx.clone(),
            move |call_ctx: Ctx<'js>, raw_args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
                let args = convert_args(raw_args.0)
                    .map_err(|error| argument_error_to_js(&call_ctx, error))?;
                match binding.invoke(args) {
                    Ok(OpOutcome::Value(OpValue::Error(error))) => {
                        throw_op_error(&call_ctx, &error)
                    }
                    Ok(OpOutcome::Value(value)) => op_value_to_js(&call_ctx, value),
                    Ok(OpOutcome::Promise(promise)) => {
                        let helpers = engine_helpers(&call_ctx)?;
                        let create_promise: Function<'js> = helpers.get("createPromise")?;
                        create_promise.call((promise.0,))
                    }
                    Err(error) => throw_op_error(&call_ctx, &OpError::new(error.to_string())),
                }
            },
        )?;
        prepared.push((op.name(), function));
    }
    Ok(prepared)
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
        let value = if existed {
            Some(ops.get::<_, Value<'js>>(*name)?)
        } else {
            None
        };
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

fn install_promise_bridge(
    ctx: &Ctx<'_>,
    dispatcher: Rc<RefCell<Option<OpDispatcher>>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;

    let cancel_dispatcher = Rc::clone(&dispatcher);
    let cancel = Function::new(ctx.clone(), move |promise_id: f64| -> bool {
        let dispatcher = cancel_dispatcher.borrow().clone();
        let Some(dispatcher) = dispatcher else {
            return false;
        };
        promise_id_from_js(promise_id).is_some_and(|id| dispatcher.cancel_promise(id))
    })?;

    let ref_dispatcher = Rc::clone(&dispatcher);
    let ref_promise = Function::new(ctx.clone(), move |promise_id: f64| -> bool {
        let dispatcher = ref_dispatcher.borrow().clone();
        let Some(dispatcher) = dispatcher else {
            return false;
        };
        promise_id_from_js(promise_id).is_some_and(|id| dispatcher.ref_promise(id))
    })?;

    let unref_dispatcher = dispatcher;
    let unref_promise = Function::new(ctx.clone(), move |promise_id: f64| -> bool {
        let dispatcher = unref_dispatcher.borrow().clone();
        let Some(dispatcher) = dispatcher else {
            return false;
        };
        promise_id_from_js(promise_id).is_some_and(|id| dispatcher.unref_promise(id))
    })?;

    helpers.set("cancelPromise", cancel)?;
    helpers.set("refPromise", ref_promise)?;
    helpers.set("unrefPromise", unref_promise)?;
    Ok(())
}

fn promise_id_from_js(value: f64) -> Option<PromiseId> {
    js_u32_from_f64(value).map(PromiseId)
}

enum ConversionError {
    Unsupported(String),
    QuickJs(rquickjs::Error),
}

impl From<rquickjs::Error> for ConversionError {
    fn from(error: rquickjs::Error) -> Self {
        Self::QuickJs(error)
    }
}

fn convert_args(values: Vec<Value<'_>>) -> Result<Vec<OpValue>, ConversionError> {
    values.into_iter().map(js_value_to_op_value).collect()
}

fn js_value_to_op_value(value: Value<'_>) -> Result<OpValue, ConversionError> {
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
    if let Some(value) = value.as_string() {
        return Ok(OpValue::Text(value.to_string()?));
    }
    if value.is_big_int() {
        let ctx = value.ctx().clone();
        let text = big_int_to_string(&ctx, value)?;
        return Ok(OpValue::BigInt(text));
    }
    if value.as_object().is_some_and(Object::is_array_buffer) {
        let object = value.as_object().expect("object checked");
        let buffer = object.as_array_buffer().expect("array buffer checked");
        // SAFETY: the bytes are copied before any further JavaScript runs.
        let bytes = unsafe { buffer.as_bytes() }
            .ok_or_else(|| ConversionError::Unsupported("detached ArrayBuffer".to_owned()))?;
        return Ok(OpValue::ArrayBuffer(bytes.to_vec()));
    }
    if value.as_object().is_some_and(Object::is_typed_array::<u8>) {
        let typed = TypedArray::<u8>::from_value(value)?;
        // SAFETY: the bytes are copied before any further JavaScript runs.
        let bytes = unsafe { typed.as_bytes() }
            .ok_or_else(|| ConversionError::Unsupported("detached Uint8Array".to_owned()))?;
        return Ok(OpValue::Bytes(bytes.to_vec()));
    }
    if value.is_object() {
        let ctx = value.ctx().clone();
        let view = array_buffer_view_bytes(&ctx, value.clone())?;
        if !view.is_null() && !view.is_undefined() {
            let typed = TypedArray::<u8>::from_value(view)?;
            // SAFETY: the bytes are copied before any further JavaScript runs.
            let bytes = unsafe { typed.as_bytes() }.ok_or_else(|| {
                ConversionError::Unsupported("detached ArrayBuffer view".to_owned())
            })?;
            return Ok(OpValue::ArrayBuffer(bytes.to_vec()));
        }
    }

    Err(ConversionError::Unsupported(format!(
        "unsupported JavaScript value of type `{}`; expected undefined, null, \
         boolean, number, bigint, string, Uint8Array, ArrayBuffer or an ArrayBuffer view",
        describe_value_type(&value)
    )))
}

fn argument_error_to_js(ctx: &Ctx<'_>, error: ConversionError) -> rquickjs::Error {
    match error {
        ConversionError::Unsupported(message) => Exception::throw_type(ctx, &message),
        ConversionError::QuickJs(error) => error,
    }
}

fn op_value_to_js<'js>(ctx: &Ctx<'js>, value: OpValue) -> rquickjs::Result<Value<'js>> {
    match value {
        OpValue::Void => Ok(Value::new_undefined(ctx.clone())),
        OpValue::Null => Ok(Value::new_null(ctx.clone())),
        OpValue::Bool(value) => Ok(Value::new_bool(ctx.clone(), value)),
        OpValue::Number(value) => Ok(Value::new_number(ctx.clone(), value)),
        OpValue::BigInt(text) => big_int_from_string(ctx, &text),
        OpValue::Text(text) => Ok(JsString::from_str(ctx.clone(), &text)?.into_value()),
        OpValue::Bytes(bytes) => Ok(TypedArray::<u8>::new_copy(ctx.clone(), bytes)?.into_value()),
        OpValue::ArrayBuffer(bytes) => Ok(ArrayBuffer::new_copy(ctx.clone(), bytes)?.into_value()),
        OpValue::Error(error) => make_js_error(ctx, &error),
    }
}

fn engine_helpers<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    ctx.globals().get("__engineCore")
}

fn big_int_to_string<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<String, ConversionError> {
    let helpers = engine_helpers(ctx)?;
    let to_string: Function<'js> = helpers.get("bigIntToString")?;
    let text: JsString<'_> = to_string.call((value,))?;
    Ok(text.to_string()?)
}

fn big_int_from_string<'js>(ctx: &Ctx<'js>, text: &str) -> rquickjs::Result<Value<'js>> {
    let helpers = engine_helpers(ctx)?;
    let from_string: Function<'js> = helpers.get("bigIntFromString")?;
    from_string.call((text,))
}

fn array_buffer_view_bytes<'js>(
    ctx: &Ctx<'js>,
    value: Value<'js>,
) -> Result<Value<'js>, ConversionError> {
    let helpers = engine_helpers(ctx)?;
    let to_bytes: Function<'js> = helpers.get("arrayBufferViewBytes")?;
    Ok(to_bytes.call((value,))?)
}

fn make_js_error<'js>(ctx: &Ctx<'js>, error: &OpError) -> rquickjs::Result<Value<'js>> {
    let make_error: Function<'js> = engine_helpers(ctx)?.get("makeError")?;
    make_error.call((error.name.as_str(), error.message.as_str()))
}

fn throw_op_error<'js>(ctx: &Ctx<'js>, error: &OpError) -> rquickjs::Result<Value<'js>> {
    let value = make_js_error(ctx, error)?;
    Err(ctx.throw(value))
}

fn resolve_promise_in_ctx<'js>(
    ctx: &Ctx<'js>,
    promise: PromiseId,
    value: OpValue,
) -> rquickjs::Result<()> {
    if let OpValue::Error(error) = value {
        return reject_promise_in_ctx(ctx, promise, &error);
    }
    let js_value = op_value_to_js(ctx, value)?;
    let resolve: Function<'js> = engine_helpers(ctx)?.get("resolvePromise")?;
    // Host-invoked ops have core promise ids but no JS promise stub; settlement
    // returns false for those and is intentionally ignored.
    let _: bool = resolve.call((promise.0, js_value))?;
    Ok(())
}

fn reject_promise_in_ctx<'js>(
    ctx: &Ctx<'js>,
    promise: PromiseId,
    error: &OpError,
) -> rquickjs::Result<()> {
    let reject: Function<'js> = engine_helpers(ctx)?.get("rejectPromise")?;
    let _: bool = reject.call((promise.0, error.name.as_str(), error.message.as_str()))?;
    Ok(())
}

fn map_engine_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> RQuickJsError {
    if matches!(error, rquickjs::Error::Exception) {
        let value = ctx.catch();
        RQuickJsError::JsException(exception_details(&value))
    } else {
        RQuickJsError::Engine(error)
    }
}

fn exception_details(value: &Value<'_>) -> ExceptionInfo {
    value.as_exception().map_or_else(
        || ExceptionInfo::new("Error", thrown_value_message(value), None),
        |exception| {
            let name = exception
                .get::<_, Option<String>>("name")
                .ok()
                .flatten()
                .unwrap_or_else(|| "Error".to_owned());
            let message = exception.message().unwrap_or_default();
            let stack = exception.stack();
            ExceptionInfo::new(name, message, stack)
        },
    )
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
    if value.is_undefined() {
        "undefined"
    } else if value.is_null() {
        "null"
    } else if value.is_bool() {
        "boolean"
    } else if value.is_number() {
        "number"
    } else if value.is_string() {
        "string"
    } else if value.is_big_int() {
        "bigint"
    } else if value.is_symbol() {
        "symbol"
    } else if value.is_function() {
        "function"
    } else if value.is_array() {
        "array"
    } else if value.is_promise() {
        "promise"
    } else if value.is_object() {
        "object"
    } else {
        value.type_name()
    }
}
