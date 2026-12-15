# Engine-agnostic core and native rquickjs backend

## Context

Thinpack currently consumes `deno_core` from the `thinpack-js/deno` fork. The fork keeps
the upstream `deno_core` API and supplies the JavaScript engine through `deno_v8`, a
facade that selects either `rusty_v8` or the `v8x` backends (QuickJS-ng and JSC). Early
engine-independent validation established a different direction: borrowing Deno's op
driver, future arena, async stubs and extension pattern directly on top of `rquickjs`,
with Tokio as the event loop and no V8-shaped types in the core seam.

Thinpack targets Node.js. It does **not** expose a public `Deno` global or a Deno
runtime compatibility layer; `deno_core` is an implementation dependency we are
replacing behind a seam, not part of Thinpack's public contract. The next step is to make
the core engine-agnostic where it matters, preserve the Tokio event loop and the existing
extension/op mechanism, and avoid making QuickJS pay for a V8 API emulation layer in the
long term.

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
- Preserve Node.js behavior and keep Thinpack free of a public Deno compatibility layer.
- Keep the default runtime unchanged until the native QuickJS path passes differential,
  Node compatibility, performance and artifact-size gates.

## Non-goals for the first slices

- Rewriting Thinpack's runtime or changing pack format, linking, or capability selection.
- Removing V8/JSC support or replacing `v8x` before the native QuickJS path passes
  differential tests.
- Exposing a `Deno` global or implementing Deno runtime compatibility. Thinpack is
  Node.js-oriented; Node behavior stays in extension crates and JavaScript bindings.
- Exposing a generic dynamic JS-value wrapper layer that every extension must manually
  use. Conversion stays generated at the `op2` boundary.
- Claiming that the default runtime has already been replaced. Phase 1 only promotes the
  new crates into the workspace; it does not wire them into the runtime.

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

## Production crates (phase 1)

Phase 1 promotes the engine-neutral core and the native QuickJS backend into production
workspace crates. They are intentionally **not** wired into `thinpack-core`,
`thinpack-rt`, or capability crates yet, and the existing `deno_core`/`v8x` runtime
remains the default with unchanged behavior.

### `crates/thinpack-engine`

[`thinpack-engine`](../crates/thinpack-engine/) contains the engine-neutral core APIs:

- `OpId`/`PromiseId`, `OpValue`/`OpError`, `Extension`/`OpDecl` metadata (`Sync`, `Async`,
  `Lazy`) and transactional extension op registration. Duplicate names are rejected
  before backend calls, the whole extension is handed to the backend as one batch, and
  op metadata/registry entries are committed only after the backend install succeeds, so
  failed batches leave previous ops intact, consume no ids and do not register any failed
  op name for lookup or dispatch. Op ids from failed batches are not consumed.
- `OpValue` covers `Void` and `Null` (distinct `undefined`/`null`), `Bool`, `Number`,
  exact decimal-string `BigInt`, `Text`, `Bytes` (`Uint8Array` copy semantics),
  `ArrayBuffer` (distinct copied `ArrayBuffer` bytes) and `Error`.
- `OpState` owning a type-erased `ResourceTable` and typed extension data. Resource ids
  are monotonic `u32`s and are never reused; resources are dropped when taken, removed
  or when the state is dropped; wrong-type lookups/takes leave resources in place; and
  stale/out-of-range ids fail cleanly. `RuntimeCore::op_state`/`op_state_mut` expose host
  access to the core-owned state. `OpDecl::sync_with_state`, `async_op_with_state` and
  `lazy_async_with_state` add state-aware handlers receiving `&mut OpState` alongside the
  existing handler constructors. Sync handlers run with a short-lived state borrow;
  async/lazy starters can move resources into their `'static` futures before dispatch
  releases the borrow, and no `RefCell` borrow is held across backend calls or future
  polling.
- A shared structured exception contract: exported `ExceptionInfo { name, message, stack }`,
  an `EngineError: Error + 'static` trait with `exception() -> Option<&ExceptionInfo>` and
  an `EngineBackend::Error` bound on it, and `CoreError::exception()` for uniform
  inspection without backend-specific exception shapes.
