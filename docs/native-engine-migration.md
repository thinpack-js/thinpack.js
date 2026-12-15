# Native engine migration: remove `deno_core`/`v8x` and add optional WebAssembly

## Goal

Make the rquickjs engine the only production JavaScript backend in this branch, with:

- no `deno_core`, `v8x`, `deno_v8`, `deno_error`, or V8/JSC backend dependency in the
  workspace;
- optional WebAssembly support on the rquickjs backend through a small, embeddable
  runtime;
- AOT compilation is explicitly **out of scope for now**.

This is a runtime replacement, not a dependency edit: the current production crates use
`deno_core`'s V8-shaped extension/op/module/worker APIs directly.

## Current dependency inventory

After removing `thinpack-engine-legacy`, the new engine crates
(`thinpack-engine`, `thinpack-engine-rquickjs`, `thinpack-engine-contract`,
`thinpack-ops`, `thinpack-ops-macros`) have no `deno_core`/`v8x` dependency. The
remaining production surface is:

- 27 workspace manifests and ~107 Rust files referencing `deno_core`/`v8x`.
- 363 `#[op2]` declarations (mostly string/buffer/scalar/optional/result shapes, plus
  12 `#[serde]` ops and a handful of V8/resource/object ops).
- `thinpack-core` runtime/bootstrap/builtins/worker/SAB/store and error plumbing.
- `thinpack-loader` (~2.3k lines of ESM/CJS resolution, hooks, V8 module APIs and
  `require(esm)`).
- capability crates including fs/net/tls/http2/dgram/dns/crypto/child_process/cluster/
  worker_threads/sqlite/vm/ffi/sea/zlib/url/process/os; direct V8 use is concentrated in
  sqlite, vm, loader hooks/module bridge and worker serialization.

`v8x` also carries 93 QuickJS patches (`patches/quickjs-*.patch`) used for Node
compatibility, module introspection, error stacks, async stacks, promise/TLA behavior,
Temporal data, and parser/scope performance. Moving to rquickjs's QuickJS-NG 0.18
requires auditing these patches against upstream 0.18 and porting the ones still needed.

## WebAssembly decision

`v8x`'s QuickJS backend uses **WAMR (WebAssembly Micro Runtime)** in interpreter-only
mode (`WAMR_BUILD_INTERP=1`, `WAMR_BUILD_FAST_INTERP=1`, `AOT=0`, `JIT=0`) with
`SIMD`, `REF_TYPES`, `BULK_MEMORY`, `DUMP_CALL_STACK`, and a handful of patches:

- reserve the full 4 GiB virtual address space for wasm32 linear memory so
  `memory.grow` never relocates views held by JS;
- host-side `memory.grow` and `table.grow` callbacks/APIs;
- async termination and call-stack capture for traps/stack traces;
- null funcref globals and live imported globals;
- exported function index introspection and module error reporting;
- portable `INVOKE_NATIVE_GENERAL` on Windows ARM64.

The built runtime cost is about **217 KB** and is proven against Thinpack's undici
`llhttp` wasm payload and Node compatibility tests. Alternatives checked:

- `wasmi` 2.0.6 (pure Rust, full proposal coverage, SIMD): a minimal validate-and-load
  release probe built to **1.6 MB**, too large for the size-sensitive QuickJS runtime,
  though it needs no CMake/C toolchain.
- `wasm3`/`wasm3x`: smaller but weaker Wasm proposal coverage and less suitable for
  browser/Node `WebAssembly` semantics.

Decision: use **WAMR interpreter-only with the v8x patch set**, isolated in a
Thinpack-owned `thinpack-wasm` crate with an engine-neutral host/FFI surface and a
rquickjs JS `WebAssembly` binding. Keep the WAMR build independent of any JS engine so a
future engine backend or host path can use the same wasm implementation.

WAMR must be **optional at link time**, not linked into every template: most JS apps do
not use WebAssembly. In the current v8x runtime WAMR is compiled into the static engine
library, so every binary carries it (~217 KB). For the rquickjs/template design, make
`WebAssembly` a capability selected by the link kit like the Node builtins:

- add a `wasm` capability/module with `globals = ["WebAssembly"]` (or equivalent engine
  descriptor); its link-kit object is only pulled in when selected;
- `node:http` and `fetch` depend on `wasm` because the undici/llhttp parser is a wasm
  payload; apps that never use them do not link WAMR;
- `--with wasm` covers dynamic references not visible to static analysis;
- when the capability is absent, the runtime omits `WebAssembly` (or reports the normal
  omitted-capability error), keeping templates without wasm small.

Do not use an OS shared library (`dlopen`/`.so`/`.dll`) as the default: packed Thinpack
executables are single-file, offline artifacts and must not require a separate WAMR
library at runtime (and static/musl targets, Windows signing and macOS hardened runtime
make that fragile). Optional static link-time selection is the right trade-off. The
vendored/source packaging for WAMR (pruned vendor directory vs. a maintained fork) is the
first implementation decision to settle.

## AOT is deferred

`EngineBackend` is intentionally a runtime-engine host seam: script/module evaluation,
promises, timers, op dispatch and host values. AOT compilers (`tsn`/`scriptc`) are
compile-time whole-program tools, so they do not belong behind `EngineBackend`; forcing
them into it would only bloat the runtime trait. If AOT is revisited later it needs a
separate build-time pipeline (analysis + native codegen + explicit host FFI), not a third
runtime backend. It is deferred from this branch so it does not block the runtime
cleanup.

## Phased removal plan

1. **Engine seam production features:** extension source bundles, shared `OpState`,
   structured/object/serde op values, resources, async/future ops, module loader hooks,
   worker/SAB store, and the `__thinpack.core` compatibility facade on rquickjs.
2. **Op migration:** extend `thinpack-ops` to cover production op shapes and migrate
   capability crates off `deno_core::op2`; replace `JsBuffer`/`JsErrorBox`/serde and
   direct V8 helpers with engine-neutral equivalents.
3. **Core/loader migration:** move `thinpack-core`, `thinpack-loader` (ESM/CJS/hooks),
   `thinpack-rt` and builtins to rquickjs. This is the critical path because the loader
   and Node compatibility behavior are currently built on V8 APIs.
4. **WASM:** land `thinpack-wasm` (WAMR) and register `WebAssembly` in the rquickjs
   runtime; verify llhttp wasm and Node compatibility tests.
5. **Cutover/deletion:** switch the default runtime to rquickjs, delete `deno_core`,
   `v8x`, `deno_ffi`/`v8x` patches, JSC/V8 features and old `#[op2]` glue; update
   xtask/CI/link-kit docs and third-party notices.

## Risks and gates

- **Node compatibility:** v8x's patched QuickJS and `deno_core` currently carry a large
  amount of Node-observable behavior; the existing packed, module, runtime and Node
  compatibility suites are the gate for each migration slice.
- **Loader/worker complexity:** ESM/CJS interop, loader hooks, `require(esm)`, TLA,
  shared array buffers and worker isolates must be redesigned over rquickjs rather than
  mechanically converted.
- **Artifact size:** the WAMR choice keeps the wasm cost near the existing ~217 KB;
  wasm runtime size and packed runtime size remain release gates.
