# Engine seam and native rquickjs backend

## Direction

Thinpack targets Node.js and exposes no public `Deno` global or Deno compatibility
layer. Production still runs on `deno_core`/`v8x` while the runtime, loader and capability
crates are migrated to the engine-neutral seam and native `rquickjs` backend. The target
state, WebAssembly capability and phased removal plan live in
[native-engine-migration.md](native-engine-migration.md).

Constraints:

- Only `rquickjs` (unmodified QuickJS-NG 0.18) is the production JavaScript backend at
  cutover. No `deno_core`, `v8x`, `deno_v8`, `deno_error`, V8 or JSC production
  dependency remains.
- QuickJS and WAMR are used **unmodified**; missing behavior is solved in Rust/JS or
  documented as a limitation rather than carried as C patches.
- WebAssembly is an optional link-time capability (unmodified upstream WAMR), not linked
  into every template.
- AOT (`tsn`/`scriptc`) is deferred and is not part of `EngineBackend`; any future AOT
  pipeline is a separate compile-time tool.
- Keep strict workspace lints: no undocumented unsafe, no reasonless allowances, no new
  warnings under `cargo xtask lint`.

## Crate layout

```
thinpack-rt / capability crates / thinpack-loader / thinpack-core
                         │  Extension / OpDecl / #[op2] / OpState
                         ▼
                  thinpack-engine
  OpState + resources, OpValue/OpError, Extension/OpDecl, dispatcher,
  RuntimeCore event loop (Tokio), module registry, EngineBackend trait
                         │
                         ▼
            thinpack-engine-rquickjs
  Runtime/Context, hidden __thinpack.core/ops/timers, values & serde ops,
  async promises, structured clone/SAB, module resolver/loader hooks
                         │
              optional thinpack-wasm (unmodified WAMR)
```

- **`thinpack-engine`**: engine-neutral runtime core.
  - `OpValue` (including structured `Array`/`Object` and ephemeral `MutableBytes`),
    `OpError` (name/message plus string properties), `OpState`/typed `ResourceTable`.
  - `Extension`/`OpDecl` metadata with atomic op installation; sync, async and lazy
    handlers; sync/async shared `Rc<RefCell<OpState>>` handlers.
  - `EngineBackend` seam: runtime creation, batch op install, script evaluation,
    module registration/evaluation/status/loader hooks, promise settlement, job draining,
    timers/immediates and unhandled rejection snapshots.
  - `RuntimeCore<B>`: owns op registry, promise/future state, module registry and the
    Tokio-driven `turn`/`run_until_idle` loop (jobs, due timers before immediates, exit
    requests, ref/unref liveness, cancellation).
  - `ModuleLoader`/`ModuleHost`/`ModuleError`: synchronous host resolution/loading and
    same-realm JS helper calls for loader hooks.
- **`thinpack-engine-rquickjs`**: `RQuickJsBackend` on `rquickjs = "=0.15.0"`.
  - Hidden non-enumerable `__thinpack` and frozen `__thinpack.core` facade; no public
    `Deno` global. Facade covers ops alias, promise ref/unref/cancel, timers/immediates,
    `evalContext`, `getPromiseDetails`, async context slot, exception/rejection hooks,
    error classes, memory usage and structured clone.
  - Value conversion includes `undefined`/`null`/primitives/BigInt/strings, `Uint8Array`,
    `ArrayBuffer`/views, arrays, plain objects, errors with properties and in-place
    mutable-buffer writeback (`ArrayBuffer` views, including DataView/typed arrays).
  - `serialize`/`deserialize` use QuickJS's object codec with a thinpack wrapper for
    host-object `deserializers`/`brand`, transferable ArrayBuffers, uncloneable values
    and SharedArrayBuffer. In-process SAB backing stores are reference-counted globally so
    worker isolates and `Atomics.wait`/`notify` share memory.
  - Synchronous module resolver/loader supports registered sources, host loader
    responses/preloaded sources, JSON modules, dynamic imports and host bridge globals,
    with clean reentrancy errors and rejection status tracking.
  - Node-style timer/immediate globals and core timer APIs over a Rust metadata store;
    callbacks stay in JS maps, jobs drain after each callback, callback exceptions remove
    the handle.
- **`thinpack-ops` / `thinpack-ops-macros`**: portable `#[op2]` support over `OpValue`.
  - Supported production shapes: scalars/Options/Results, `#[string]`, `#[number]`,
    `#[smi]`, `#[bigint]`, `#[buffer]` borrowed/owned/mutable sync buffers,
    `#[buffer] JsBuffer`, `#[serde]` structured values, `OpState` variants, sync/async/lazy
    ops, `const fn` ops and `required(N)` arity checks; legacy `fast`/`nofast`/`reentrant`
    flags are accepted for source compatibility.
  - `JsErrorBox`/`JsErrorClass` and `IntoOpError` preserve class/message and string
    properties (`code`, `url`, custom `stack`); NUL-delimited messages are preserved.