- An engine-neutral module contract: exported `ModuleId(pub u32)` and `ModuleStatus {
  Pending, Evaluated, Rejected(ExceptionInfo) }`, plus a core-owned module source cache
  keyed by specifier. `RuntimeCore::register_module` is idempotent for identical source
  (returning the existing `ModuleId`) and rejects a conflicting source with
  `CoreError::ConflictingModuleSource`; `evaluate_module` resolves a registered specifier
  once and caches the id so repeated calls never re-enter the backend or re-execute side
  effects; `module_status` queries the backend and maps unknown ids to
  `CoreError::UnknownModule` (unknown specifiers fail `evaluate_module` with
  `CoreError::UnknownModuleSpecifier`).
- An operation-centric `EngineBackend` trait with associated `Runtime`/`Error` types,
  atomic batch `install_ops`, `create_runtime`, `eval_script`, `register_module`,
  `evaluate_module`, `module_status`, `resolve_promise`, `reject_promise`, `drain_jobs`,
  timer/immediate hooks `next_timer_deadline`, `has_refed_timers_or_immediates`,
  `run_due_timer` and `run_immediate`, and a default `unhandled_rejections` snapshot hook.
  Timer deadlines are engine-neutral `std::time::Instant`s; the backend owns
  handles/callbacks and runs at most one callback per hook call, while the core owns loop
  liveness and job-drain ordering. `install_ops` is all-or-nothing: on error none of the
  batch may become callable and previously installed ops remain intact, and backends must
  avoid or roll back partial binding mutation. Module compile/link/evaluation failures
  are reported through `ModuleStatus::Rejected`; backend errors remain for engine
  failures outside module evaluation.
- A cloneable `OpDispatcher` and `InstalledOp` binding (`id`, `name`, `mode`, dispatcher)
  shared through core state. Dispatch from a JS callback never re-enters the backend: sync
  results return directly, eager async settlements are queued in the core and flushed
  through `resolve_promise`/`reject_promise` after `invoke`, `evaluate`, `turn`/drain and
  settlement calls return. The dispatcher also exposes shared
  `cancel_promise`/`ref_promise`/`unref_promise` lifecycle methods returning `bool`
  (`false` for unknown or already-settled ids); cancellation drops the driver future
  synchronously and queues `AbortError` without calling the backend, letting the core
  flush settlement after the backend call returns.
- A `RuntimeCore<B>` that owns the backend state, registered ops, module source cache,
  pending op futures and promise ref/unref state, and provides Tokio-driven `turn` /
  `run_until_idle`, exit requests and `unhandled_rejections` snapshots. Each `turn` drains
  jobs/microtasks first, then (while any refed promise, timer or immediate keeps the loop
  alive) runs at most one due timer or queued immediate callback and drains jobs after it.
  If no callback is due, the turn races pending op settlements against the next timer
  deadline with Tokio time so pending ops keep their existing behavior and future timers
  wait without busy-turning. Exit requests are checked before any work; when only unrefed
  promises/timers/immediates remain the turn reports `Idle` without running them (unrefed
  handles may still run while another refed source keeps the loop active, but never hold
  it open). Due timers run before queued immediates and timers are ordered by deadline
  then backend id. Promises created by host `RuntimeCore::invoke` calls keep one-shot
  settlement results readable through `take_promise_result` (JS-initiated ops do not leak
  results into that map). `cancel_promise` removes and drops a pending op's driver future
  immediately, clears its pending/ref state, rejects through the backend with `AbortError`
  and exposes the rejection to host callers; unknown or already-settled ids return
  `UnknownPromise`.
- A `#[cfg(test)]` `MockBackend` inside the crate tests, recording installations,
  evaluations, callback dispatches, promise resolutions, rejections, job drains,
  timer/immediate callback events with optional jobs queued per callback, module
  registrations and evaluations, and unhandled rejection snapshots, with injectable module
  backend errors. It is not part of the public API.

### `crates/thinpack-engine-rquickjs`

[`thinpack-engine-rquickjs`](../crates/thinpack-engine-rquickjs/) implements the seam with
native `rquickjs = "=0.15.0"` (with the existing `loader` feature):

