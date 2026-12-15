# Engine-agnostic core direction

## Context

Thinpack currently consumes `deno_core` from the `thinpack-js/deno` fork. The fork keeps
the upstream `deno_core` API and supplies the JavaScript engine through `deno_v8`, a
facade that selects either `rusty_v8` or the `v8x` backends (QuickJS-ng and JSC). The
`.thinpack-op-driver` prototype in PR #392 validated the other direction: borrowing
Deno's op driver, future arena, async stubs and extension pattern directly on top of
`rquickjs`, with Tokio as the event loop and no V8-shaped types in the probe.

This document tracks the next step: make the core engine-agnostic where it matters,
preserve the Tokio event loop and the existing extension/op mechanism, and avoid making
QuickJS pay for a V8 API emulation layer in the long term.

## Goals

- Keep the extension model: `Extension`, `OpDecl`, `#[op2]` declarations, `OpState`,
  resource tables, async op stubs, promise IDs and op scheduling remain the composition
  API for Thinpack modules.
- Keep Tokio (`reactor-tokio`) as the host reactor and keep the futures-unordered op
  driver, future arena and event-loop phases as engine-independent machinery.
- Make the boundary between the runtime and the JavaScript engine explicit: modules,
  promises/microtasks, value conversion, exceptions, compilation and module evaluation
  live behind a backend seam rather than behind V8 handle types.
- Support at least two backend paths during migration: the existing `v8x` facade
  (V8/JSC/QuickJS compatibility) and a native `rquickjs` backend for the QuickJS path.
- Keep the existing Thinpack extension API source-compatible while the backend moves.

## Non-goals for the first slices

- Rewriting Thinpack's runtime or changing pack format, linking, or capability selection.
- Removing V8/JSC support or replacing `v8x` before the native QuickJS path passes
  differential tests.
- Implementing the full Node.js compatibility surface in the core. Node behavior stays in
  extension crates and JavaScript bindings.
- Exposing a generic dynamic JS-value wrapper layer that every extension must manually
  use. Conversion stays generated at the `op2` boundary.

## Current engine-shaped seams

The engine coupling is concentrated in a few places:

- `deno_core::v8` types in extension/runtime code such as
  `crates/thinpack-loader/src/esm.rs`, `crates/thinpack-loader/src/ops.rs`,
  `crates/thinpack-node-internals/src/ops.rs`, and `crates/thinpack-core/src/worker.rs`.
- `op2` generation: the macro currently emits V8 callback and value-conversion code.
- `serde_v8` and `deno_core` value helpers (`ToV8`, `FromV8`, `FastString`, buffers,
  shared array buffers).
- `ModuleMap`/module evaluation, promise rejection callbacks, exception reconstruction,
  stack formatting and microtask/job draining.
- `deno_v8` / `v8x` facade details documented in the `THINPACK.md` files on the
  `thinpack-js/deno` and `thinpack-js/v8x` fork branches.

The `op_driver`, arena, extension metadata, resource table, timer/immediate state and
Tokio reactor are already mostly engine-independent; they should be moved behind the
seam rather than rewritten.

## Proposed layering

```
Thinpack capability crates
        │  Extension / OpDecl / #[op2] / OpState
        ▼
Engine-agnostic op + runtime core
  - OpDriver + future arena + Tokio reactor
  - ResourceTable, OpState, extensions, scheduling
  - promise IDs, async stubs, lifecycle/timer state
  - module cache and CJS/ESM orchestration
        │  EngineBackend trait
        ├──────────────┬───────────────────┐
        ▼              ▼                   ▼
   v8x adapter     native rquickjs     future engine
   (V8/JSC/QuickJS)                 (if justified)
```

### 1. Ops and conversions

Keep the extension-facing Rust declarations unchanged. Split `op2` lowering into:

- a shared signature/parser layer that validates `#[op2]` declarations and produces
  backend-neutral metadata;
- a backend lowering layer that emits the callback signature and value conversion for
  V8-shaped handles or rquickjs handles.

The op driver keeps accepting erased futures and a `PromiseId`/`OpId`; the mapping
context is the backend-specific completion hook that turns a Rust result into a JS
value or error. PR #392 already proves this mapping can be swapped without touching the
driver algorithm.

### 2. Runtime and engine backend

The runtime owns the event-loop state and asks a backend to:

