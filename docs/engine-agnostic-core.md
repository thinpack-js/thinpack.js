# Engine seam and native rquickjs backend

## Direction

Thinpack targets Node.js and exposes no public `Deno` global or Deno compatibility
layer. Production runs on the engine-neutral seam and the native `rquickjs` backend;
the WebAssembly capability and migration notes live in
[native-engine-migration.md](native-engine-migration.md).

Constraints:

- Only `rquickjs` (unmodified QuickJS-NG 0.18) is the production JavaScript backend.
  No `deno_core`, `v8x`, `deno_v8`, `deno_error`, V8 or JSC production dependency remains.
- QuickJS-NG 0.18 is used **unmodified** (zero QuickJS C patches); missing JS
  engine behavior is solved in Rust/JS or documented as a limitation.
- WebAssembly uses WAMR 2.4.6 built from pinned upstream sources with Thinpack's
  three minimal host-side patches (`scripts/link-kit/wamr/table-grow.patch`,
  `memory-grow.patch`, and `memory-import.patch`). Link kits compile
  `thinpack-rt` with `thinpack-engine/static-wamr` and ship static
  `inputs/libiwasm.a` on all 7 targets (including static musl), which linker GC
  eliminates to 0 bytes unless the `wasm` capability is selected (avoiding any
  runtime shared-library extraction). Dynamic loading (`dynamic-wamr`) remains
  available as a dev/override fallback.
- AOT (`tsn`/`scriptc`) is deferred and is not part of `RuntimeCore`; any future AOT
  pipeline is a separate compile-time tool.
- Keep strict workspace lints: no undocumented unsafe, no reasonless allowances, no new
  warnings under `cargo xtask lint`.

## Crate layout

```
thinpack-rt / capability crates / thinpack-loader / thinpack-core
                         │  Extension / OpDecl / #[op2] / OpState
                         ▼
                  thinpack-engine
  OpState + resources, OpValue/JsError, Extension/OpDecl, dispatcher,
  RuntimeCore event loop (Tokio), module registry, RQuickJsRuntime
                         │
                         ▼
         thinpack-engine::rquickjs
  Runtime/Context, hidden __thinpack.core/ops/timers, values & serde ops,
  async promises, structured clone/SAB, module resolver/loader hooks
                         │
        optional thinpack-wasm capability (static libiwasm.a in link kits; dynamic fallback)
```

- **`thinpack-engine`**: engine-neutral runtime core.
  - `OpValue` (including structured `Array`/`Object` and ephemeral `MutableBytes`),
    `JsError` (name/message plus string properties), `OpState`/typed `ResourceTable`.
  - `Extension`/`OpDecl` metadata with atomic op installation; sync, async and lazy
    handlers; sync/async shared `Rc<RefCell<OpState>>` handlers.
  - `RQuickJsRuntime` boundary: runtime creation, batch op install, script evaluation,
    module registration/evaluation/status/loader hooks, promise settlement, job draining,
    timers/immediates and unhandled rejection snapshots.
  - `RuntimeCore`: owns op registry, promise/future state, module registry and the
    Tokio-driven `turn`/`run_until_idle` loop (jobs, due timers before immediates, exit
    requests, ref/unref liveness, cancellation).
  - `ModuleLoader`/`ModuleHost`/`JsError`: synchronous host resolution/loading and
    same-realm JS helper calls for loader hooks.