- `RQuickJsBackend` owns an `rquickjs::Runtime` and `Context`, bootstraps a hidden
  internal `globalThis.__thinpack = { ops: {} }` binding plus hidden promise-stub
  helpers keyed by `PromiseId`, and exposes installed ops under `__thinpack.ops.<name>`.
  Thinpack targets Node.js, so the bootstrap adds no public `Deno` global or Deno
  compatibility layer. Module support adds only hidden internal helpers. `install_ops`
  prepares all op functions before touching `__thinpack.ops`, captures prior properties
  and rolls back on a commit error, and stores the shared `OpDispatcher` in the runtime
  only after a successful batch commit, so an install failure leaves previous ops callable
  and none of the failed extension's names visible.
- Sync JS calls convert `undefined`, `null`, boolean, number, bigint, string,
  `Uint8Array`, `ArrayBuffer` and `DataView`/other `ArrayBuffer` views to `OpValue`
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
  `thinpack-engine` exception shape; `CoreError::exception()` exposes name/message/stack
  uniformly. `drain_jobs` drains rquickjs jobs and reports `1` when jobs were pending
  before draining (`0` otherwise) so `Turn::Work` remains accurate. Stored JS callbacks
  take `Ctx` as a parameter instead of capturing it, avoiding a context/function
  reference cycle at runtime teardown.
- Registered modules live in an in-memory source map shared with a minimal
  `rquickjs::loader` resolver/loader enabled through rquickjs's `loader` feature.
  Resolution is deterministic and engine-local: relative specifiers resolve against the
  importing module's directory, absolute specifiers keep their leading root, non-relative
  specifiers are treated as root specifiers, and normalization rejects `..` escapes above
  the root. Unknown modules fail resolution/loading with a `ReferenceError`; there is no
  filesystem or host loader path.
- Root modules use `Module::declare` plus `Module::eval`; modules already loaded as static
  dependencies are retrieved through `Module::import` so QuickJS's loaded-module cache
  shares one module definition and one execution across static imports. Dynamic `import()`
  goes through the same resolver/loader on the job queue. Evaluation promises are observed
  through a hidden `trackModule` helper and Rust `moduleEvaluated`/`moduleRejected` hooks
  sharing an `Rc<RefCell<ModuleStore>>`; no non-`'static` rquickjs handles are stored in
  Rust state and the callbacks do not capture `Ctx`. Synchronous settlement updates status
  immediately; pending promises (including top-level await on async/lazy ops) update after
  op settlements and job drains. Rejection reasons convert to `ExceptionInfo` preserving
  name/message/stack where available, and rejected module evaluation promises are marked
  handled so they do not surface as unhandled rejections.
- JS promises created for async/lazy ops carry their core `PromiseId` on a hidden
  non-enumerable `Symbol("thinpack.promiseId")` accessible only to the bootstrap/helpers.
  Hidden `__thinpack.cancelPromise`, `refPromise` and `unrefPromise` helpers validate that
  symbol and call Rust bridge functions bound to the runtime's shared dispatcher handle.
  Cancellation drops the pending future synchronously (including lazy futures before
  first poll) and queues `AbortError`; the core flushes rejection after
  `evaluate`/backend calls return, rejecting the real JS promise with
  `AbortError: The operation was aborted` while sibling promises continue to settle.
  Double/unknown/settled cancellation returns `false`. Ref/unref update core pending ref
  state so an unrefed promise lets `run_until_idle` terminate while remaining pending
  until refed; unknown/settled ids return `false` without throwing.
- Host `RuntimeCore::invoke` settlements are observable via `take_promise_result` and
  cancellable via `cancel_promise`; cancellation drops the pending Rust future and
  rejects with `AbortError`. For host-invoked promises the rquickjs resolver table has no
  JS stub to settle, while JS-initiated promises settle their real JS Promise stubs.
- rquickjs's `set_host_promise_rejection_tracker` is wired into `RQuickJsRuntime`.
  Currently unhandled rejections are exposed as `ExceptionInfo` snapshots through
  `EngineBackend::unhandled_rejections` / `RuntimeCore::unhandled_rejections`; reasons use
  Error name/message/stack or a best-effort string (`Error` name, no stack) for non-Error
  values, and handled promises are removed so earlier reports clear.
