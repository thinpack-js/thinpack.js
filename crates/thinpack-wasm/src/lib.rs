//! Engine-neutral WebAssembly runtime wrapping WAMR's wasm-c-api.
//!
//! By default (`dynamic-wamr` feature), this crate dynamically loads a
//! WebAssembly Micro Runtime (WAMR) shared library at runtime with
//! `libloading` without compiling or linking any WAMR C code into its
//! consumers. Packed executables can register an embedded library image
//! (materialized to a per-user cache file on first use), and host runtimes can
//! register a path. Candidates are searched in this order:
//!
//! 1. the path in the `THINPACK_WAMR_LIB` environment variable,
//! 2. the library registered with [`install_embedded_library`] or
//!    [`install_library_path`],
//! 3. files next to the current executable (`libiwasm.so`, `libwamr.so`, and
//!    platform equivalents),
//! 4. the platform loader's search path using the same library names.
//!
//! When built with the `static-wamr` feature, the crate binds WAMR's C API
//! symbols directly via `extern "C"` (expected to be provided at link time by
//! `libiwasm.a`) and skips `libloading` and runtime shared-library extraction.
//!
//! When dynamically loaded, the library and resolved wasm-c-api function table
//! are kept for the process lifetime. If no suitable library can be loaded, or
//! a required wasm-c-api symbol is missing, [`WasmEngine::new`] returns
//! [`Error::RuntimeUnavailable`] with the attempted locations instead of
//! panicking.
//!
//! The wrapper exposes a small safe Rust API for:
//!
//! - validating and compiling wasm binaries into [`Module`] handles,
//! - querying import/export function, global, table and memory metadata,
//! - instantiating modules with host-imported functions, globals and memories,
//! - calling functions with `i32`, `i64`, `f32`, `f64` and `externref` values,
//! - creating, reading, writing and growing linear memories, and
//! - getting/setting globals and getting/setting/growing tables (including
//!   `funcref` and `externref` table elements).
//!
//! The API is single-threaded and not `Send`/`Sync`, matching WAMR's
//! wasm-c-api store model. Handles own their C wrappers and keep the store
//! alive; exported handles also keep the instance's imported host objects
//! alive.
//!
//! # Example
//!
//! ```
//! use thinpack_wasm::{Error, Imports, Value, WasmEngine};
//!
//! # fn main() -> Result<(), Error> {
//! let bytes = [
//!     0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x05, 0x01, 0x60,
//!     0x00, 0x01, 0x7f, 0x03, 0x02, 0x01, 0x00, 0x07, 0x05, 0x01, 0x01, 0x66,
//!     0x00, 0x00, 0x0a, 0x06, 0x01, 0x04, 0x00, 0x41, 0x2a, 0x0b,
//! ];
//! let engine = match WasmEngine::new() {
//!     Ok(engine) => engine,
//!     Err(Error::RuntimeUnavailable(_)) => return Ok(()),
//!     Err(error) => return Err(error),
//! };
//! let store = engine.store()?;
//! let module = store.compile(&bytes)?;
//! let instance = store.instantiate(&module, Imports::new())?;
//! let function = instance.func("f")?;
//! assert_eq!(function.call(&[])?.as_slice(), &[Value::I32(42)]);
//! # Ok(())
//! # }
//! ```
//!
//! # Limitations
//!
//! This crate wraps **WAMR 2.4.6** with Thinpack's minimal host-side patches
//! (`table-grow.patch`, `memory-grow.patch`, `memory-import.patch`,
//! `size-slim.patch`, and `silent-trap.patch`):
//!
//! - The WAMR library is expected to be built interpreter-only with the fast
//!   interpreter, SIMD, bulk memory and reference types enabled; this crate
//!   supports no AOT, JIT, WASI or multi-module support.
//! - WAMR's wasm-c-api does not link imported tables from host objects;
//!   instantiation reports [`Error::UnsupportedImport`] for table imports.
//!   Imported memories (host-created via [`WasmStore::host_memory`] or
//!   exported by another instance in the same store) are supported.
//! - Host-created globals linked through the C API support numeric types only
//!   (`i32`, `i64`, `f32`, `f64`). Module-exported globals support numeric and
//!   `externref` values.
//! - Host function callbacks support numeric and `externref` values; `v128`
//!   and `funcref` host signatures are rejected.
//! - Upstream `wasm_val_t` has no `v128` payload and `wasm_func_call` does not
//!   marshal `funcref` arguments, so function calls with `v128` or `funcref`
//!   parameters/results, and `v128`/`funcref` globals, return
//!   [`Error::UnsupportedValue`]. Types remain visible in module metadata.
//!   `externref` function calls and globals work; `funcref` table get/set works.
//! - Host-side [`Memory::grow`] and [`Table::grow`] require Thinpack's
//!   `memory-grow.patch` / `table-grow.patch`; against unpatched upstream WAMR
//!   2.4.6 they return [`Error::MemoryGrowFailed`] / [`Error::TableGrowFailed`].
//! - Linear memory can relocate on `memory.grow`, so the pointer from
//!   [`Memory::data_ptr`] is not stable across calls that can grow memory.
//!   Read/write methods copy bytes.
//! - Upstream wasm-c-api does not expose compile-error details, function
//!   indices, async termination, or a memory-grow notification hook. Trap
//!   call-stack frames from `wasm_trap_trace` are exposed on [`Error::Trap`]
//!   via [`TrapFrame`].
//! - Imported globals are snapshotted by upstream WAMR at instantiation; later
//!   host updates are not reflected back into an already-instantiated module.
//! - `externref` values are opaque host pointers. Host boxes are owned by their
//!   originating [`WasmStore`] and released when that store drops.
//! - Upstream `wasm_table_set` does not map a null `externref` pointer to
//!   WAMR's internal null reference; host-side [`Table::get`] still returns
//!   `None` after a null set, but wasm code observing that stored reference
//!   may see a non-null opaque reference. Null table slots initialized by wasm
//!   itself are true null references.
//! - WAMR's host-managed app heap is disabled (`heap_size = 0`) so exported
//!   memories keep their declared WebAssembly byte lengths. Modules must bring
//!   their own memory allocator rather than relying on WAMR's libc-builtin
//!   heap.
#![deny(missing_docs)]
#![cfg_attr(
    all(feature = "static-wamr", feature = "dynamic-wamr"),
    allow(
        unused_crate_dependencies,
        reason = "static-wamr takes precedence over default dynamic-wamr when both features are enabled"
    )
)]

mod engine;
mod error;
mod ffi;
mod function;
mod global;
mod imports;
mod instance;
mod memory;
mod module;
mod table;
mod types;
mod value;

pub use engine::{WasmEngine, WasmStore};
pub use error::{Error, TrapFrame};
pub use ffi::{install_embedded_library, install_embedded_library_loader, install_library_path};
pub use function::Function;
pub use global::Global;
pub use imports::{Extern, Imports};
pub use instance::Instance;
pub use memory::{Memory, PAGE_SIZE};
pub use module::Module;
pub use table::Table;
pub use types::{
    Export, ExternKind, ExternType, FuncType, GlobalType, Import, Limits, MemoryType, TableType,
    ValType,
};
pub use value::{ExternRef, FuncRef, Value};