- **`thinpack-engine-contract`**: shared behavioral cases exercised by the rquickjs
  backend tests (hidden namespace, ops/state/resources, values/errors, promises/timers,
  modules/TLA, core facade and module host loader).
- **`thinpack-wasm`**: standalone safe wrapper over unmodified upstream WAMR 2.4.6
  (interpreter-only, no AOT/JIT/WASI/multi-module). Upstream wasm-c-api gaps are
  documented in that crate (host memory/table grow stubs, relocating memory base, call
  stack details, imported memories/tables, `v128`/`funcref` call gaps).

## Runtime behavior contract

- Extension registration rejects duplicate op names before any backend call, installs
  ops as one batch, then initializes `OpState` and executes startup scripts. Decoded
  embedded sources are validated before side effects.
- Op dispatches never re-enter the backend from JS callbacks: sync results return
  directly; eager async settlements are queued and flushed after backend calls return.
  Cancellation drops the future and rejects with `AbortError`.
- Loop liveness is ref-driven: refed promises/timers/immediates keep `run_until_idle`
  alive; unrefed handles can still run while other work holds the loop but never hold it
  open. Exit requests win before work; unhandled rejections are exposed as snapshots.
- Modules evaluate once and cache their `ModuleId`; unknown modules have distinct errors
  from conflicting/duplicate registration; host-loaded entries conflict with later
  source registration. Module rejections expose `ExceptionInfo` (name/message/stack/code/
  properties) and do not leak evaluation promises into unhandled rejections.
- `OpError` and exceptions preserve additional string properties via
  `Symbol.for("errorAdditionalPropertyKeys")` and a `code` fallback.

## Known gaps to close during production migration

- `thinpack-core`, `thinpack-loader`, `thinpack-rt`, `thinpack-node-internals` and all
  capability crates still use `deno_core`/`v8x` extensions and V8 handles; production
  `thinpack-rt` still links the old runtime until the cutover.
- Loader integration: production ESM/CJS/`ModuleMap` resolution, `require(esm)`,
  top-level-await lifetime policy, transitive module status, import attributes, loader
  hooks thread and Node error stacks/codes need wiring to `ModuleLoader`/runtime APIs.
- Async module loading is not supported by the current synchronous loader seam; host
  hooks that need I/O use the loader thread bridge or run synchronously.
- Production `ffi` currently wraps `deno_ffi`; it must be replaced or dropped before
  removing `deno_core`. `sqlite`, `vm`, loader hook functions and `node-internals` UTF-8
  ops contain direct V8/scope code requiring engine-neutral or backend-native designs.
- Worker/SAB: in-process SAB sharing works; cross-process SAB, broadcast delivery,
  WebAssembly.Module transfer and full structured-clone host object semantics are not
  implemented. MessagePort transfer depends on caller `deserializers`.
- Timer compatibility is intentionally partial: no full Node `Timeout`/`Immediate` class,
  numeric handle coercion/warnings, abort-signal wiring, ideal-cadence interval drift or
  `AsyncLocalStorage` propagation; event loop phases are a simplified Tokio model rather
  than libuv's full phase snapshot.
- `core.loadExtScript` cannot resolve lazy `ext:` extension sources until the runtime
  exposes extension lazy-source metadata to the backend.
- Performance/size: `OpValue` copies buffer arguments/results across the seam; hot
  buffer ops should eventually avoid extra copies. QuickJS/WAMR source must stay
  unmodified, and bootstrap/facade JS is currently embedded uncompressed.
- Error/property capture: `ExceptionInfo` carries `name`/`message`/`stack`/`code`/
  `properties`; rejections without a JS object still use best-effort string conversion.
- WebAssembly binding is not wired yet: `thinpack-wasm` is standalone; the rquickjs
  `WebAssembly` JS API, capability selection (`wasm`/http/fetch dependencies) and link-kit
  optional inclusion remain to be implemented.

## Migration phases (summary)

Track detailed phase gates in [native-engine-migration.md](native-engine-migration.md):

1. Engine seam production features (mostly landed: extension sources, structured
   values, shared state, serde/buffers, core facade, module loader hooks, structured
   clone/SAB, unmodified WAMR crate).
2. Migrate capability ops to `thinpack-ops` and remove direct `deno_error`/`deno_core`
   usage from capability crates; replace direct V8/Rust glue in sqlite/vm/loader hooks/
   node-internals.
3. Move `thinpack-core`, `thinpack-loader`, `thinpack-rt` and builtins to the rquickjs
   seam, including node/timer globals, module loading and `__thinpack.core`.
4. Wire optional WASM capability (`thinpack-wasm` + rquickjs `WebAssembly` binding)
   and verify llhttp/undici and Node compatibility.
5. Cut over default runtime to rquickjs, delete `deno_core`/`v8x`/`deno_ffi`/V8/JSC
   paths, update xtask/link-kit/licenses/CI/docs and validate packed + Node suites plus
   warning-deny Rust 1.99.1 lint.

Each phase gates on existing packed/module/Node compatibility suites plus
`cargo xtask gen --check`, `cargo xtask lint`, and `cargo test --workspace`.