- create a realm/context and dispose it with its embedder state;
- compile/evaluate a script or module and resolve/instantiate module graphs;
- enqueue and drain promise jobs/microtasks and report unhandled rejections;
- deliver settled op results to promise resolvers;
- convert exceptions/stacks and expose the current execution context to callbacks;
- terminate the current execution when cancellation/timeouts require it.

The backend interface should be operation-centric rather than a giant portable JS value
hierarchy. Start with the smallest surface needed by the op driver, module loader,
promises and the slices in PR #392; expand only when a real extension needs it. Keep
`v8x` compatibility behind one adapter and the rquickjs backend behind another, so the
same extension fixtures can run against both during migration.

### 3. Values, buffers and serialization

Separate the existing `ToV8`/`FromV8` compatibility names from the core types over time.
For quickjs, buffer and typed-array handling must preserve view offsets, sentinels and
shared-memory ownership rules already exercised by Thinpack. The initial rquickjs
backend can support the common scalar/string/buffer/typed-array conversions from the
prototype and fall back to explicit errors for unsupported V8-only shapes.

### 4. Modules, promises and event loop

Keep the `ModuleMap` behavior as the contract: one module cache shared by `import`,
`require(esm)`, dynamic import and entry evaluation; keep the loop's phase ordering and
top-level-await lifetime semantics. Implement them against backend hooks, then verify
with the existing packed tests and the Node-parity fixtures used by the rquickjs
prototype.

## Prototype slice

[`experiments/engine-core/`](../experiments/engine-core/) is an isolated Cargo workspace
that turns the first seam into compile-tested Rust without touching production crates:

- engine-neutral `OpId`/`PromiseId`, `OpValue`/`OpError`, `Extension`/`OpDecl` metadata
  (`Sync`, `Async`, `Lazy`) and transactional extension op registration: duplicate
  names are rejected before backend calls, the whole extension is handed to the backend
  as one batch, and op metadata/registry entries are committed only after the backend
  install succeeds, so failed batches leave previous ops intact, consume no ids and do
  not register any failed op name for lookup or dispatch. `OpValue` covers
  `Void` and `Null` (distinct `undefined`/`null`), `Bool`, `Number`, exact decimal-string
  `BigInt`, `Text`, `Bytes` (`Uint8Array` copy semantics), `ArrayBuffer` (distinct
  copied `ArrayBuffer` bytes) and `Error`;
- an engine-neutral `OpState` owning a type-erased `ResourceTable` and typed extension
  data. `ResourceId`s are monotonic and never reused, resources are dropped when taken,
  removed or when the state is dropped, wrong-type lookups/takes leave resources in
  place, and stale/out-of-range ids fail cleanly. `RuntimeCore::op_state`/`op_state_mut`
  expose host access to the core-owned state (borrows must not overlap op invocation or
  event-loop turns); `OpDecl::sync_with_state`, `async_op_with_state` and
  `lazy_async_with_state` add state-aware handlers receiving `&mut OpState` alongside the
  existing handler constructors. Sync handlers run with a short-lived state borrow;
  async/lazy starters can move resources into their `'static` futures before dispatch
  releases the borrow, and no `RefCell` borrow is held across backend calls or future
  polling;
- a shared structured exception contract: exported `ExceptionInfo { name, message,
  stack }`, an `EngineError: Error + 'static` trait with `exception() ->
  Option<&ExceptionInfo>` and an `EngineBackend::Error` bound on it, and
  `CoreError::exception()` for uniform inspection without backend-specific exception
  shapes;
- an engine-neutral module contract: exported `ModuleId(pub u32)` and `ModuleStatus {
  Pending, Evaluated, Rejected(ExceptionInfo) }`, plus a core-owned module source cache
  keyed by specifier. `RuntimeCore::register_module` is idempotent for identical source
  (returning the existing `ModuleId`) and rejects a conflicting source with
  `CoreError::ConflictingModuleSource`; `evaluate_module` resolves a registered
  specifier once and caches the id so repeated calls never re-enter the backend or
  re-execute side effects; `module_status` queries the backend and maps unknown ids to
  `CoreError::UnknownModule` (unknown specifiers fail `evaluate_module` with
  `CoreError::UnknownModuleSpecifier`);
