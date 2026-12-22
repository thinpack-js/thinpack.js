# thinpack-wasm

Engine-neutral, standalone WebAssembly runtime wrapping an external
[WAMR](https://github.com/bytecodealliance/wasm-micro-runtime) 2.4.6
(`WAMR-2.4.6`, commit `0fa421193212b3fb45c7f59ec53662cc2851fcc7`) shared
library through its official wasm-c-api. Link kits build it from pinned
upstream sources with a single host-side `wasm_table_grow` patch
(`scripts/link-kit/wamr/table-grow.patch`).

The crate does not compile, vendor, or statically link any WAMR C code. It
loads a compatible WAMR shared library at runtime with `libloading` on the
first `WasmEngine::new()` call and resolves the required upstream wasm-c-api
symbols dynamically. No `v8x`/`v82jsc_*` patches or symbols are used.

## Runtime library loading

The library is searched in this order:

1. The path in `THINPACK_WAMR_LIB`.
2. A library registered by the runtime with `install_embedded_library(bytes)`
   (packed apps that use WebAssembly) or `install_library_path(path)` (host
   `thinpack run`). Embedded bytes are written to a private content-addressed
   cache file under `THINPACK_CACHE`/`XDG_CACHE_HOME`/`HOME`, or a private
   per-user temporary directory, only when a WebAssembly operation first needs
   them.
3. Files next to the current executable: `libiwasm.so`, `libwamr.so`,
   versioned `.so.2` variants, `libiwasm.dylib`, `libwamr.dylib`, `iwasm.dll`,
   and related platform names.
4. The platform loader's search path using the same library names.

The loaded `libloading::Library` and resolved function table are kept for the
process lifetime. If loading fails, or a required wasm-c-api symbol is
missing, `WasmEngine::new()` returns `Error::RuntimeUnavailable` containing the
attempted locations; it does not panic.

To point at a specific build:

```sh
THINPACK_WAMR_LIB=/path/to/libiwasm.so cargo test -p thinpack-wasm
```

The external library must be built from upstream WAMR 2.4.6 (with Thinpack's
`scripts/link-kit/wamr/table-grow.patch` if host `Table::grow` is needed) with
these interpreter settings: fast interpreter, `WAMR_BUILD_REF_TYPES=1`,
`WAMR_BUILD_SIMD=1`, `WAMR_BUILD_BULK_MEMORY=1`, `WAMR_BUILD_SHRUNK_MEMORY=0`,
and software bounds checks (`WAMR_DISABLE_HW_BOUND_CHECK=1`,
`WAMR_DISABLE_STACK_HW_BOUND_CHECK=1`, `WAMR_DISABLE_WRITE_GS_BASE=1`). It must
export the upstream `wasm_*` C API symbols (always-on in upstream WAMR's
`wasm_c_api.c`). The shared library is not checked into this repository; link
kits build it from the pinned upstream sources with
`scripts/link-kit/wamr.py`, and `thinpack pack` embeds it only in apps whose
`WebAssembly` global selects the `wasm` capability. `THINPACK_WAMR_LIB` can
override the library in development and unpacked runs.

## Public API

- `WasmEngine` / `WasmStore`: engine and store ownership.
- `WasmStore::validate`, `WasmStore::compile` -> `Module`; module
  `imports()`/`exports()` metadata (`Import`, `Export`, `ExternType`,
  `FuncType`, `GlobalType`, `TableType`, `MemoryType`, `ValType`, `Limits`).
- `WasmStore::instantiate` with `Imports` / `Extern` (host-imported functions
  and numeric globals).
- `Instance::export`, `func`, `global`, `memory`, `table`.
- `Function::call` with `i32`, `i64`, `f32`, `f64`, `externref` values;
  `Function::as_func_ref`.
- `Memory` read/write/data pointer; `Global` get/set; `Table` get/set/grow.
- `ExternRef` (opaque host reference with host-info pointer) and `FuncRef`.
- `Error` for compile, trap, instantiation, metadata, type, bounds, and
  runtime-loading errors.

All handles own their wasm-c-api wrappers and keep the store alive; exported
handles also keep imported host objects alive.

## Limitations from WAMR 2.4.6 with Thinpack's host-side patches

These are exposed as explicit errors or documented behavior rather than
further patching WAMR:

- Host `wasm_memory_grow` is an upstream stub that always returns `false`;
  `Memory::grow` returns `MemoryGrowFailed`. Wasm `memory.grow`/`table.grow`
  instructions inside modules still work. Host `Table::grow` is supported by
  patching `wasm_table_grow` to use the interpreter's `wasm_enlarge_table`;
  non-null initializers are applied through `wasm_table_set` by the wrapper.
- Linear memory is not reserved up front on grow; wasm `memory.grow` can move
  the base pointer, so refresh `Memory::data_ptr` after calls that may grow.
- Upstream WAMR collapses linear memories to one page for modules with no
  `memory.grow` instruction when multi-module support is off; byte length is
  preserved but `Memory::size` may report 1 page.
- `wasm_val_t` has no `v128` payload and `wasm_func_call` does not marshal
  `funcref` arguments; `v128`/`funcref` function calls and globals return
  `Error::UnsupportedValue`. Types remain visible in metadata; `funcref` table
  get/set works.
- Host function callbacks support numeric and `externref` values only; `v128`
  and `funcref` signatures are rejected.
- Imported memories and tables are not linked by WAMR's wasm-c-api;
  instantiation returns `Error::UnsupportedImport`.
- Imported globals are numeric-only and snapshotted at instantiation.
- Compile errors do not include WAMR's detailed loader message (not exposed by
  upstream wasm-c-api).
- Exported function index introspection, async termination, memory-grow
  callbacks, live imported globals and stable-memory-reserve support (the v8x
  patches) are not present. Upstream's public C API does have trap frame
  accessors (`wasm_trap_trace`, `wasm_frame_*`); this wrapper currently exposes
  trap messages only.
- `externref` host boxes live until the current thread exits. Setting a null
  `externref` through upstream `wasm_table_set` stores a non-null opaque
  reference internally even though `Table::get` returns `None`.
- WAMR's host-managed app heap is disabled (`heap_size = 0`) to preserve
  WebAssembly memory byte lengths; modules must bring their own allocator.

See `src/lib.rs` crate documentation for full details.