- The bootstrap installs Node-style timer globals `setTimeout`/`clearTimeout`,
  `setInterval`/`clearInterval` and `setImmediate`/`clearImmediate` with basic extra
  callback arguments and timer handles exposing `ref()`, `unref()`, `hasRef()` and
  `refresh()` (`setImmediate` handles omit `refresh`). Callbacks and args stay in a hidden
  JS-side `Map` keyed by backend timer id; a backend-owned `Rc<RefCell<TimerStore>>` stores
  kinds, deadlines, repeating delays, ref state and the FIFO immediate queue, and hidden
  bridge functions schedule, clear, ref/unref, refresh and query timers without retaining
  non-`'static` rquickjs handles. Delays below 1ms (including zero and non-finite values)
  are clamped to 1ms and values above the Node 32-bit max are clamped, without Node
  warning emission. Repeating intervals reschedule from callback time; one-shot timers
  and immediates are removed before invocation; cancellation during callbacks works;
  `refresh()` reschedules from the refresh time. Each timer/immediate callback returns to
  the core so jobs drain after it; `setImmediate` runs after synchronous code and
  microtasks, and `queueMicrotask` remains a plain job. Callback exceptions surface
  through `RQuickJsError::JsException(ExceptionInfo)` and the failed timer/immediate is
  removed (including intervals). Handle `ref`/`unref` state feeds core liveness so unrefed
  handles do not hold `run_until_idle` open. `process.nextTick` and full Node timer
  coercion/warning, `Timeout`/`Immediate` class, numeric-handle coercion and
  `AsyncLocalStorage` semantics are not implemented.

The test-only `RQuickJsBackend::fail_install_after` field and
`RQuickJsError::InstallFailure` variant are compiled only under `#[cfg(test)]`; they are
not part of the public API. Current validation: `cargo test --workspace` passes
(14 `thinpack-engine` tests, 10 `thinpack-engine-rquickjs` tests including the shared
contract suite, 2 `thinpack-engine-legacy` tests, and 4 `thinpack-ops`/`thinpack-ops-macros`
tests); `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets` are clean.
The rquickjs crate has no unsafe code except three `rquickjs` byte-slice accessors, each
documented with `SAFETY:` because bytes are copied before any further JavaScript runs.

## Proposed layering

```
Thinpack capability crates and thinpack-rt
        │  Extension / OpDecl / #[op2] / OpState
        ▼
thinpack-engine (engine-independent op + runtime core)
  - OpDriver + future arena + Tokio reactor
  - ResourceTable, OpState, extensions, scheduling
  - promise IDs, async stubs, lifecycle/timer state
  - module cache and CJS/ESM orchestration
        │  EngineBackend trait
        ├──────────────────────────────┬──────────────────────────┐
        ▼                              ▼                          ▼
thinpack-engine-rquickjs       legacy deno_core/v8x adapter   future engine
(native QuickJS)               (V8/JSC/QuickJS compatibility) (if justified)
```

### 1. Ops and conversions

Keep the extension-facing Rust declarations unchanged. Split `op2` lowering into:

- a shared signature/parser layer that validates `#[op2]` declarations and produces
  backend-neutral metadata;
- a backend lowering layer that emits the callback signature and value conversion for
  V8-shaped handles or rquickjs handles.

The op driver keeps accepting erased futures and a `PromiseId`/`OpId`; the mapping
context is the backend-specific completion hook that turns a Rust result into a JS value
or error. Phase 1 already proves this mapping can be swapped without touching the driver
algorithm.

### 2. Runtime and engine backend

The runtime owns the event-loop state and asks a backend to:

- create a realm/context and dispose it with its embedder state;
- compile/evaluate a script or module and resolve/instantiate module graphs;
- enqueue and drain promise jobs/microtasks and report unhandled rejections;
- deliver settled op results to promise resolvers;
- convert exceptions/stacks and expose the current execution context to callbacks;
- terminate the current execution when cancellation/timeouts require it.

The backend interface is operation-centric rather than a giant portable JS value
hierarchy: start with the smallest surface needed by the op driver, module loader,
promises and capability slices, and expand only when a real extension needs it. Keep
`v8x` compatibility behind one adapter and the rquickjs backend behind another, so the
same extension fixtures can run against both during migration. Thinpack's
Node.js-facing behavior must not depend on Deno globals or Deno-specific runtime APIs.

### 3. Values, buffers and serialization

Separate the existing `ToV8`/`FromV8` compatibility names from the core types over time.
For QuickJS, buffer and typed-array handling must preserve view offsets, sentinels and
shared-memory ownership rules already exercised by Thinpack. The initial rquickjs backend
supports the common scalar/string/buffer/typed-array conversions from the phase-1 crate
and returns explicit errors for unsupported V8-only shapes.

