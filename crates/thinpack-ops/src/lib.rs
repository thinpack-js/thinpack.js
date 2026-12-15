//! Engine-neutral typed op declarations for Thinpack capability crates.
//!
//! Provides `#[op2]` and the conversion runtime it expands into over [`OpValue`].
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
//! `fn` rather than `const fn` because [`OpDecl`] constructors are not `const`.
//!
//! # Supported syntax
//!
//! `#[op2(...)]` accepts `fast`, `nofast`, `async`, `async(lazy)`, and `reentrant`.
//! `fast` conflicts with `nofast`/`reentrant`; `reentrant` is sync-only; `async`
//! requires an `async fn` (defaulting to eager).
//!
//! Arguments and returns support:
//!
//! - `bool`, `i8`..`i64`/`isize`, `u8`..`u64`/`usize`, `f32`, `f64`, and `Option<T>`
//!   (numbers use [`OpValue::Number`] within JavaScript's safe range).
//! - `#[smi]` integer and `#[number]` numeric annotations (validated).
//! - `#[bigint] i64`/`u64`/`isize`/`usize` via [`OpValue::BigInt`] decimal strings.
//! - `#[string] String`/`&str` via [`OpValue::Text`]; `Cow<'_, str>` is unsupported.
//! - `#[buffer] &[u8]`, `#[buffer(copy)] Vec<u8>`/`Box<[u8]>` arguments, and owned
//!   `#[buffer] Vec<u8>`/`Box<[u8]>` returns via [`OpValue::Bytes`] (`Uint8Array`).
//! - `#[buffer] JsBuffer`/`Option<JsBuffer>` arguments and returns through [`JsBuffer`].
//! - `#[serde] T` on an argument or the return type (including `#[serde] Result<T, E>`)
//!   converts structured objects, arrays, sequences, maps, enums, and bytes through
//!   [`from_serde`]/[`to_serde`]; `#[serde]` references are rejected.
//! - [`std::io::Error`] and [`JsErrorBox`] with `E: IntoOpError` inside
//!   `Result<T, E>` mapping to [`OpValue::Error`] (thrown or rejected). Messages keep
//!   embedded NUL separators such as `code\0detail`.
//! - One `&mut OpState`/`&OpState` sync argument, or `Rc<RefCell<OpState>>` for sync and
//!   async ops.
//!
//! Missing arguments read as `undefined` (required ones raise `TypeError`, optional
//! ones become `None`); extra arguments are ignored. `None` returns map to
//! [`OpValue::Null`]. Unsupported shapes (`v8::*`, objects/promises, mutable/shared
//! buffers, `#[arraybuffer]`, borrowed buffer returns, borrowed state in async ops,
//! `impl Future`, const/unsafe/extern/generic/receiver forms, and other `OpState`
//! shapes) fail at compile time. Async futures are `'static`, not `Send`.
//!
//! # Lowering seam
//!
//! `thinpack-ops-macros` separates the backend-neutral parser/metadata from this
//! `OpDecl` lowering so future V8 or rquickjs lowerings can reuse the parser.
#![deny(missing_docs)]
#![forbid(unsafe_code)]
#![allow(
    unused_crate_dependencies,
    reason = "rquickjs and tokio dev-dependencies are used only by the integration test target"
)]

mod buffer;
mod convert;
mod error;
mod serde_bridge;

pub use buffer::{JsBuffer, ToJsBuffer};
pub use convert::{
    FromOpValue, IntoOpError, IntoOpValue, arg_value, bigint_to_op_value, from_op_bigint,
};
pub use error::JsErrorBox;
pub use serde;
pub use serde_bridge::{from_serde, to_serde};
pub use thinpack_engine::{OpDecl, OpError, OpFuture, OpState, OpValue, SharedOpState};
pub use thinpack_ops_macros::op2;