- an operation-centric `EngineBackend` trait with associated `Runtime`/`Error` types,
  atomic batch `install_ops`, `create_runtime`, `eval_script`, `register_module`,
  `evaluate_module`, `module_status`, `resolve_promise`, `reject_promise`, `drain_jobs`,
  timer/immediate hooks `next_timer_deadline`, `has_refed_timers_or_immediates`,
  `run_due_timer` and `run_immediate`, and a default `unhandled_rejections` snapshot
  hook. Timer deadlines are engine-neutral `std::time::Instant`s; the backend owns
  handles/callbacks and runs at most one callback per hook call, while the core owns
  loop liveness and job-drain ordering. `install_ops` is all-or-nothing: on error none
  of the batch may become callable and previously installed ops remain intact, and
  backends must avoid or roll back partial binding mutation. Module
  compile/link/evaluation failures are reported through `ModuleStatus::Rejected`;
  backend errors remain for engine failures outside module evaluation;
- a cloneable `OpDispatcher` and `InstalledOp` binding (`id`, `name`, `mode`,
  dispatcher) shared through core state. Dispatch from a JS callback never re-enters the
  backend: sync results return directly, eager async settlements are queued in the core
  and flushed through `resolve_promise`/`reject_promise` after `invoke`, `evaluate`,
  `turn`/drain and settlement calls return. The dispatcher also exposes shared
  `cancel_promise`/`ref_promise`/`unref_promise` lifecycle methods returning `bool`
  (`false` for unknown or already-settled ids); cancellation drops the driver future
  synchronously and queues `AbortError` without calling the backend, letting the core
  flush settlement after the backend call returns;
- a `RuntimeCore<B>` that owns the backend state, registered ops, module source cache,
  pending op futures and promise ref/unref state, and provides Tokio-driven `turn` /
  `run_until_idle`, exit requests and `unhandled_rejections` snapshots. Each `turn`
  drains jobs/microtasks first, then (while any refed promise, timer or immediate keeps
  the loop alive) runs at most one due timer or queued immediate callback and drains
  jobs after it. If no callback is due, the turn races pending op settlements against
  the next timer deadline with Tokio time so pending ops keep their existing behavior
  and future timers wait without busy-turning. Exit requests are checked before any
  work; when only unrefed promises/timers/immediates remain the turn reports `Idle`
  without running them (unrefed handles may still run while another refed source keeps
  the loop active, but never hold it open). Due timers run before queued immediates
  and timers are ordered by deadline then backend id. Promises created by host
  `RuntimeCore::invoke` calls keep one-shot settlement results readable through
  `take_promise_result` (JS-initiated ops do not leak results into that map).
  `cancel_promise` removes and drops a pending op's driver future immediately, clears
  its pending/ref state, rejects through the backend with `AbortError` and exposes the
  rejection to host callers; unknown or already-settled ids return `UnknownPromise`;
- a `#[cfg(test)]` `MockBackend` recording installations, evaluations, callback
  dispatches, promise resolutions, rejections, job drains, timer/immediate callback
  events with optional jobs queued per callback, module registrations and evaluations,
  and unhandled rejection snapshots, with injectable module backend errors.

[`experiments/engine-core-rquickjs/`](../experiments/engine-core-rquickjs/) implements
the seam with native `rquickjs = "=0.15.0"`:

- `RQuickJsBackend` owns an `rquickjs::Runtime` and `Context`, bootstraps a hidden
  internal `globalThis.__thinpack = { ops: {} }` binding plus hidden promise-stub
  helpers keyed by `PromiseId`, and exposes installed ops under `__thinpack.ops.<name>`.
  Thinpack targets Node.js; there is no public `Deno` global or Deno compatibility
  layer. Module support adds only hidden internal helpers. `install_ops` prepares all
  op functions before touching `__thinpack.ops`, captures prior properties and rolls
  back on a commit error, and stores the shared `OpDispatcher` in the runtime only
  after a successful batch commit, so an install failure leaves previous ops callable
  and none of the failed extension's names visible.
