//! Engine-neutral typed op declarations for Thinpack capability crates.
//!
//! This crate provides the `#[op2]` attribute macro and the conversion runtime it
//! expands into over `thinpack-engine`'s engine-neutral [`OpValue`] boundary.
//!
//! # Expansion contract
//!
//! `#[op2]` replaces a free function with a function of the same name, visibility, and
//! non-op attributes that takes no arguments and returns [`OpDecl`]:
//!
//! ```ignore
//! use thinpack_ops::op2;
//!
//! #[op2]
//! fn op_add(a: i32, b: i32) -> i32 { a + b }
//!
//! // op_add() now returns OpDecl; the original body is a private nested function.
//! let extension = thinpack_engine::Extension::new("math").op(op_add());
//! ```
//!
//! The generated declaration function is currently `fn`, not `const fn`, because
//! `thinpack-engine`'s `OpDecl` constructors are not `const`.
//!
//! # Supported attributes and signatures
//!
//! `#[op2(...)]` accepts `fast`, `nofast`, `async`, `async(lazy)`, and `reentrant`
//! (`fast`/`nofast` conflict; `reentrant` is only valid for sync non-fast ops; async
//! functions default to eager when no `async` attribute is present).
//!
//! Arguments and returns support:
//!
//! - `bool`, `u8`..`u32`, `i8`..`i32`, `u64`/`i64`/`usize`/`isize` (mapped to/from
//!   JavaScript numbers within the safe-integer range), `f32`, `f64`, and `Option<T>`.
//! - `#[smi]` integer and `#[number]` numeric annotations (validated; numbers still map
//!   through [`OpValue::Number`]).
//! - `#[bigint] i64`/`u64`/`isize`/`usize` mapping to/from [`OpValue::BigInt`] decimal
//!   strings with range validation (`TypeError` for wrong kind, `RangeError` for range).
//! - `#[string] String`, `&str`, and `Cow<'_, str>` mapping to/from [`OpValue::Text`].
//! - `#[buffer] &[u8]`, `#[buffer(copy)] Vec<u8>` / `Box<[u8]>`, and owned
//!   `#[buffer] Vec<u8>` / `Box<[u8]>` returns. All map to [`OpValue::Bytes`]
//!   (`Uint8Array`); mutable buffers are rejected.
//! - `Result<T, E>` with `E: IntoOpError` (implemented for [`OpError`] and
//!   [`std::io::Error`]); errors become [`OpValue::Error`] (thrown or rejected).
//! - One `&mut OpState` or `&OpState` sync argument mapping to
//!   `OpDecl::sync_with_state`.
//!
//! Missing arguments read as `undefined` (required arguments raise `TypeError`, optional
//! ones become `None`); extra arguments are ignored. `None` returns map to
//! [`OpValue::Null`]. Unsupported shapes (`v8::*` handles, `serde` objects, plain
//! objects/promises, mutable/shared buffers, `#[arraybuffer]`, borrowed buffer returns,
//! `Rc<RefCell<OpState>>`, `impl Future` returns, and `async fn` with state) are rejected
//! at compile time. Async op futures are `'static` and do not require `Send`.
//!
//! # Lowering seam
//!
//! `thinpack-ops-macros` separates the backend-neutral parser/metadata from this
//! `thinpack-engine` `OpDecl` lowering. Future V8 or rquickjs lowerings can reuse the
//! parser and emit their own callback and value conversion code.
#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod convert;

pub use convert::{
    FromOpValue, IntoOpError, IntoOpValue, arg_value, bigint_to_op_value, from_op_bigint,
    from_op_value,
};
pub use thinpack_engine::{OpDecl, OpError, OpFuture, OpState, OpValue};
pub use thinpack_ops_macros::op2;