### 4. Modules, promises and event loop

Keep the `ModuleMap` behavior as the contract: one module cache shared by `import`,
`require(esm)`, dynamic import and entry evaluation; keep the loop's phase ordering and
top-level-await lifetime semantics. Implement them against backend hooks, then verify
with the existing packed tests and the shared Node-parity fixtures used by the native
rquickjs backend.

## Phased production migration plan

Each phase keeps the default runtime behavior unchanged until its exit criteria are met.
The default QuickJS runtime remains on `deno_core`/`v8x` until Phase 6.

### Phase 1 — Promote the core and native backend crates (this change)

- Land `crates/thinpack-engine` and `crates/thinpack-engine-rquickjs` as workspace members
  with the strict workspace lint baseline, production documentation and the ported
  contract suites.
- Keep both crates dependency-clean: no `deno_core`, `v8`, or `v8x`; `rquickjs` pinned to
  `=0.15.0` with the `loader` feature; Tokio is the host reactor.
- Do not wire the crates into `thinpack-core`, `thinpack-rt`, or capability crates.
- Exit criteria: both crates pass tests, rustfmt and workspace clippy; runtime behavior
  and pack format are unchanged.

### Phase 2 — Backend seam/facade and legacy `deno_core`/`v8x` adapter

- Introduce the backend facade/selection seam in the runtime while keeping
  `deno_core`/`v8x` as the default backend. Wrap the existing V8-shaped runtime behind an
  adapter that implements the same engine-neutral contract as `RQuickJsBackend`.
- Re-export or alias `thinpack-engine` types from legacy compatibility layers during the
  transition so capability code can move incrementally without source breaks. Keep
  `deno_core` re-exports as compatibility aliases where needed.
- Define the shared backend fixture contract first, so the mock, legacy adapter and native
  rquickjs backend execute the same behavioral assertions. This landed as
  [`thinpack-engine-contract`](../crates/thinpack-engine-contract/), which exposes
  `run_suite(factory)` returning a `ContractFailure` tagged with the failing case name
  (the 18 individual cases stay private to the crate). It covers op installation/duplicate
  rejection and the
  hidden `globalThis.__thinpack.ops` namespace, sync/async/lazy dispatch and host
  invoke, `OpState`/resources, engine-neutral value round trips and errors, promise
  settlement/cancellation/ref-unref lifecycle, structured exceptions and unhandled
  rejection snapshots, module registration/idempotence/relative imports/top-level
  await/rejection status, and timer/immediate ordering/clear/refresh/liveness/callback
  exceptions. The suite runs against `RQuickJsBackend` in its tests and against
  `LegacyBackend` in `crates/thinpack-engine-legacy/tests/contract.rs`.
- Standardize the minimal JavaScript-visible backend contract on `EngineBackend`
  (hidden non-enumerable `globalThis.__thinpack.ops.<name>`, hidden promise lifecycle
  helpers and Node-style timer/immediate globals, with no public `Deno` global) so the
  contract suite stays engine-neutral.
- The default production runtime now installs a hidden non-enumerable frozen
  `globalThis.__thinpack = Object.freeze({ core })` in `crates/thinpack-core/src/bootstrap.js`
  and deletes the public `Deno` global before extension or user scripts run. Production
  JavaScript accesses runtime ops through `globalThis.__thinpack.core` (commonly bound
  locally as `core`/`ops`); packed tests assert that `Deno` is absent and that the
  `__thinpack` descriptor is non-enumerable, non-writable and non-configurable.
- Add [`thinpack-engine-legacy`](../crates/thinpack-engine-legacy/) as an isolated
  compatibility adapter over `deno_core`/`v8x` for contract and differential testing.
  It owns a single `deno_core::JsRuntime`, exposes engine-neutral ops under the hidden
  `__thinpack` namespace, maps `OpValue` across the V8 boundary, bridges async promises,
  installs Node-style timer/immediate globals through backend timer hooks, tracks
  unhandled promise rejections, and compiles/evaluates the registered static ES module
  graph with V8 module APIs so module status and TLA rejection map to the
  engine-neutral `ModuleStatus`. It is not wired into `thinpack-core`, `thinpack-rt`,
  or capability crates; the default `deno_core`/`v8x` runtime remains the active runtime
  with unchanged Node.js behavior.