- Sync JS calls convert `undefined`, `null`, boolean, number, bigint, string,
  `Uint8Array`, `ArrayBuffer` and `DataView`/other ArrayBuffer views to `OpValue`
  (`Void`, `Null`, `Bool`, `Number`, decimal-string `BigInt`, `Text`, `Bytes`,
  `ArrayBuffer`). `Uint8Array` including views maps to `Bytes`; `ArrayBuffer` and
  non-`Uint8Array` views copy bytes into `ArrayBuffer` with view offsets/lengths
  preserved. Results convert `Void`/`Null`/`Bool`/`Number`/`BigInt`/`Text`/`Bytes`/
  `ArrayBuffer` back to `undefined`/`null`/boolean/number/bigint/string/`Uint8Array`/
  `ArrayBuffer` (copied); malformed `BigInt` decimal strings surface as a JS
  `SyntaxError`. Other argument shapes (plain objects, arrays, symbols, functions and
  promises) throw a `TypeError`; `OpValue::Error` throws a JS error preserving the
  class/name and message. Async and lazy calls return real JS Promises whose stubs are
  resolved or rejected when the core flushes later settlements, and state-aware ops
  reach the core-owned `OpState`/resources while handling sync, async and lazy calls.
- `eval_script` converts script results to `OpValue` and reports script, op and queued
  job exceptions through `RQuickJsError::JsException(ExceptionInfo)`, reusing the
  engine-core exception shape; `CoreError::exception()` exposes name/message/stack
  uniformly. `drain_jobs` drains rquickjs jobs and reports `1` when jobs were pending
  before draining (`0` otherwise) so `Turn::Work` remains accurate. Stored JS callbacks
  take `Ctx` as a parameter instead of capturing it, avoiding a context/function
  reference cycle at runtime teardown.
- registered modules live in an in-memory source map shared with a minimal
  `rquickjs::loader` resolver/loader enabled through rquickjs's existing `loader`
  feature. Resolution is deterministic and engine-local: relative specifiers resolve
  against the importing module's directory, absolute specifiers keep their leading
  root, non-relative specifiers are treated as root specifiers, and normalization
  rejects `..` escapes above the root. Unknown modules fail resolution/loading with a
  `ReferenceError`; there is no filesystem or host loader path.
- root modules use `Module::declare` plus `Module::eval`; modules already loaded as
  static dependencies are retrieved through `Module::import` so QuickJS's loaded-module
  cache shares one module definition and one execution across static imports. Dynamic
  `import()` goes through the same resolver/loader on the job queue. Evaluation
  promises are observed through a hidden `trackModule` helper and Rust
  `moduleEvaluated`/`moduleRejected` hooks sharing an `Rc<RefCell<ModuleStore>>`; no
  non-`'static` rquickjs handles are stored in Rust state and the callbacks do not
  capture `Ctx`. Synchronous settlement updates status immediately; pending promises
  (including top-level await on async/lazy ops) update after op settlements and job
  drains. Rejection reasons convert to engine-core `ExceptionInfo` preserving
  name/message/stack where available, and rejected module evaluation promises are
  marked handled so they do not surface as unhandled rejections.
- JS promises created for async/lazy ops carry their core `PromiseId` on a hidden
  non-enumerable `Symbol("thinpack.promiseId")` accessible only to the bootstrap/helpers.
  Hidden `__thinpack.cancelPromise`, `refPromise` and `unrefPromise` helpers validate
  that symbol and call Rust bridge functions bound to the runtime's shared dispatcher
  handle. Cancellation drops the pending future synchronously (including lazy futures
  before first poll) and queues `AbortError`; the core flushes rejection after
  `evaluate`/backend calls return, rejecting the real JS promise with
  `AbortError: The operation was aborted` while sibling promises continue to settle.
  Double/unknown/settled cancellation returns `false`. Ref/unref update core pending ref
  state so an unrefed promise lets `run_until_idle` terminate while remaining pending
  until refed; unknown/settled ids return `false` without throwing.
- host `RuntimeCore::invoke` settlements are observable via `take_promise_result` and
  cancellable via `cancel_promise`; cancellation drops the pending Rust future and
  rejects with `AbortError`. For host-invoked promises the rquickjs resolver table has no
  JS stub to settle, while JS-initiated promises settle their real JS Promise stubs.
- rquickjs's `set_host_promise_rejection_tracker` is wired into `RQuickJsRuntime`.
  Currently unhandled rejections are exposed as `ExceptionInfo` snapshots through
  `EngineBackend::unhandled_rejections` / `RuntimeCore::unhandled_rejections`; reasons
  use Error name/message/stack or a best-effort string (`Error` name, no stack) for
  non-Error values, and handled promises are removed so earlier reports clear.
