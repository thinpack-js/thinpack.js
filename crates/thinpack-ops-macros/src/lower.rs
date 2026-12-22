//! Lowering of backend-neutral op metadata directly onto `rquickjs` `OpDecl` trampolines.

use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};

use crate::parse::{AsyncKind, OpInput, ParsedOp, ParsedValue, ReturnKind, StateKind, ValueKind};

pub(crate) fn lower(parsed: &ParsedOp) -> TokenStream {
    let ident = &parsed.name;
    let name = parsed.name.to_string();
    let visibility = &parsed.visibility;
    let attributes = &parsed.passthrough_attrs;
    let inner_function = &parsed.function;
    let handler = format_ident!("__thinpack_handler");
    let declaration = parsed.async_kind.map_or_else(
        || lower_sync(parsed, &name, &handler),
        |kind| lower_async(parsed, &name, &handler, kind),
    );
    quote! {
        #(#attributes)*
        #visibility const fn #ident() -> ::thinpack_ops::OpDecl {
            #inner_function
            #declaration
        }
    }
}

fn state_kind(parsed: &ParsedOp) -> Option<StateKind> {
    parsed.inputs.iter().find_map(|input| match input {
        OpInput::State { kind } => Some(*kind),
        OpInput::Value(_) => None,
    })
}

fn has_value_args(parsed: &ParsedOp) -> bool {
    parsed
        .inputs
        .iter()
        .any(|input| matches!(input, OpInput::Value(_)))
}

fn borrowed_buffer_stats(parsed: &ParsedOp) -> (bool, usize) {
    let mut has_mut = false;
    let mut count = 0_usize;
    for input in &parsed.inputs {
        if let OpInput::Value(value) = input {
            match value.kind {
                ValueKind::MutSlice => {
                    has_mut = true;
                    count += 1;
                }
                ValueKind::Slice => count += 1,
                _ => {}
            }
        }
    }
    (has_mut, count)
}

fn lower_sync(parsed: &ParsedOp, name: &str, handler: &Ident) -> TokenStream {
    let state = state_kind(parsed);
    let has_values = has_value_args(parsed);
    let (has_mut_slice, borrowed_buf_count) = borrowed_buffer_stats(parsed);
    let track_overlap = has_mut_slice && borrowed_buf_count >= 2;
    let args_ident = if has_values {
        quote!(__args)
    } else {
        quote!(_args)
    };
    let (non_slice_conversions, slice_conversions, call_args) =
        sync_arguments(parsed, &args_ident, track_overlap);
    let required = required_check(parsed, &args_ident);
    let state_borrow = match state {
        Some(StateKind::Ref) => quote!(let __state_guard = __state.borrow();),
        Some(StateKind::Mut) => quote!(let mut __state_guard = __state.borrow_mut();),
        Some(StateKind::Shared) | None => TokenStream::new(),
    };
    let output = sync_output_tokens(parsed, &call_args);
    let tracker_init = if track_overlap {
        quote! {
            let mut __ranges = ::thinpack_ops::BufferRangeTracker::<#borrowed_buf_count>::new();
        }
    } else {
        TokenStream::new()
    };
    let params = if state.is_some() {
        quote!(
            __ctx: &::thinpack_ops::rquickjs::Ctx<'_>,
            __state: ::thinpack_ops::SharedOpState,
            #args_ident: &[::thinpack_ops::rquickjs::qjs::JSValue]
        )
    } else {
        quote!(
            __ctx: &::thinpack_ops::rquickjs::Ctx<'_>,
            #args_ident: &[::thinpack_ops::rquickjs::qjs::JSValue]
        )
    };
    let constructor = if state.is_some() {
        quote!(::thinpack_ops::OpDecl::direct_sync_with_shared_state)
    } else {
        quote!(::thinpack_ops::OpDecl::direct_sync)
    };
    let constructor = with_mutable_mask(parsed, quote!(#constructor(#name, #handler)));
    quote! {
        fn #handler(
            #params
        ) -> ::std::result::Result<::thinpack_ops::rquickjs::qjs::JSValue, ::thinpack_ops::JsError> {
            #required
            #(#non_slice_conversions)*
            #tracker_init
            #(#slice_conversions)*
            #state_borrow
            #output
        }
        #constructor
    }
}

fn lower_async(parsed: &ParsedOp, name: &str, handler: &Ident, kind: AsyncKind) -> TokenStream {
    let shared = state_kind(parsed).is_some();
    let has_values = has_value_args(parsed);
    let lazy = matches!(kind, AsyncKind::Lazy);
    let constructor = if shared {
        quote!(::thinpack_ops::OpDecl::direct_async_with_shared_state)
    } else {
        quote!(::thinpack_ops::OpDecl::direct_async)
    };
    let ctx_ident = if has_values {
        quote!(__ctx)
    } else {
        quote!(_ctx)
    };
    let args_ident = if has_values {
        quote!(__args)
    } else {
        quote!(_args)
    };
    let params = if shared {
        quote!(
            #ctx_ident: &::thinpack_ops::rquickjs::Ctx<'_>,
            __state: ::thinpack_ops::SharedOpState,
            #args_ident: &[::thinpack_ops::rquickjs::qjs::JSValue]
        )
    } else {
        quote!(
            #ctx_ident: &::thinpack_ops::rquickjs::Ctx<'_>,
            #args_ident: &[::thinpack_ops::rquickjs::qjs::JSValue]
        )
    };
    let (conversions, borrow_bindings, call_args) = async_arguments(parsed);
    let required = required_check(parsed, &args_ident);
    let output = async_output_tokens(parsed, &call_args);
    quote! {
        fn #handler(
            #params
        ) -> ::std::result::Result<::thinpack_ops::DirectOpFuture, ::thinpack_ops::JsError> {
            #required
            #(#conversions)*
            ::std::result::Result::Ok(::std::boxed::Box::pin(async move {
                #(#borrow_bindings)*
                #output
            }))
        }
        #constructor(#name, #handler, #lazy)
    }
}