- Exit criteria: existing tests and packed apps behave identically with the legacy
  adapter; both adapters pass the shared contract suite; no public `Deno` global or
  compatibility API appears; the native backend remains behind an internal/test switch
  only. The contract suite part is now covered by crate tests; wiring a runtime facade
  and extending the adapter to the full legacy loader/`ModuleMap` and capability surface
  remain follow-ups.

### Phase 3 — `op2` macro lowering

- Extract a shared signature/parser layer for `#[op2]` declarations that validates
  attributes and produces backend-neutral metadata. This landed in
  `crates/thinpack-ops-macros` with `crates/thinpack-ops` as the conversion/runtime
  support crate. The supported production subset covers `fast`/`nofast`/`async`/
  `async(lazy)`/`reentrant` declarations, sync/async/lazy ops, sync state-aware ops,
  scalar/string (`String`/`&str`; `Cow<'_, str>` is not supported)/bigint/buffer/
  `Option`/`Result` values, and compile-time diagnostics for unsupported
  V8/serde/object/mutable-buffer shapes. It generates engine-neutral `OpDecl` values over
  `OpValue`; production capability crates still use `deno_core::op2` until the facade and
  compatibility adapter migrate them.
- Add a backend lowering layer: the V8 lowering preserves existing generated code and
  diagnostics; the rquickjs lowering emits native callback and value conversion for the
  supported op signatures (sync, async, lazy, state-aware, buffers/views).
- Preserve `#[op2]` ergonomics and compile-time diagnostics; define explicit errors for
  unsupported object/transferable/SharedArrayBuffer shapes until they are migrated.
- Exit criteria: existing extension op tests compile and pass on both lowerings; new
  engine-neutral op declarations no longer mention V8 handle types. Remaining blockers:
  `OpDecl` constructors are not `const fn` (production `const OPS` tables need changes),
  async state-aware ops and shared `OpState` handles are not exposed, and capability
  crates still need adapters for `JsErrorBox`, `JsBuffer`/V8 handles and `serde` objects.

### Phase 4 — Loader, modules, promises and event-loop integration

- Route Thinpack's `ModuleMap`, entry evaluation, static/dynamic imports, `require(esm)`
  interop, top-level-await lifetime tracking and module rejection policy through the
  engine-neutral module and promise contracts.
- Integrate host/async module loading, Node URL/package resolution and loader diagnostics
  with the native backend's loader hooks; keep `ModuleMap` behavior as the contract.
- Connect microtask/job draining, unhandled rejection reporting, timers/immediates,
  cancellation and loop liveness to the production runtime facade without changing Node
  timing semantics or packed behavior.
- Exit criteria: packed/module/bundled tests and Node-parity fixtures pass on both the
  legacy adapter and native rquickjs; top-level-await and rejection handling are covered
  by shared differential fixtures.

### Phase 5 — Capability migration

- Migrate capabilities one at a time behind the backend seam, starting with the core
  runtime surface (globals, timers, Buffer/typed arrays, process, URL), then filesystem,
  crypto, networking, child processes, worker/VM and the remaining packaged capabilities.
- For each capability, port its extension ops to the shared `#[op2]` lowering, keep the
  Node.js compatibility surface identical, and add differential checks against the legacy
  `v8x` QuickJS backend.
- Do not remove V8/JSC support or capability features that still require the legacy
  backend; report unsupported V8-only shapes as structured errors rather than silently
  diverging.
- Exit criteria: the default QuickJS capability set passes differential and Node
  compatibility suites on native rquickjs; artifact size, cold start and op-dispatch
  benchmarks stay within the gates below.

### Phase 6 — Cutover and legacy adapter retirement decision

- Make native `rquickjs` the default backend for the QuickJS build, keeping the legacy
  `deno_core`/`v8x` adapter available for V8 and JSC until those backends reach parity.
- Remove V8 handle types from engine-neutral hot paths and retire compatibility aliases
  once no capability crate uses them. Decide whether `deno_core` remains the host crate
  with backend selection or `thinpack-engine` becomes the primary runtime host API.