- The bootstrap installs Node-style timer globals `setTimeout`/`clearTimeout`,
  `setInterval`/`clearInterval` and `setImmediate`/`clearImmediate` with basic extra
  callback arguments and timer handles exposing `ref()`, `unref()`, `hasRef()` and
  `refresh()` (`setImmediate` handles omit `refresh`). Callbacks and args stay in a
  hidden JS-side `Map` keyed by backend timer id; a backend-owned
  `Rc<RefCell<TimerStore>>` stores kinds, deadlines, repeating delays, ref state and the
  FIFO immediate queue, and hidden `__engineCore` bridge functions schedule, clear,
  ref/unref, refresh and query timers without retaining non-`'static` rquickjs handles.
  Delays below 1ms (including zero and non-finite values) are clamped to 1ms and values
  above the Node 32-bit max are clamped, without Node warning emission. Repeating
  intervals reschedule from callback time; one-shot timers and immediates are removed
  before invocation; cancellation during callbacks works; `refresh()` reschedules from
  the refresh time. Each timer/immediate callback returns to the core so jobs drain
  after it; `setImmediate` runs after synchronous code and microtasks, and
  `queueMicrotask` remains a plain job. Callback exceptions surface through
  `RQuickJsError::JsException(ExceptionInfo)` and the failed timer/immediate is removed
  (including intervals). Handle `ref`/`unref` state feeds core liveness so unrefed
  handles do not hold `run_until_idle` open. `process.nextTick` and full Node timer
  coercion/warning, `Timeout`/`Immediate` class, numeric-handle coercion and
  AsyncLocalStorage semantics are not implemented.

Validation: `cargo fmt --all`, `cargo test` and
`cargo clippy --all-targets -- -D warnings` pass in both experiment crates on Linux with
rquickjs 0.15.0. `experiments/engine-core/` passes 33 tests covering resource table and
op state round-trips/wrong-type/stale-id behavior, host op-state access and typed
extension data, state-aware sync/async/lazy dispatch, resource movement into futures,
cancellation cleanup and richer `OpValue` host/promise forms, transactional extension
registration rollback on mid-batch backend failure (metadata, duplicates and dispatch
consistency), dispatcher lifecycle methods, plus the existing op registration,
evaluation/errors, structured exception inspection, sync/async/lazy dispatch, eager
settlement flushing after `evaluate` and job drains, ref/unref behavior, exit requests,
host promise result observation without JS leakage, cancellation
drop/cleanup/sibling settlement/idempotence, JS-promise cancellation isolation, module
registration idempotence/conflict detection, cached one-time evaluation, backend status
querying and registration rollback after backend errors, and timer/immediate event-loop
policy: due callbacks running one per turn with job drains between them, waiting on
future deadlines, unrefed timer/immediate liveness, due unrefed callbacks running while
a refed promise waits and racing timer deadlines against pending ops, pending op
settlement winning vs. later refed timers, and exit precedence over due callbacks/jobs.
`experiments/engine-core-rquickjs/` passes 33 tests covering state-aware ops using
resources from JavaScript (sync, async/lazy, resource removal and missing-resource
errors), `null`/`BigInt`/`ArrayBuffer`/`DataView`/typed-array-view conversions across
host ops, scripts and Promises with wrong-type TypeErrors, error propagation and
malformed-BigInt errors, atomic rquickjs op-install rollback after injected mid-batch
failure, JS promise cancellation before/after polling with drop guards, `AbortError`
rejection with sibling settlement, false returns for unknown/double/settled
cancellation, JS ref/unref loop liveness and eventual settlement, timer/immediate
coverage for `setTimeout` ordering/delay/arguments and zero-delay fallback,
`clearTimeout` cancellation and callback validation, repeating `setInterval` with
in-callback `clearInterval`, `setImmediate` ordering after sync/microtasks and
cancellation, timer/immediate `unref`/`ref`/`hasRef` liveness, `refresh()` rescheduling,
timer callbacks invoking async ops and modules top-level-awaiting a timer, timer and
immediate exceptions surfacing as structured exceptions with failed timers removed,
and interval clearing plus runtime teardown with active timers, plus the existing
scalar/buffer conversions and thrown errors, structured exception surfacing, async/lazy
Promise settlement with `.then` chaining, rejection name/message preservation,
script/sync/job exception reporting, microtask and Promise ordering with idle
termination, promise ref/unref behavior, exit requests, host promise settlement
observation, cancellation rejection/drop behavior, unhandled rejection reporting
(unhandled, non-Error reason, handled, and later-handled), static ES module
import/export and shared one-time execution cache, top-level await waiting on async and
lazy ops through `run_until_idle`, synchronous and TLA module rejection surfaced as
`ModuleStatus::Rejected(ExceptionInfo)` with name/message/stack, repeated evaluation id
reuse without re-execution, unknown static import failure, and dynamic `import()`
resolution/caching including caught dynamic import failures. Full Node timer API
details, `process.nextTick`, host-resolved/async module loading, CJS interop and the
shared fixture suite are not covered yet.