fn with_mutable_mask(parsed: &ParsedOp, constructor: TokenStream) -> TokenStream {
    let (mut mask, mut index) = (0_u64, 0_usize);
    for input in &parsed.inputs {
        if let OpInput::Value(value) = input {
            mask |= u64::from(value.kind == ValueKind::MutSlice) << index;
            index += 1;
        }
    }
    if mask == 0 {
        constructor
    } else {
        quote!(#constructor.with_mutable_buffer_mask(#mask))
    }
}

fn required_check(parsed: &ParsedOp, args: &TokenStream) -> TokenStream {
    let Some(required) = parsed.required.filter(|required| *required > 0) else {
        return TokenStream::new();
    };
    quote! {
        if (#args).len() < #required {
            return ::std::result::Result::Err(::thinpack_ops::JsError::new(
                "TypeError",
                ::std::format!("expected at least {} arguments, got {}", #required, (#args).len()),
            ));
        }
    }
}

fn sync_arguments(
    parsed: &ParsedOp,
    args: &TokenStream,
    track_overlap: bool,
) -> (Vec<TokenStream>, Vec<TokenStream>, Vec<TokenStream>) {
    let (mut non_slice, mut slice, mut call_args) = (Vec::new(), Vec::new(), Vec::new());
    let mut index = 0_usize;
    for input in &parsed.inputs {
        match input {
            OpInput::State { kind } => call_args.push(match kind {
                StateKind::Ref => quote!(&*__state_guard),
                StateKind::Mut => quote!(&mut *__state_guard),
                StateKind::Shared => quote!(__state),
            }),
            OpInput::Value(value) => {
                let local = format_ident!("__arg{index}");
                let (conversion, call_expr) =
                    convert_sync_argument(value, &local, index, args, track_overlap);
                if matches!(value.kind, ValueKind::Slice | ValueKind::MutSlice) {
                    slice.push(conversion);
                } else {
                    non_slice.push(conversion);
                }
                call_args.push(call_expr);
                index += 1;
            }
        }
    }
    (non_slice, slice, call_args)
}

fn async_arguments(parsed: &ParsedOp) -> (Vec<TokenStream>, Vec<TokenStream>, Vec<TokenStream>) {
    let (mut conversions, mut borrow_bindings, mut call_args) =
        (Vec::new(), Vec::new(), Vec::new());
    let mut index = 0_usize;
    for input in &parsed.inputs {
        match input {
            OpInput::State { .. } => call_args.push(quote!(__state)),
            OpInput::Value(value) => {
                let local = format_ident!("__arg{index}");
                let (conversion, borrow) = convert_async_argument(value, &local, index);
                conversions.push(conversion);
                if let Some(binding) = borrow {
                    borrow_bindings.push(binding);
                }
                call_args.push(quote!(#local));
                index += 1;
            }
        }
    }
    (conversions, borrow_bindings, call_args)
}

fn is_str_ref(value: &ParsedValue) -> bool {
    matches!(value.kind, ValueKind::Str) && matches!(&*value.ty, syn::Type::Reference(_))
}

fn is_borrowed_value(value: &ParsedValue) -> bool {
    matches!(value.kind, ValueKind::Slice) || is_str_ref(value)
}

fn convert_sync_argument(
    value: &ParsedValue,
    local: &Ident,
    index: usize,
    args: &TokenStream,
    track_overlap: bool,
) -> (TokenStream, TokenStream) {
    let raw = quote!(::thinpack_ops::qjs_arg(#args, #index));
    match &value.kind {
        ValueKind::MutSlice => {
            let track = if track_overlap {
                quote!(__ranges.push(#local.raw(), true)?;)
            } else {
                TokenStream::new()
            };
            let conversion = quote! {
                let mut #local = ::thinpack_ops::qjs_mut_view_slice(__ctx, #raw)?;
                #track
            };
            (conversion, quote!(#local.as_mut_slice()))
        }
        ValueKind::Slice => {
            if value.optional {
                let track = if track_overlap {
                    quote! {
                        if let ::std::option::Option::Some(ref __slice) = #local {
                            __ranges.push(__slice.raw(), false)?;
                        }
                    }
                } else {
                    TokenStream::new()
                };
                let conversion = quote! {
                    let #local = ::thinpack_ops::qjs_opt_uint8_array_slice(__ctx, #raw)?;
                    #track
                };
                (
                    conversion,
                    quote!(#local.as_ref().map(::thinpack_ops::QjsSlice::as_slice)),
                )
            } else {
                let track = if track_overlap {
                    quote!(__ranges.push(#local.raw(), false)?;)
                } else {
                    TokenStream::new()
                };
                let conversion = quote! {
                    let #local = ::thinpack_ops::qjs_uint8_array_slice(__ctx, #raw)?;
                    #track
                };
                (conversion, quote!(#local.as_slice()))
            }
        }
        ValueKind::Str if is_str_ref(value) => {
            if value.optional {
                let conversion =
                    quote!(let #local = ::thinpack_ops::JsStrGuard::from_qjs_opt(__ctx, #raw)?;);
                (
                    conversion,
                    quote!(#local.as_ref().map(::thinpack_ops::JsStrGuard::as_str)),
                )
            } else {
                let conversion =
                    quote!(let #local = ::thinpack_ops::JsStrGuard::from_qjs(__ctx, #raw)?;);
                (conversion, quote!(#local.as_str()))
            }
        }
        ValueKind::Number { bigint: true } => {
            let ty = &value.ty;
            let conversion = if value.optional {
                quote! {
                    let #local: ::std::option::Option<#ty> =
                        ::thinpack_ops::from_qjs_opt_bigint::<#ty>(__ctx, #raw)?;
                }
            } else {
                quote!(let #local: #ty = ::thinpack_ops::from_qjs_bigint::<#ty>(__ctx, #raw)?;)
            };
            (conversion, quote!(#local))
        }
        ValueKind::Serde => {
            let target = target_type(value);
            let conversion = quote!(let #local: #target = ::thinpack_ops::from_serde_qjs::<#target>(__ctx, #raw)?;);
            (conversion, quote!(#local))
        }
        _ => {
            let target = target_type(value);
            let conversion =
                quote!(let #local: #target = ::thinpack_ops::FromQjs::from_qjs(__ctx, #raw)?;);
            (conversion, quote!(#local))
        }
    }
}

fn convert_async_argument(
    value: &ParsedValue,
    local: &Ident,
    index: usize,
) -> (TokenStream, Option<TokenStream>) {
    let raw = quote!(::thinpack_ops::qjs_arg(__args, #index));
    match &value.kind {
        ValueKind::Number { bigint: true } => {
            let ty = &value.ty;
            let conversion = if value.optional {
                quote! {
                    let #local: ::std::option::Option<#ty> =
                        ::thinpack_ops::from_qjs_opt_bigint::<#ty>(__ctx, #raw)?;
                }
            } else {
                quote!(let #local: #ty = ::thinpack_ops::from_qjs_bigint::<#ty>(__ctx, #raw)?;)
            };
            (conversion, None)
        }
        ValueKind::Serde => {
            let target = target_type(value);
            let conversion = quote!(let #local: #target = ::thinpack_ops::from_serde_qjs::<#target>(__ctx, #raw)?;);
            (conversion, None)
        }
        _ if is_borrowed_value(value) => {
            let owner = format_ident!("__owner{index}");
            let target = target_type(value);
            let (owned_ty, borrow_expr) = match (&value.kind, value.optional) {
                (ValueKind::Str, true) => (
                    quote!(::std::option::Option<::std::string::String>),
                    quote!(#owner.as_deref()),
                ),
                (ValueKind::Str, false) => (quote!(::std::string::String), quote!(#owner.as_str())),
                (_, true) => (
                    quote!(::std::option::Option<::std::vec::Vec<u8>>),
                    quote!(#owner.as_deref()),
                ),
                (_, false) => (quote!(::std::vec::Vec<u8>), quote!(#owner.as_slice())),
            };
            let conversion = quote! {
                let #owner: #owned_ty = ::thinpack_ops::FromQjs::from_qjs(__ctx, #raw)?;
            };
            let borrow = quote!(let #local: #target = #borrow_expr;);
            (conversion, Some(borrow))
        }
        _ => {
            let target = target_type(value);
            let conversion =
                quote!(let #local: #target = ::thinpack_ops::FromQjs::from_qjs(__ctx, #raw)?;);
            (conversion, None)
        }
    }
}

fn target_type(value: &ParsedValue) -> TokenStream {
    let ty = &value.ty;
    if value.optional {
        quote!(::std::option::Option<#ty>)
    } else {
        quote!(#ty)
    }
}

fn sync_output_tokens(parsed: &ParsedOp, call_args: &[TokenStream]) -> TokenStream {
    let name = &parsed.name;
    let call = quote!(#name(#(#call_args),*));
    let return_value = parsed.return_value;
    let bind = if return_value.fallible {
        quote!(let __value = #call.map_err(::thinpack_ops::IntoOpError::into_op_error)?;)
    } else {
        quote!(let __value = #call;)
    };
    let convert = match (return_value.kind, return_value.optional) {
        (ReturnKind::Serde, _) => quote!(::thinpack_ops::to_serde_qjs(__ctx, &__value)),
        (ReturnKind::Value, _) => quote!(::thinpack_ops::IntoQjs::into_qjs(__value, __ctx)),
        (ReturnKind::BigInt, true) => quote!(::thinpack_ops::into_qjs_opt_bigint(__ctx, __value)),
        (ReturnKind::BigInt, false) => quote!(::thinpack_ops::into_qjs_bigint(__ctx, __value)),
    };
    quote! {
        #bind
        #convert
    }
}

fn async_output_tokens(parsed: &ParsedOp, call_args: &[TokenStream]) -> TokenStream {
    let name = &parsed.name;
    let call = quote!(#name(#(#call_args),*).await);
    let return_value = parsed.return_value;
    let bind = if return_value.fallible {
        quote!(let __value = #call.map_err(::thinpack_ops::IntoOpError::into_op_error)?;)
    } else {
        quote!(let __value = #call;)
    };
    let convert = match (return_value.kind, return_value.optional) {
        (ReturnKind::Serde, _) => quote! {
            ::thinpack_ops::to_serde_js(__ctx, &__value)
                .map_err(|__error| ::thinpack_ops::throw_js_error(__ctx, &__error))
        },
        (ReturnKind::Value, _) => quote!(::thinpack_ops::into_qjs_value(__value, __ctx)),
        (ReturnKind::BigInt, true) => {
            quote!(::thinpack_ops::into_qjs_opt_bigint_value(__ctx, __value))
        }
        (ReturnKind::BigInt, false) => {
            quote!(::thinpack_ops::into_qjs_bigint_value(__ctx, __value))
        }
    };
    quote! {
        #bind
        let __out: ::thinpack_ops::DirectOpOutput = ::std::boxed::Box::new(move |__ctx| {
            #convert
        });
        ::std::result::Result::Ok(__out)
    }
}

#[cfg(test)]
mod tests {
    use proc_macro2::TokenStream;
    use quote::quote;
    use syn::ItemFn;

    use crate::lower::lower;
    use crate::parse::parse_op;

    fn expand(attrs: &str, source: &str) -> String {
        let attr_tokens: TokenStream = attrs.parse().expect("attrs");
        let item: ItemFn = syn::parse_str(source).expect("item");
        let parsed = parse_op(attr_tokens, quote!(#item)).expect("parse");
        lower(&parsed).to_string()
    }

    #[test]
    fn sync_mut_slice_uses_direct_trampoline_and_overlap_guard() {
        let single = expand(
            "",
            "fn op_fill(#[buffer] target: &mut [u8]) -> usize { target.len() }",
        );
        assert!(single.contains("direct_sync"));
        assert!(single.contains("qjs_mut_view_slice"));
        assert!(single.contains("with_mutable_buffer_mask"));
        assert!(!single.contains("BufferRangeTracker"));
        assert!(!single.contains("OpValue"));

        let multi = expand(
            "",
            "fn op_copy(#[buffer] dst: &mut [u8], #[buffer] src: &[u8]) -> usize { dst.len() + src.len() }",
        );
        assert!(multi.contains("BufferRangeTracker :: < 2usize > :: new ()"));
        assert!(multi.contains("__ranges . push (__arg0 . raw () , true) ?"));
        assert!(multi.contains("__ranges . push (__arg1 . raw () , false) ?"));
        assert!(multi.contains("op_copy (__arg0 . as_mut_slice () , __arg1 . as_slice ())"));

        let ordered = expand(
            "",
            "fn op_order(state: &mut OpState, #[buffer] dst: &mut [u8], #[serde] meta: Meta) -> usize { dst.len() }",
        );
        let serde_pos = ordered.find("from_serde_qjs").expect("serde arg");
        let slice_pos = ordered.find("qjs_mut_view_slice").expect("slice arg");
        let borrow_pos = ordered.find("borrow_mut").expect("state borrow");
        assert!(
            serde_pos < slice_pos,
            "JS-executing args must convert before acquiring slice pointers"
        );
        assert!(
            slice_pos < borrow_pos,
            "OpState must be borrowed after all argument conversions"
        );
    }

    #[test]
    fn async_lowering_parses_directly_before_future_allocation() {
        let expanded = expand(
            "async(lazy), required(2)",
            "async fn op_write(#[string] path: String, #[buffer(copy)] data: Vec<u8>, #[serde] meta: Meta) -> Result<u32, JsErrorBox> { todo!() }",
        );
        assert!(expanded.contains("direct_async"));
        assert!(expanded.contains("true"));
        assert!(expanded.contains("FromQjs :: from_qjs"));
        assert!(expanded.contains("from_serde_qjs"));
        assert!(!expanded.contains("into_iter"));
        assert!(!expanded.contains(":: std :: future :: ready"));
        let parse_pos = expanded.find("from_serde_qjs").expect("parse");
        let async_pos = expanded.find("async move").expect("async move");
        let await_pos = expanded.find(". await").expect("await");
        assert!(parse_pos < async_pos, "args must parse before async move");
        assert!(parse_pos < await_pos, "args must parse before .await");
    }

    #[test]
    fn async_lowering_handles_borrowed_args_and_zero_args() {
        let borrowed = expand(
            "async",
            "#[string] async fn op_borrowed(#[string] name: &str, #[buffer] data: &[u8]) -> String { todo!() }",
        );
        assert!(borrowed.contains("__owner0"));
        assert!(borrowed.contains("__owner1"));
        assert!(borrowed.contains("FromQjs :: from_qjs"));
        assert!(borrowed.contains("__owner0 . as_str ()"));
        assert!(borrowed.contains("__owner1 . as_slice ()"));
        assert!(borrowed.contains("into_qjs_value"));

        let zero = expand("async", "async fn op_zero() -> u32 { 1 }");
        assert!(zero.contains("_ctx :"));
        assert!(zero.contains("_args :"));
        assert!(!zero.contains("FromQjs :: from_qjs"));
    }
}