- Keep `deno_core`/`v8`/`v8x` out of `thinpack-engine` and
  `thinpack-engine-rquickjs`; any optional legacy adapter stays isolated and documented.
- Exit criteria: default builds and tests pass on Linux and macOS; CI lint gate is clean
  for both QuickJS and JSC; performance/size gates are recorded; no production path
  requires V8-shaped types for QuickJS.

### Cross-phase gates

Every migration phase must pass these gates before landing:

- **Differential behavior:** a shared fixture suite executes the same scripts, ops,
  promises, modules, timers, structured exceptions and rejection/cleanup cases on the
  legacy `v8x` QuickJS backend and native `rquickjs`, normalizing only engine-specific
  stack frame text.
- **Node compatibility:** the Node compatibility suite runs against default Linux and
  macOS builds, covering packed and unpacked execution with no new skipped cases or
  changed Node observable behavior. Thinpack still exposes no public `Deno` global.
- **CI and lint:** `cargo xtask lint` (rustfmt, workspace clippy with all targets and
  quickjs/JSC checks on macOS), backend-specific tests, and workspace tests pass without
  new warnings. Unsafe stays out of new core code except reviewed, documented `SAFETY:`
  cases in the backend.
- **Performance:** record cold start, packed startup, op dispatch latency, timer/promise
  throughput and module evaluation benchmarks for both backends before each cutover;
  native rquickjs must meet or beat the agreed QuickJS baseline or the difference must be
  measured and justified.
- **Artifact size:** record binary/package sizes for release targets; the packed QuickJS
  runtime is size-sensitive, so the native backend must stay within the agreed size
  budget versus the current QuickJS build.
- **Compatibility invariants:** pack format, linking, capability selection and the
  extension-facing API remain source-compatible unless a change is explicitly scheduled
  and reviewed.

## Known limitations and follow-ups in the phase-1 crates

These are deliberately not solved by promoting the crates; they are required before
runtime wiring or cutover:

- Cancellation drops pending Rust futures and rejects the promise stub (including via
  hidden JS `cancelPromise`/`refPromise`/`unrefPromise` controls), but interrupting or
  terminating currently executing JS (op driver interrupts, timeouts, `AbortSignal`
  propagation into extension APIs) is not implemented. The phase-1 core polls pending ops
  directly so removal drops a future synchronously; production should use the
  future-arena/slab from the op driver for indexed cancellation and waker efficiency.
- Host-visible settlement results are one-shot and retained until taken or the core is
  dropped; promise id/lifetime reuse, eviction for uncollected results and explicit host
  promise ownership rules remain to be designed. Host-invoked promises still have no
  JS-side stub in the rquickjs backend, so the hidden JS lifecycle helpers are only
  directly usable for JS-created op promises.
- Unhandled rejections are exposed as snapshots and keyed by hashed rquickjs promise
  identity. A host reporting/event policy (fatal vs. report at turn boundaries,
  `rejectionhandled` events), stable promise identities without hashing and GC cleanup
  of unhandled entries remain to be designed for the legacy adapter and core.
- Op handlers are still function pointers over `OpValue` slices; `#[op2]` lowering,
  structured object/array/symbol/function conversion, `SharedArrayBuffer`/transferable
  ownership and snapshots stay outside phase 1. State-aware handlers receive
  `&mut OpState` synchronously and can move resources into their `'static` futures; host
  `op_state()`/`op_state_mut()` guards borrow the shared core state, and reentrant op
  dispatch while a state borrow is active is not supported. Resource ids are monotonic
  `u32`s that are never reused and panic on exhaustion; a production resource table should
  consider generational reclamation, host resource finalizers and transfer lists.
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
  integration, and specifier resolution is the deterministic root-relative
  normalization, not Node/Thinpack URL and package resolution. Dynamic `import()` drains
  through the synchronous loader on the job queue, so awaiting host-supplied async module
  sources and loader error policy remain open.
- Module status is tracked per explicitly evaluated specifier. A dependency loaded
  transitively by QuickJS is declared and executed in the shared module cache, but its
  registered `ModuleId` reports `Pending` until the specifier is evaluated through the
  core, at which point the cached QuickJS module is observed. Eager propagation of
  transitive dependency status and top-level-await lifetime/loop policy (for example a
  TLA module awaiting a non-op promise that never settles, or unhandled module rejection
  policy at loop boundaries) remain to be designed with production `ModuleMap`
  integration.
