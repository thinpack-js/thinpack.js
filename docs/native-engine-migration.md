# Native engine migration: remove `deno_core`/`v8x` and add optional WebAssembly

## Status

The rquickjs cutover is landed in this branch: `deno_core`, `v8x`, `deno_ffi` and
`deno_error` are gone from the workspace, production crates use `thinpack-engine`
(with its `rquickjs` backend module), and `node:http`/fetch use a pure-JavaScript HTTP parser.
WebAssembly now loads a WAMR 2.4.6 shared library dynamically via
`thinpack-wasm`; no WAMR code is linked into runtime templates. Link kits build the shared
library from pinned upstream sources with a single host-side `wasm_table_grow` patch
(`scripts/link-kit/wamr/table-grow.patch`), and `thinpack pack` embeds it only in payloads whose
`WebAssembly` use selects the `wasm` capability. The sections below retain the migration
scope, design constraints and historical WASM decision; the dependency inventory is the
initial migration snapshot rather than a current tree count.

## Goal

Make the rquickjs engine the only production JavaScript backend in this branch, with:

- no `deno_core`, `v8x`, `deno_v8`, `deno_error`, or V8/JSC backend dependency in the
  workspace;
- optional WebAssembly support on the rquickjs backend through a small, embeddable
  runtime;
- AOT compilation is explicitly **out of scope for now**.

This was a runtime replacement, not a dependency edit: the starting production crates used
`deno_core`'s V8-shaped extension/op/module/worker APIs directly.

## Initial dependency inventory

The engine crates
(`thinpack-engine`, including its `rquickjs` backend and embedded `contract` suite,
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
Temporal data, and parser/scope performance. Thinpack uses unmodified upstream
QuickJS-NG 0.18 as vendored by `rquickjs` (zero QuickJS C patches), and builds pinned
upstream WAMR 2.4.6 with only a single minimal host-side `wasm_table_grow` patch
(`scripts/link-kit/wamr/table-grow.patch`). Other missing behaviors are handled in the
Rust/JS layer, accepted as documented compatibility gaps, or evaluated against upstream APIs.

## WebAssembly decision

`v8x`'s QuickJS backend uses **WAMR (WebAssembly Micro Runtime)** in interpreter-only
mode (`WAMR_BUILD_INTERP=1`, `WAMR_BUILD_FAST_INTERP=1`, `AOT=0`, `JIT=0`) with
`SIMD`, `REF_TYPES`, `BULK_MEMORY`, `DUMP_CALL_STACK`, and a handful of v8x WAMR
patches. Thinpack targets **unmodified upstream WAMR 2.4.6** (`WAMR-2.4.6`, commit
`0fa421193212b3fb45c7f59ec53662cc2851fcc7`) and does not carry v8x's WAMR patches.
The `thinpack-wasm` crate and its source acquisition are deferred to a follow-up PR
rather than vendoring the ~325k-line upstream WAMR/SIMDe C tree into this migration
change; when added, the pinned upstream source must stay unmodified and be supplied via
a Cargo/CMake dependency or submodule without patch files.

Known gaps observed when evaluating unpatched upstream WAMR 2.4.6 (to handle at the
Rust/JS binding layer or document as limitations when the crate lands):

- host `wasm_memory_grow`/`wasm_table_grow` C API stubs always return `false` (wasm
  `memory.grow`/`table.grow` opcodes still work; host `wasm_table_grow` was later
  enabled via `scripts/link-kit/wamr/table-grow.patch` — see Current implementation below);
- no full 4 GiB address-space reserve: linear-memory base pointers can move on
  `memory.grow`, so the JS binding must re-query/refresh views rather than hold raw
  pointers across growth;
- no exported function index introspection, live imported globals, async termination,
  or detailed module compile error messages through wasm-c-api;
- `v128` and `funcref` call argument marshaling gaps, imported memories/tables are not
  supported by WAMR's wasm-c-api, and null `externref` table semantics differ;
- with single-module support WAMR can collapse linear memory to one page when a module
  has no `memory.grow`; built with `WAMR_BUILD_SHRUNK_MEMORY=0` to avoid shrinking.

Alternatives checked:

- `wasmi` 2.0.6 (pure Rust, full proposal coverage, SIMD): a minimal validate-and-load
  release probe built to **1.6 MB**, too large for the size-sensitive QuickJS runtime,
  though it needs no CMake/C toolchain.
- `wasm3`/`wasm3x`: smaller but weaker Wasm proposal coverage and less suitable for
  browser/Node `WebAssembly` semantics.

Decision: use **unmodified upstream WAMR interpreter-only**, isolated in a future
`thinpack-wasm` crate with an engine-neutral host/FFI surface and a rquickjs JS
`WebAssembly` binding. The JS binding owns memory-view invalidation/refresh behavior and
host-call semantics without patching WAMR. Keep the WAMR build independent of any JS
engine so a future engine backend or host path can use the same wasm implementation.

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

Current implementation chooses dynamic loading instead of static linking:
`thinpack-wasm` resolves the upstream wasm-c-api symbols from a shared library
(`THINPACK_WAMR_LIB`, an embedded payload copy, a library next to the executable, or the
loader path) on first use, and `thinpack-engine`'s `rquickjs` backend lazily installs the matching
`WebAssembly` binding. Link-kit builders compile the shared library from the pinned
upstream WAMR/SIMDe sources (applying only `scripts/link-kit/wamr/table-grow.patch` so
host-side `WebAssembly.Table.grow` works via `wasm_enlarge_table`, while host-side
`wasm_memory_grow` remains an upstream stub returning `false`) and ship it in the kit;
`thinpack pack` embeds it only when static analysis selects the `wasm` capability (a
`WebAssembly` global reference or `--with wasm`). The repository stays free of the
WAMR/SIMDe source tree, runtime templates stay WAMR-free, and apps that never use
WebAssembly never carry or open it. The static musl distribution cannot `dlopen`, so it
does not bundle the shared library.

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
4. **WASM (landed):** vendoring-free `thinpack-wasm` wrapper over dynamically loaded
   WAMR 2.4.6 (upstream sources + `scripts/link-kit/wamr/table-grow.patch`), with
   `WebAssembly` registered in the rquickjs runtime; verify llhttp wasm and Node
   compatibility tests.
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