Follow-ups discovered while building the slice:

- Cancellation drops pending Rust futures and rejects the promise stub (including via
  hidden JS `cancelPromise`/`refPromise`/`unrefPromise` controls), but interrupting or
  terminating currently executing JS (op driver interrupts, timeouts, `AbortSignal`
  propagation into extension APIs) is not implemented yet. The prototype polls pending
  ops directly so removal drops a future synchronously; production should use the
  future-arena/slab from the op driver for indexed cancellation and waker efficiency.
- Host-visible settlement results are one-shot and retained until taken or the core is
  dropped; promise id/lifetime reuse, eviction for uncollected results and explicit host
  promise ownership rules remain to be designed. Host-invoked promises still have no
  JS-side stub in the rquickjs backend, so the hidden JS lifecycle helpers are only
  directly usable for JS-created op promises.
- Unhandled rejections are exposed as snapshots and keyed by hashed rquickjs promise
  identity. A host reporting/event policy (fatal vs. report at turn boundaries,
  `rejectionhandled` events), stable promise identities without hashing and GC cleanup
  of unhandled entries remain to be designed for the `v8x` adapter and core.
- Op handlers are still function pointers over `OpValue` slices; `#[op2]` lowering,
  structured object/array/symbol/function conversion, `SharedArrayBuffer`/transferable
  ownership and snapshots stay outside the prototype.
  State-aware handlers receive `&mut OpState` synchronously and can move resources into
  their `'static` futures; host `op_state()`/`op_state_mut()` guards borrow the shared
  core state, and reentrant op dispatch while a state borrow is active is not supported.
  Resource ids are monotonic `u32`s that are never reused and panic on exhaustion; a
  production resource table should consider generational reclamation, host resource
  finalizers and transfer lists.
- The timer/immediate slice is intentionally minimal Node compatibility, not the full
  production timer implementation. There are no public `Timeout`/`Immediate` classes,
  numeric-handle coercion or `clearTimeout(number)` support, `close`/dispose methods,
  abort-signal wiring, delay warning policy, ideal-cadence interval drift handling, or
  `AsyncLocalStorage` context propagation, and `process.nextTick`/priority ordering is
  absent. The core runs at most one due callback per `turn` (jobs drained after each,
  due timers before queued immediates, deadline then id order) rather than Node/libuv's
  full timers/poll/check/close phase snapshot model; there is no libuv poll phase or
  host I/O integration yet, and pending op futures race a single Tokio sleep at the
  earliest deadline. Full Node event-loop phase fidelity, timer handle internals and
  production integration remain follow-ups.
- Module loading is an in-memory ES module registry only: there is no host-resolved or
  asynchronous module loader, import attributes are parsed but not interpreted (no
  JSON/text module semantics), there is no CJS/`require(esm)` or Thinpack `ModuleMap`
  integration, and specifier resolution is the prototype's deterministic
  root-relative normalization rather than Node/Thinpack URL and package resolution.
  Dynamic `import()` drains through the synchronous loader on the job queue, so
  awaiting host-supplied async module sources and loader error policy remain open.
- Module status is tracked per explicitly evaluated specifier. A dependency loaded
  transitively by QuickJS is declared and executed in the shared module cache, but its
  registered `ModuleId` reports `Pending` until the specifier is evaluated through the
  core, at which point the cached QuickJS module is observed. Eager propagation of
  transitive dependency status and top-level-await lifetime/loop policy (for example a
  TLA module awaiting a non-op promise that never settles, or unhandled module
  rejection policy at loop boundaries) remain to be designed with production
  `ModuleMap` integration.