- **`thinpack-engine` (`rquickjs` backend module)**: `RQuickJsRuntime` on `rquickjs = "=0.15.0"`.
  - Hidden non-enumerable `__thinpack` and frozen `__thinpack.core` facade; no public
    `Deno` global. Facade covers ops alias, promise ref/unref/cancel, timers/immediates,
    `evalContext`, `getPromiseDetails`, async context slot, exception/rejection hooks,
    error classes, memory usage and structured clone.
  - Value conversion includes `undefined`/`null`/primitives/BigInt/strings, `Uint8Array`,
    `ArrayBuffer`/views, arrays, plain objects, errors with properties and in-place
    mutable-buffer writeback (`ArrayBuffer` views, including DataView/typed arrays).
  - `serialize`/`deserialize` use QuickJS's object codec with a thinpack wrapper for
    host-object `deserializers`/`brand`, built-in `Error` subclasses and `DOMException`,
    transferable ArrayBuffers, uncloneable values and SharedArrayBuffer. In-process SAB
    backing stores are reference-counted globally so worker isolates and
    `Atomics.wait`/`notify` share memory.
  - Synchronous module resolver/loader supports registered sources, host loader
    responses/preloaded sources, JSON modules, dynamic imports and host bridge globals,
    with clean reentrancy errors and rejection status tracking.
  - Node-style timer/immediate globals, core timer APIs over a Rust metadata store, and a
    dedicated engine-hooked `process.nextTick` queue draining strictly ahead of Promise
    microtasks; callbacks stay in JS maps, jobs drain after each callback, callback
    exceptions remove the handle.
  - Capability-gated `.node` Node-API addon bridge (`[modules.napi]`): extracts host or
    packed payload bytes and calls `napi_register_module_v1` (or legacy
    `napi_module_register`) through exported `napi_*`/`node_api_*` entry points backed by
    QuickJS, covering the entry points used by `better-sqlite3`, `@swc/core`,
    `unrs-resolver`, and common addon APIs including errors, buffers, typed arrays,
    external values, finalizers, threadsafe functions and module filename lookup;
    `thinpack-link` emits canonical symbol export flags on Linux GNU, macOS, and Windows
    only when `napi` is selected (zero dynamic `napi_*` symbols exported otherwise; see
    [Compatibility gaps](gaps.md#native-addons)).
- **`thinpack-ops` / `thinpack-ops-macros`**: portable `#[op2]` support over `OpValue`.
  - Supported production shapes: scalars/Options/Results, `#[string]`, `#[number]`,
    `#[smi]`, `#[bigint]`, `#[buffer]` borrowed/owned/mutable sync buffers,
    `#[buffer] JsBuffer`, `#[serde]` structured values, `OpState` variants, sync/async/lazy
    ops, `const fn` ops and `required(N)` arity checks; legacy `fast`/`nofast`/`reentrant`
    flags are accepted for source compatibility.
  - `JsErrorBox`/`JsErrorClass` and `IntoOpError` preserve class/message and string
    properties (`code`, `url`, custom `stack`); NUL-delimited messages are preserved.
- **Embedded `contract` suite (`crates/thinpack-engine/src/rquickjs/contract`)**: shared behavioral cases exercised by the rquickjs
  backend tests (hidden namespace, ops/state/resources, values/errors, promises/timers,
  modules/TLA, core facade and module host loader).
- **`thinpack-wasm` + rquickjs WebAssembly binding**: safe wrapper over WAMR 2.4.6
  built from pinned upstream sources plus `scripts/link-kit/wamr/{table-grow,memory-grow,memory-import}.patch`
  (interpreter-only, no AOT/JIT/WASI/multi-module), supporting both static linkage
  (`static-wamr` via `inputs/libiwasm.a`, used by all link kits including static musl with
  zero runtime extraction and linker GC elimination when unused) and dynamic loading
  (`dynamic-wamr` for dev/override builds). The rquickjs backend lazily materializes
  `globalThis.WebAssembly` when `[modules.wasm]` is selected.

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
  source registration. Module rejections expose `JsError` (name/message/stack/code/
  properties) and do not leak evaluation promises into unhandled rejections.
- `JsError` and exceptions preserve additional string properties via
  `Symbol.for("errorAdditionalPropertyKeys")` and a `code` fallback.

## Current status and known gaps

- The runtime, loader, worker, VM, FFI, SQLite and builtin crates are migrated to
  `thinpack-engine`/`rquickjs`; `thinpack-ffi` uses `libffi` and `libloading` directly.
- `node:http` uses the streaming Rust `httparse` HTTP/1.1 parser
  (`crates/node/builtins/src/http/parser.rs`), `fetch` uses the native Rust HTTP/1.1 +
  `tokio-rustls` client with streaming `gzip`/`deflate`/`deflate-raw`/`br` decompression
  (`crates/node/fetch`, `thinpack-node-fetch`), and `WebSocket` is a standalone RFC 6455
  client (`[modules.websocket]`, `crates/node/builtins/src/websocket/websocket.js`).
  `WebAssembly` (`[modules.wasm]`) statically links WAMR 2.4.6 (`inputs/libiwasm.a`) in
  link-kit builds (eliminated by linker GC to 0 bytes when unselected, with zero runtime
  extraction and full static musl / `noexec` support; `dynamic-wamr` remains available for
  dev overrides). `Intl` (`[modules.intl]`, `crates/node/intl`) and Node-API
  (`[modules.napi]`) are capability-gated.
- Async-local context is propagated in the JS layer around timers, microtasks, promise
  handlers and explicit scopes because unmodified QuickJS-NG 0.18 lacks per-reaction
  before/after promise hooks and job context hooks.
- Worker/SAB: in-process SAB sharing works; cross-process SAB, broadcast delivery,
  WebAssembly.Module transfer and full structured-clone host object semantics are not
  implemented. MessagePort transfer depends on caller `deserializers`.
- `core.loadExtScript` cannot resolve lazy `ext:` extension sources because
  `thinpack-engine` does not expose lazy extension-source metadata to backends.
- Performance/size: `OpValue` copies buffer arguments/results across the seam; QuickJS
  sources stay unmodified (WAMR carries three minimal host-side patches:
  `table-grow.patch`, `memory-grow.patch`, and `memory-import.patch`), and unmodified
  QuickJS parses large lexical scopes quadratically (the packed 50k-declaration startup
  fixture documents this).
- Error/property capture: `JsError` carries `name`/`message`/`stack`/`code`/
  `properties`; rejections without a JS object still use best-effort string conversion.

## Migration phases (summary)

Track detailed phase gates in [native-engine-migration.md](native-engine-migration.md):

1. Engine seam production features are landed: extension sources, structured values,
   shared state, serde/buffers, core facade, module loader hooks, structured clone/SAB.
2. Capability ops and `thinpack-ops` migration is landed, including FFI, SQLite, VM and
   loader hooks; no `deno_core`/`deno_error`/`v8x` dependency remains.
3. `thinpack-core`, `thinpack-loader`, `thinpack-rt` and builtins run on rquickjs with
   node/timer globals, module loading and hidden `__thinpack.core`.
4. WebAssembly support is landed: `thinpack-wasm` binds WAMR 2.4.6 statically via
   `inputs/libiwasm.a` (`static-wamr`) in link kits (with `dynamic-wamr` fallback for dev
   builds), supporting `Memory.grow`, imported `Memory`, `Table.grow`, and trap stack
   frames, and the rquickjs backend installs a lazy `WebAssembly` binding when `wasm` is
   selected.
5. Cutover/deletion is landed; keep packed + Node suites and `cargo xtask lint`
   (warning-deny Rust 1.99.1) green.
