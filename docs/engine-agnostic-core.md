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
  (`Sync`, `Async`, `Lazy`) and atomic extension op registration;
- an operation-centric `EngineBackend` trait with associated `Runtime`/`Error` types,
  `install_op`, `create_runtime`, `eval_script`, `resolve_promise`, `reject_promise` and
  `drain_jobs`;
- a cloneable `OpDispatcher` and `InstalledOp` binding (`id`, `name`, `mode`,
  dispatcher) shared through core state. Dispatch from a JS callback never re-enters the
  backend: sync results return directly, eager async settlements are queued in the core
  and flushed through `resolve_promise`/`reject_promise` after `invoke`, `evaluate`,
  `turn`/drain and settlement calls return;
- a `RuntimeCore<B>` that owns the backend state, registered ops and pending op
  futures, tracks promise ref/unref state, and provides Tokio-driven `turn` /
  `run_until_idle` plus exit requests;
- a `#[cfg(test)]` `MockBackend` recording installations, evaluations, callback
  dispatches, promise resolutions, rejections and job drains.

[`experiments/engine-core-rquickjs/`](../experiments/engine-core-rquickjs/) implements
the seam with native `rquickjs = "=0.15.0"`:

- `RQuickJsBackend` owns an `rquickjs::Runtime` and `Context`, bootstraps
  `globalThis.Deno = { core: { ops: {} } }` plus hidden promise-stub helpers keyed by
  `PromiseId`, and exposes installed ops under `Deno.core.ops.<name>`.
- Sync JS calls convert `undefined`/boolean/number/string/`Uint8Array` arguments to
  `OpValue` and convert `Void`/`Bool`/`Number`/`Text`/`Bytes` results back (`Bytes` is a
  `Uint8Array`). Other argument shapes (including `null`, objects and other typed
  arrays) throw a `TypeError`; `OpValue::Error` throws a JS error preserving the
  class/name and message. Async and lazy calls return real JS Promises whose stubs are
  resolved or rejected when the core flushes later settlements.
- `eval_script` converts script results to `OpValue` and reports script, op and queued
  job exceptions as structured `JsException` values with name/message/stack through
  `RQuickJsError`. `drain_jobs` drains rquickjs jobs and reports `1` when jobs were
  pending before draining (`0` otherwise) so `Turn::Work` remains accurate. Stored JS
  callbacks take `Ctx` as a parameter instead of capturing it, avoiding a
  context/function reference cycle at runtime teardown.

Validation: `cargo test` in `experiments/engine-core/` passes 9 tests (the 7 original
core tests plus op installation, JS-style callback dispatch and queued eager settlement
flushes after `evaluate` and job drain). `cargo test` in
`experiments/engine-core-rquickjs/` passes 7 tests covering sync conversions and thrown
errors, async/lazy Promise settlement through Tokio futures with `.then` chaining,
rejection name/message preservation, script/sync/job exception reporting, microtask and
Promise ordering with idle termination, promise ref/unref behavior and exit requests.
Both passed on Linux with rquickjs 0.15.0; modules, timers/immediates and the shared
fixture suite are not covered yet.

Follow-ups discovered while building the slice:

- `CoreError::Backend(E)` still carries backend errors opaquely. The rquickjs backend
  has a structured `JsException`/`RQuickJsError`, but a shared engine-neutral exception
  and stack contract (and unhandled Promise rejection reporting; QuickJS's rejection
  tracker is not wired yet) still needs to be defined for the `v8x` adapter and core.
- Promises allocated by host `RuntimeCore::invoke` calls have no JS stub in the rquickjs
  backend, so their settlements are currently ignored by the JS-side resolver table.
  Host-visible promise results, explicit host promise ownership and promise id/lifetime
  reuse remain to be designed.
- Op handlers are still function pointers over `OpValue` slices; `OpState`, resource
  tables, `#[op2]` lowering, module/ESM evaluation, top-level await, timers/immediates,
  cancellation/interrupts, richer typed-array/object conversion and snapshots stay
  outside the prototype.
- Extension installation metadata is committed before each `backend.install_op` call;
  a mid-batch backend failure leaves earlier ops installed. Transactional rollback or
  an uninstall hook is needed when extension installation failures become observable.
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
  ops, Promise settling and job draining; modules, timers and shared fixtures remain).
- [ ] Extract op-driver/extension/resource/event-loop state from V8-specific types.
- [ ] Add a production second backend adapter and make the shared fixture suite run on
  both engines.
- [ ] Port QuickJS module/promise/fs slices with differential checks.
- [ ] Decide whether `deno_core` remains the host crate (with backend selection) or the
  engine-neutral core lives in a new crate consumed by Thinpack extensions.
