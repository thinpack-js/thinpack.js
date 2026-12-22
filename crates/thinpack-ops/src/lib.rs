//! Engine-neutral typed op declarations for Thinpack capability crates.
//!
//! Provides `#[op2]` lowered directly onto `rquickjs` via a zero-allocation trampoline.
//!
//! # Expansion contract
//!
//! `#[op2]` replaces a free function with a function of the same name, visibility, and
//! non-op attributes that takes no arguments and returns [`OpDecl`]:
//!
//! ```ignore
//! #[thinpack_ops::op2]
//! fn op_add(a: i32, b: i32) -> i32 { a + b }
//!
//! let extension = thinpack_engine::Extension::new("math").op(op_add());
//! ```
//!
//! The original body becomes a private nested function. Declaration functions are
//! `const fn`, so production `const OPS: &[OpDecl]` tables can list `op_name()` entries
//! directly.
//!
//! # Supported syntax
//!
//! `#[op2(...)]` accepts `async`, `async(lazy)`, and `required(N)`. `async` requires
//! an `async fn` (defaulting to eager). `required(N)` requires a parenthesized
//! non-negative integer no larger than the op's value-argument count and enforces that
//! minimum at call time with a `TypeError` before argument conversions. Both `fn` and
//! `const fn` ops are accepted.
//!
//! Arguments and returns support:
//!
//! - `bool`, `i8`..`i64`/`isize`, `u8`..`u64`/`usize`, `f32`, `f64`, and `Option<T>`
//!   (numbers stay within JavaScript's safe integer range).
//! - `#[smi]` integer and `#[number]` numeric annotations (validated).
//! - `#[bigint] i64`/`u64`/`isize`/`usize` directly via `BigInt` 64-bit conversions.
//! - `#[string] String`/`&str` borrowing valid UTF-8 directly in sync ops (falling back
//!   to WTF-8 conversion for invalid UTF-8); `Cow<'_, str>` is unsupported.
//! - `#[buffer] &[u8]`, `#[buffer(copy)] Vec<u8>`/`Box<[u8]>` arguments, and owned
//!   `#[buffer] Vec<u8>`/`Box<[u8]>` returns as `Uint8Array`.
//! - `#[buffer] &mut [u8]` arguments on synchronous ops directly over any live, mutable
//!   `ArrayBuffer` view (`Uint8Array`, typed arrays, `DataView`): zero-copy in place,
//!   rejecting detached, immutable, and overlapping views with `TypeError`. Optional
//!   mutable buffers, mutable returns, and mutable buffers in async ops are rejected at
//!   compile time.
//! - `#[buffer] JsBuffer`/`Option<JsBuffer>` arguments and returns through [`JsBuffer`].
//! - `OpValue` arguments and returns pass an engine-neutral value through via
//!   `thinpack_engine::js_value_to_op_value` / `op_value_to_js`.
//! - `#[serde] T` on an argument or the return type (including `#[serde] Result<T, E>`)
//!   converts structured objects, arrays, sequences, maps, enums, and bytes directly via
//!   [`from_serde_js`]/[`to_serde_js`]; `#[serde]` references are rejected.
//! - [`std::io::Error`], [`JsErrorBox`], and any `E: IntoOpError` inside
//!   `Result<T, E>` throw or reject with [`JsError`]. Messages keep embedded NUL
//!   separators such as `code\0detail`; [`JsErrorBox`] and [`JsErrorClass`] also carry
//!   additional string properties such as `code`, `url`, and custom `stack` values.
//! - One `&mut OpState`/`&OpState` sync argument, or `Rc<RefCell<OpState>>` for sync and
//!   async ops.
//!
//! Missing arguments read as `undefined` (required ones raise `TypeError`, optional
//! ones become `None`, and `required(N)` raises `TypeError` before conversions when
//! fewer than `N` value arguments are supplied); extra arguments are ignored. `None`
//! returns map to `null`. Async argument errors reject immediately without allocating a
//! core promise or future. Unsupported shapes (`v8::*`, objects/promises, shared
//! buffers, optional/async/returned mutable buffers, `#[arraybuffer]`, borrowed buffer
//! returns, borrowed state in async ops, `impl Future`, unsafe/extern/generic/receiver
//! forms, and other `OpState` shapes) fail at compile time. Async futures are `'static`,
//! not `Send`.
//!
//! # Lowering seam
//!
//! `thinpack-ops-macros` separates the backend-neutral parser/metadata from this
//! direct `rquickjs` lowering so alternate lowerings can reuse the parser.
#![deny(missing_docs)]
#![allow(
    unused_crate_dependencies,
    reason = "tokio dev-dependency is used only by the integration test target"
)]

mod buffer;
mod convert;
mod error;
mod qjs_convert;
mod serde_js;

pub use buffer::JsBuffer;
pub use convert::IntoOpError;
pub use error::{JsErrorBox, JsErrorClass};
pub use qjs_convert::{
    BufferRangeTracker, FromQjs, FromQjsBigInt, IntoQjs, IntoQjsBigInt, JsStrGuard, QjsMutSlice,
    QjsSlice, from_qjs_bigint, from_qjs_opt_bigint, into_qjs_bigint, into_qjs_bigint_value,
    into_qjs_opt_bigint, into_qjs_opt_bigint_value, into_qjs_value, qjs_arg, qjs_mut_view_slice,
    qjs_opt_uint8_array_slice, qjs_uint8_array_slice,
};
pub use serde;
pub use serde_js::{from_serde_js, from_serde_qjs, to_serde_js, to_serde_qjs};
pub use thinpack_engine::{
    CallbackId, DirectOpFuture, DirectOpOutput, HostCallbackError, HostCallbacks, JsError, OpDecl,
    OpFuture, OpState, OpValue, SharedOpState, rquickjs, throw_js_error,
};
pub use thinpack_ops_macros::op2;
