//! Lowering of backend-neutral op metadata to engine-neutral `OpDecl` declarations.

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

fn lower_sync(parsed: &ParsedOp, name: &str, handler: &Ident) -> TokenStream {
    let state = state_kind(parsed);
    let args = quote!(__args);
    let (conversions, call_args) = sync_arguments(parsed, &args);
    let required = required_check_sync(parsed, &args);
    let output = sync_output_tokens(parsed, &call_args);
    let params = match state {
        Some(StateKind::Shared) => {
            quote!(__state: ::thinpack_ops::SharedOpState, __args: &[::thinpack_ops::OpValue])
        }
        Some(StateKind::Ref | StateKind::Mut) => {
            quote!(__state: &mut ::thinpack_ops::OpState, __args: &[::thinpack_ops::OpValue])
        }
        None => quote!(__args: &[::thinpack_ops::OpValue]),
    };
    let constructor = match state {
        Some(StateKind::Shared) => quote!(::thinpack_ops::OpDecl::sync_with_shared_state),
        Some(StateKind::Ref | StateKind::Mut) => quote!(::thinpack_ops::OpDecl::sync_with_state),
        None => quote!(::thinpack_ops::OpDecl::sync),
    };
    let constructor = with_mutable_mask(parsed, quote!(#constructor(#name, #handler)));
    quote! {
        fn #handler(#params) -> ::thinpack_ops::OpValue {
            type __ThinpackResult =
                ::std::result::Result<::thinpack_ops::OpValue, ::thinpack_ops::OpError>;
            let __result: __ThinpackResult = (move || -> __ThinpackResult {
                #required
                #(#conversions)*
                #output
            })();
            __result.unwrap_or_else(::thinpack_ops::OpValue::error)
        }
        #constructor
    }
}

fn lower_async(parsed: &ParsedOp, name: &str, handler: &Ident, kind: AsyncKind) -> TokenStream {
    let shared = state_kind(parsed).is_some();
    let has_value_args = parsed
        .inputs
        .iter()
        .any(|input| matches!(input, OpInput::Value(_)));
    let constructor = match (kind, shared) {
        (AsyncKind::Eager, false) => quote!(::thinpack_ops::OpDecl::async_op),
        (AsyncKind::Lazy, false) => quote!(::thinpack_ops::OpDecl::lazy_async),
        (AsyncKind::Eager, true) => quote!(::thinpack_ops::OpDecl::async_op_with_shared_state),
        (AsyncKind::Lazy, true) => quote!(::thinpack_ops::OpDecl::lazy_async_with_shared_state),
    };
    let args_ident = if has_value_args {
        quote!(__args)
    } else {
        quote!(_args)
    };
    let params = if shared {
        quote!(
            __state: ::thinpack_ops::SharedOpState,
            #args_ident: ::std::vec::Vec<::thinpack_ops::OpValue>
        )
    } else {
        quote!(#args_ident: ::std::vec::Vec<::thinpack_ops::OpValue>)
    };
    let (conversions, call_args) = async_arguments(parsed);
    let args_setup = if has_value_args {
        let required = required_check_async(parsed);
        quote! {
            #required
            let mut __args = __args.into_iter();
            #(#conversions)*
            ::std::mem::drop(__args);
        }
    } else {
        TokenStream::new()
    };
    let output = async_output_tokens(parsed, &call_args);
    quote! {
        fn #handler(#params) -> ::thinpack_ops::OpFuture {
            ::std::boxed::Box::pin(async move {
                #args_setup
                #output
            })
        }
        #constructor(#name, #handler)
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

fn required_check_sync(parsed: &ParsedOp, args: &TokenStream) -> TokenStream {
    let Some(required) = parsed.required.filter(|required| *required > 0) else {
        return TokenStream::new();
    };
    quote! {
        if (#args).len() < #required {
            return ::std::result::Result::Err(::thinpack_ops::OpError::named(
                "TypeError",
                ::std::format!("expected at least {} arguments, got {}", #required, (#args).len()),
            ));
        }
    }
}

fn required_check_async(parsed: &ParsedOp) -> TokenStream {
    let Some(required) = parsed.required.filter(|required| *required > 0) else {
        return TokenStream::new();
    };
    quote! {
        if __args.len() < #required {
            return ::thinpack_ops::OpValue::error(::thinpack_ops::OpError::named(
                "TypeError",
                ::std::format!("expected at least {} arguments, got {}", #required, __args.len()),
            ));
        }
    }
}

fn sync_arguments(parsed: &ParsedOp, args: &TokenStream) -> (Vec<TokenStream>, Vec<TokenStream>) {
    let (mut conversions, mut call_args) = (Vec::new(), Vec::new());
    let mut index = 0_usize;
    for input in &parsed.inputs {
        match input {
            OpInput::State { kind } => call_args.push(match kind {
                StateKind::Ref => quote!(&*__state),
                StateKind::Mut | StateKind::Shared => quote!(__state),
            }),
            OpInput::Value(value) => {
                let local = format_ident!("__arg{index}");
                conversions.push(convert_sync_argument(value, &local, index, args));
                call_args.push(quote!(#local));
                index += 1;
            }
        }
    }
    (conversions, call_args)
}

fn async_arguments(parsed: &ParsedOp) -> (Vec<TokenStream>, Vec<TokenStream>) {
    let (mut conversions, mut call_args) = (Vec::new(), Vec::new());
    let mut index = 0_usize;
    for input in &parsed.inputs {
        match input {
            OpInput::State { .. } => call_args.push(quote!(__state)),
            OpInput::Value(value) => {
                let local = format_ident!("__arg{index}");
                conversions.push(convert_async_argument(value, &local, index));
                call_args.push(quote!(#local));
                index += 1;
            }
        }
    }
    (conversions, call_args)
}

fn is_borrowed_value(value: &ParsedValue) -> bool {
    matches!(value.kind, ValueKind::Slice)
        || (matches!(value.kind, ValueKind::Str) && matches!(&*value.ty, syn::Type::Reference(_)))
}

fn convert_sync_argument(
    value: &ParsedValue,
    local: &Ident,
    index: usize,
    args: &TokenStream,
) -> TokenStream {
    let raw = quote!(::thinpack_ops::arg_value(#args, #index));
    match &value.kind {
        ValueKind::MutSlice => {
            let guard = format_ident!("__mutable_guard{index}");
            quote! {
                let mut #guard = match #raw {
                    ::thinpack_ops::OpValue::MutableBytes(__cell) => __cell.borrow_mut(),
                    _ => return ::std::result::Result::Err(::thinpack_ops::OpError::named(
                        "TypeError", "expected Uint8Array",
                    )),
                };
                let #local: &mut [u8] = &mut #guard[..];
            }
        }
        ValueKind::Number { bigint: true } => {
            let ty = &value.ty;
            if value.optional {
                quote! {
                    let #local: ::std::option::Option<#ty> = match #raw {
                        ::thinpack_ops::OpValue::Void | ::thinpack_ops::OpValue::Null => ::std::option::Option::None,
                        __value => ::std::option::Option::Some(::thinpack_ops::from_op_bigint::<#ty>(__value)?),
                    };
                }
            } else {
                quote!(let #local: #ty = ::thinpack_ops::from_op_bigint::<#ty>(#raw)?;)
            }
        }
        _ => {
            let target = target_type(value);
            let convert = if matches!(value.kind, ValueKind::Serde) {
                quote!(::thinpack_ops::from_serde::<#target>(#raw))
            } else {
                quote!(::thinpack_ops::FromOpValue::from_op_value(#raw))
            };
            quote!(let #local: #target = #convert?;)
        }
    }
}

fn convert_async_argument(value: &ParsedValue, local: &Ident, index: usize) -> TokenStream {
    let next_raw = quote!(__args.next().unwrap_or(::thinpack_ops::OpValue::Void));
    match &value.kind {
        ValueKind::Number { bigint: true } => {
            let ty = &value.ty;
            if value.optional {
                quote! {
                    let #local: ::std::option::Option<#ty> = {
                        let __raw = #next_raw;
                        match &__raw {
                            ::thinpack_ops::OpValue::Void | ::thinpack_ops::OpValue::Null => {
                                ::std::option::Option::None
                            }
                            __value => match ::thinpack_ops::from_op_bigint::<#ty>(__value) {
                                ::std::result::Result::Ok(__value) => ::std::option::Option::Some(__value),
                                ::std::result::Result::Err(__error) => {
                                    return ::thinpack_ops::OpValue::error(__error);
                                }
                            },
                        }
                    };
                }
            } else {
                quote! {
                    let #local: #ty = {
                        let __raw = #next_raw;
                        match ::thinpack_ops::from_op_bigint::<#ty>(&__raw) {
                            ::std::result::Result::Ok(__value) => __value,
                            ::std::result::Result::Err(__error) => {
                                return ::thinpack_ops::OpValue::error(__error);
                            }
                        }
                    };
                }
            }
        }
        ValueKind::Serde => {
            let target = target_type(value);
            quote! {
                let #local: #target = {
                    let __raw = #next_raw;
                    match ::thinpack_ops::from_serde::<#target>(&__raw) {
                        ::std::result::Result::Ok(__value) => __value,
                        ::std::result::Result::Err(__error) => {
                            return ::thinpack_ops::OpValue::error(__error);
                        }
                    }
                };
            }
        }
        _ if is_borrowed_value(value) => {
            let owner = format_ident!("__owner{index}");
            let target = target_type(value);
            quote! {
                let #owner = #next_raw;
                let #local: #target = match ::thinpack_ops::FromOpValue::from_op_value(&#owner) {
                    ::std::result::Result::Ok(__value) => __value,
                    ::std::result::Result::Err(__error) => {
                        return ::thinpack_ops::OpValue::error(__error);
                    }
                };
            }
        }
        _ => {
            let target = target_type(value);
            quote! {
                let #local: #target = match ::thinpack_ops::FromOwnedOpValue::from_owned_op_value(#next_raw) {
                    ::std::result::Result::Ok(__value) => __value,
                    ::std::result::Result::Err(__error) => {
                        return ::thinpack_ops::OpValue::error(__error);
                    }
                };
            }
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
        (ReturnKind::Serde, _) => quote!(::thinpack_ops::to_serde(&__value)),
        (ReturnKind::Value, _) => quote!(::thinpack_ops::IntoOpValue::into_op_value(__value)),
        (ReturnKind::BigInt, true) => quote! {
            match __value {
                ::std::option::Option::None => ::std::result::Result::Ok(::thinpack_ops::OpValue::Null),
                ::std::option::Option::Some(__value) => ::std::result::Result::Ok(::thinpack_ops::bigint_to_op_value(__value)),
            }
        },
        (ReturnKind::BigInt, false) => quote!(::std::result::Result::Ok(
            ::thinpack_ops::bigint_to_op_value(__value)
        )),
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
        quote! {
            let __value = match #call {
                ::std::result::Result::Ok(__value) => __value,
                ::std::result::Result::Err(__error) => {
                    return ::thinpack_ops::OpValue::error(
                        ::thinpack_ops::IntoOpError::into_op_error(__error),
                    );
                }
            };
        }
    } else {
        quote!(let __value = #call;)
    };
    let convert = match (return_value.kind, return_value.optional) {
        (ReturnKind::Serde, _) => quote! {
            ::thinpack_ops::to_serde(&__value)
                .unwrap_or_else(::thinpack_ops::OpValue::error)
        },
        (ReturnKind::Value, _) => quote! {
            ::thinpack_ops::IntoOpValue::into_op_value(__value)
                .unwrap_or_else(::thinpack_ops::OpValue::error)
        },
        (ReturnKind::BigInt, true) => quote! {
            match __value {
                ::std::option::Option::None => ::thinpack_ops::OpValue::Null,
                ::std::option::Option::Some(__value) => ::thinpack_ops::bigint_to_op_value(__value),
            }
        },
        (ReturnKind::BigInt, false) => quote!(::thinpack_ops::bigint_to_op_value(__value)),
    };
    quote! {
        #bind
        #convert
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
    fn sync_mut_slice_borrows_directly_without_rc_clone() {
        let expanded = expand(
            "",
            "fn op_fill(#[buffer] target: &mut [u8]) -> usize { target.len() }",
        );
        assert!(expanded.contains("borrow_mut ()"));
        assert!(!expanded.contains("Rc :: clone"));
        assert!(expanded.contains("with_mutable_buffer_mask"));
        assert!(expanded.contains("OpValue :: error"));
    }

    #[test]
    fn async_lowering_is_flat_moves_owned_args_and_drops_args_before_await() {
        let expanded = expand(
            "async(lazy), required(2)",
            "async fn op_write(#[string] path: String, #[buffer(copy)] data: Vec<u8>, #[serde] meta: Meta) -> Result<u32, JsErrorBox> { todo!() }",
        );
        assert!(!expanded.contains("__thinpack_run"));
        assert!(!expanded.contains("with_mutable_buffer_mask"));
        assert!(expanded.contains("FromOwnedOpValue :: from_owned_op_value"));
        assert!(expanded.contains("into_iter"));
        assert!(expanded.contains("drop (__args)"));
        let drop_pos = expanded.find("drop (__args)").expect("drop");
        let await_pos = expanded.find(". await").expect("await");
        assert!(drop_pos < await_pos, "args must drop before .await");
    }

    #[test]
    fn async_lowering_handles_borrowed_args_and_zero_args() {
        let borrowed = expand(
            "async",
            "#[string] async fn op_borrowed(#[string] name: &str, #[buffer] data: &[u8]) -> String { todo!() }",
        );
        assert!(borrowed.contains("__owner0"));
        assert!(borrowed.contains("__owner1"));
        assert!(borrowed.contains("FromOpValue :: from_op_value (& __owner0)"));
        assert!(borrowed.contains("drop (__args)"));

        let zero = expand("async", "async fn op_zero() -> u32 { 1 }");
        assert!(zero.contains("_args :"));
        assert!(!zero.contains("into_iter"));
        assert!(!zero.contains("drop (__args)"));
    }
}
