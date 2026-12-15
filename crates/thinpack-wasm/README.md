# thinpack-wasm

Engine-neutral, standalone WebAssembly runtime wrapping unmodified upstream
[WAMR](https://github.com/bytecodealliance/wasm-micro-runtime) 2.4.6
(`WAMR-2.4.6`, commit `0fa421193212b3fb45c7f59ec53662cc2851fcc7`) through its
official wasm-c-api. The vendored WAMR tree is interpreter-only and contains
zero local modifications; see `VENDOR.md` and `vendor/NOTICE`.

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
- `Error` for compile, trap, instantiation, metadata, type and bounds errors.

All handles own their wasm-c-api wrappers and keep the store alive; exported
handles also keep imported host objects alive.

## Limitations from unpatched upstream WAMR 2.4.6

These are exposed as explicit errors or documented behavior rather than patched
in WAMR:

- Host `wasm_memory_grow` and `wasm_table_grow` are upstream stubs that always
  return `false`; `Memory::grow` and `Table::grow` return
  `MemoryGrowFailed`/`TableGrowFailed`. Wasm `memory.grow`/`table.grow`
  instructions inside modules still work.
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
- Build configuration follows upstream CMake options. On Windows MinGW,
  upstream `runtime_lib.cmake` unconditionally enables `ASM_MASM`; a CMake
  toolchain override is required there (MSVC and Linux are supported by the
  normal driver).

See `src/lib.rs` crate documentation for full details.