- Extension installation is transactional for backend failures, but there is no uninstall
  or hot-reload path for committed extensions; installed ops live for the lifetime of the
  runtime and re-registering a committed name remains a duplicate error.
- The shared contract suite exists in `crates/thinpack-engine-contract` and runs against
  both the native rquickjs backend and the isolated `thinpack-engine-legacy` adapter.
  Backend-failure injection such as rquickjs's private install rollback hook, dynamic
  `import()` details, V8-specific ops and unsupported-value conversion cases stay in
  backend-specific tests rather than the shared engine-neutral suite.
- `thinpack-engine-legacy` is a contract/differential compatibility adapter, not yet a
  production runtime host: it does not bridge existing `deno_core` extension/`#[op2]`
  registrations, dynamic `import()`, Thinpack's `ModuleMap`/CommonJS loader, workers,
  shared-memory transfer or V8-only capability shapes, and it has no facade/selection
  wiring into `thinpack-core`/`thinpack-rt` yet. Raw V8 calls are isolated in that crate;
  `thinpack-engine` and `thinpack-engine-rquickjs` remain free of V8 dependencies.

## Open questions and risks

- **Lifetime and handle design:** `v8x`/`deno_core` uses scoped `Local<'scope>` handles;
  rquickjs uses `'js` lifetimes. The seam must not force unsafe lifetime erasure or a
  global mutex on every value.
- **Snapshot and inspector features:** V8 snapshots, inspector and cppgc are used by some
  V8-only features; keep them behind the V8 backend rather than leaking them into the
  engine-neutral core. Thinpack's Node.js compatibility surface must not grow a Deno
  runtime API dependency during migration.
- **Async op lowering:** the phase-1 rquickjs lowering covers the signatures exercised by
  the core seam. Generalizing it while preserving `#[op2]` ergonomics and compile-time
  diagnostics is the largest codegen task.
- **Module semantics:** ESM linking, top-level await, eval filenames and stack frames
  differ subtly across engines; they need shared fixtures rather than backend-specific
  assertions.
- **Threading:** Thinpack's default runtime is single-threaded `!Send`; the earlier
  `v8pool` shared-isolate experiments are a separate axis and must not constrain the
  engine seam unless a host profile needs thread-migrating isolates.
- **Size and performance budget:** the default packed QuickJS runtime is size-sensitive;
  every phase must record size, cold-start and op-throughput measurements before the
  default backend changes.

## Tracking items

- [x] Promote the engine-neutral core into `crates/thinpack-engine` with production
  docs, lint compliance and the ported contract tests (OpState/resources, state-aware
  ops, values, exceptions, modules, promises, lifecycle/cancellation, timers/immediates,
  atomic installation).
- [x] Promote the native `rquickjs` backend into `crates/thinpack-engine-rquickjs` with
  hidden `__thinpack` bindings, op/value conversion, modules/TLA, promise lifecycle,
  timers/immediates, exceptions/rejections, atomic install and ported tests.
- [x] Land `docs/engine-agnostic-core.md` describing the production crates, Node.js
  orientation and phased migration plan.
- [x] Define the shared backend contract/fixture suite in
  `crates/thinpack-engine-contract` and run it against native rquickjs and the isolated
  `thinpack-engine-legacy` adapter in workspace tests.
- [ ] Introduce the runtime backend facade/selection seam and legacy `deno_core`/`v8x`
  adapter without changing default behavior.
- [x] Add the shared `#[op2]` parser/metadata crate and engine-neutral `OpDecl`
  lowering (`thinpack-ops-macros`/`thinpack-ops`); the V8 lowering and capability
  migration remain pending.
- [ ] Wire loader/`ModuleMap`, module resolution, promises, unhandled rejections and
  event-loop phases into the production runtime seam.
- [ ] Port capabilities (timers/Buffer/process/URL, fs, crypto, net, child processes,
  worker/VM, remaining caps) one at a time with differential checks.
- [ ] Replace the QuickJS default backend with native rquickjs after Node, differential,
  CI, perf and size gates pass; keep the legacy `deno_core`/`v8x` adapter for V8/JSC
  until parity.
- [ ] Decide whether `deno_core` remains the host crate with backend selection or
  `thinpack-engine` becomes the primary host crate.
