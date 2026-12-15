//! Procedural macro support for engine-neutral Thinpack ops.
//!
//! Parsing produces backend-neutral op metadata and diagnostics; lowering emits
//! `OpDecl` declarations using `thinpack-ops` conversions. See `thinpack-ops` for the
//! supported syntax and mapping.
#![deny(missing_docs)]
#![forbid(unsafe_code)]

mod lower;
mod parse;

/// Declares an engine-neutral Thinpack op.
///
/// Replaces a free function with a function of the same name and visibility returning
/// `OpDecl`, keeping the original function body as a private nested item.
///
/// Attribute arguments: `fast`, `nofast`, `async`, `async(lazy)`, `reentrant`, and
/// `required(N)`. Both `fn` and `const fn` free functions are accepted; `#[buffer]
/// &mut [u8]` arguments are supported on synchronous ops. Value attributes:
/// `#[string]`, `#[number]`, `#[smi]`, `#[bigint]`, `#[buffer]`, `#[serde]`.
///
/// # Errors
/// Emits compile-time diagnostics for unsupported or conflicting attributes and shapes.
#[proc_macro_attribute]
pub fn op2(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    let attr = proc_macro2::TokenStream::from(attr);
    let item = proc_macro2::TokenStream::from(item);
    match parse::parse_op(attr, item) {
        Ok(parsed) => lower::lower(&parsed).into(),
        Err(error) => error.to_compile_error().into(),
    }
}
