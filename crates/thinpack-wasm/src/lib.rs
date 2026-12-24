//! Engine-neutral WebAssembly runtime wrapping an external WAMR shared
//! library through its wasm-c-api.
//!
//! This crate dynamically loads an unmodified, interpreter-only WebAssembly
//! Micro Runtime (WAMR) shared library at runtime with `libloading`. It does
//! not compile or link any WAMR C code into its consumers. Packed executables
//! can register an embedded library image (materialized to a per-user cache
//! file on first use), and host runtimes can register a path. Candidates are
//! searched in this order:
//!
//! 1. the path in the `THINPACK_WAMR_LIB` environment variable,
//! 2. the library registered with [`install_embedded_library`] or
//!    [`install_library_path`],
//! 3. files next to the current executable (`libiwasm.so`, `libwamr.so`, and
//!    platform equivalents),
//! 4. the platform loader's search path using the same library names.
//!
//! The loaded library and resolved wasm-c-api function table are kept for the
//! process lifetime. If no suitable library can be loaded, or a required
//! upstream wasm-c-api symbol is missing, [`WasmEngine::new`] returns
//! [`Error::RuntimeUnavailable`] with the attempted locations instead of
//! panicking.
//!
//! The wrapper exposes a small safe Rust API for:
//!
//! - validating and compiling wasm binaries into [`Module`] handles,
//! - querying import/export function, global, table and memory metadata,
//! - instantiating modules with host-imported functions and globals,
//! - calling functions with `i32`, `i64`, `f32`, `f64` and `externref` values,
//! - reading and writing exported memories, and
//! - getting/setting globals and getting/setting tables (including `funcref`
//!   and `externref` table elements).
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
//! assert_eq!(function.call(&[])?, vec![Value::I32(42)]);
//! # Ok(())
//! # }
//! ```
//!
//! # Limitations
//!
//! This crate wraps **unmodified upstream WAMR 2.4.6** loaded from an external
//! shared library, so gaps in WAMR's official wasm-c-api are exposed as
//! documented API limitations rather than patched in C:
//!
//! - The external WAMR library is expected to be built interpreter-only with
//!   the fast interpreter, SIMD, bulk memory and reference types enabled;
//!   this crate supports no AOT, JIT, WASI or multi-module support.
//! - WAMR's wasm-c-api does not link imported memories or tables from host
//!   objects; instantiation reports [`Error::UnsupportedImport`] for those.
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
//! - Upstream host-side `wasm_memory_grow` and `wasm_table_grow` are stubs that
//!   always report failure. [`Memory::grow`] and [`Table::grow`] therefore
//!   return [`Error::MemoryGrowFailed`] / [`Error::TableGrowFailed`] even for
//!   valid modules; wasm `memory.grow` and `table.grow` instructions still work
//!   inside modules that contain them.
//! - Unpatched WAMR relocates linear memory on wasm `memory.grow`, so the
//!   pointer from [`Memory::data_ptr`] is not stable across calls that can
//!   grow memory. Read/write methods copy bytes.
//! - Upstream WAMR collapses memories to a single page for modules that do not
//!   contain a `memory.grow` instruction (when multi-module support is off),
//!   which can make [`Memory::size`] report 1 page even when the module
//!   declared more initial pages; byte length is preserved.
//! - Upstream wasm-c-api does not expose compile-error details, function
//!   indices, async termination, or a memory-grow notification hook. Trap
//!   call-stack frames from `wasm_trap_trace` are exposed on [`Error::Trap`]
//!   via [`TrapFrame`].
//! - Imported globals are snapshotted by upstream WAMR at instantiation; later
//!   host updates are not reflected back into an already-instantiated module.
//! - `externref` values are opaque host pointers. Host boxes are retained
//!   until the current thread exits because WAMR may keep raw pointers in
//!   tables, globals and instance maps after a Rust handle is dropped.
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
#[cfg(unix)]
#[doc(hidden)]
pub use ffi::effective_uid;
#[doc(hidden)]
pub use ffi::prepare_private_directory;
pub use ffi::{install_embedded_library, install_library_path};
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