- Extension installation is transactional for backend failures, but there is no
  uninstall or hot-reload path for committed extensions; installed ops live for the
  lifetime of the runtime and re-registering a committed name remains a duplicate error.
- A shared fixture contract for the `v8x` and native `rquickjs` adapters still needs to
  be defined now that a real backend implements the trait.

## Migration phases

1. **Design/tracking (this PR)** — agree on the seam and keep the rquickjs prototype
   (PR #392) as the reference implementation.
2. **Extract engine-neutral core types** — move op driver, arena, resource table,
   extension metadata, scheduling and loop state behind a crate boundary without
   changing runtime behavior. Keep `deno_core` re-exports as compatibility aliases.
3. **Add the native rquickjs backend for the minimal core** — evaluate a script/module,
   run op futures, resolve/reject promises, drain jobs, track timers/immediates and
   surface exceptions; run the same unit tests as the current core seam.
4. **Move the QuickJS extension slices** — port module loading, Buffer/fs, crypto, URL,
   child process and the capability extensions used by the packed CLI, one capability at
   a time, with differential checks against the `v8x` QuickJS build.
5. **Retire V8-shaped types from hot paths** — once the rquickjs backend covers the
   default QuickJS capability set, make `v8x` an optional compatibility backend for V8
   and JSC and remove V8 handle types from engine-neutral code.

Each phase should keep artifact size and cold-start measurements alongside correctness;
the packed QuickJS runtime is size-sensitive, so a design that adds substantial binary
overhead to the default build is not acceptable without measured justification.

## Open questions and risks

- **Lifetime and handle design:** `v8x`/`deno_core` uses scoped `Local<'scope>` handles;
  rquickjs uses `'js` lifetimes. The seam must not force unsafe lifetime erasure or a
  global mutex on every value.
- **Snapshot and inspector features:** V8 snapshots, inspector and cppgc are used by
  some V8-only features; keep them behind the V8 backend rather than leaking them into
  the core.
- **Async op lowering:** the prototype's `op2` lowering covers the signatures it
  exercised. Generalizing it while preserving `#[op2]` ergonomics and compile-time
  diagnostics is the largest codegen task.
- **Module semantics:** ESM linking, top-level await, eval filenames and stack frames
  differ subtly across engines; they need shared fixtures rather than backend-specific
  assertions.
- **Threading:** Thinpack's default runtime is single-threaded `!Send`; the earlier
  `v8pool` shared-isolate experiments are a separate axis and must not constrain the
  engine seam unless a host profile needs thread-migrating isolates.

## Tracking items

- [x] Define the minimal `EngineBackend` surface from PR #392's requirements
  (initial surface in `experiments/engine-core/`).
- [x] Add the op-install/dispatch/reentrancy seam and validate a native `rquickjs`
  backend against the minimal core in `experiments/engine-core-rquickjs/` (scripts,
  ops, Promise settling and job draining).
- [x] Add the engine-neutral timer/immediate scheduling seam and Node-style `rquickjs`
  timer globals with ref/unref/refresh handles, job draining after callbacks, callback
  exception surfacing and loop-liveness tests.
- [x] Define the shared structured exception contract, host promise result
  observation/cancellation and unhandled rejection snapshots across the core seam and
  native `rquickjs` backend.
- [x] Add the engine-neutral module registration/status seam and native `rquickjs` ES
  module evaluation with static/dynamic imports, shared module cache, top-level await
  and rejection status tracking in `experiments/engine-core-rquickjs/`.
- [x] Add the engine-neutral `OpState`/resource table, state-aware sync/async/lazy op
  handlers and richer `OpValue` forms (`Null`, decimal-string `BigInt`, `ArrayBuffer`)
  with native `rquickjs` conversions and tests.
- [x] Make extension op installation transactional across the backend seam and add
  hidden JS promise cancellation/ref/unref controls backed by shared core state in the
  native `rquickjs` backend.
- [ ] Extract op-driver/extension/resource/event-loop state from V8-specific types.
- [ ] Add a production second backend adapter and make the shared fixture suite run on
  both engines.
- [ ] Port QuickJS module/promise/fs slices with differential checks.
- [ ] Decide whether `deno_core` remains the host crate (with backend selection) or the
  engine-neutral core lives in a new crate consumed by Thinpack extensions.
