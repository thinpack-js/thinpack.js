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
            type __ThinpackResult = ::std::result::Result<::thinpack_ops::OpValue, ::thinpack_ops::OpError>;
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
    let (conversions, call_args) = arguments(parsed, &args);
    let required = required_check(parsed, &args);
    let output = output_tokens(parsed, &call_args, false);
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
            let __result: __ThinpackResult = (move || -> __ThinpackResult {
                #required
                #(#conversions)*
                #output
            })();
            __result.unwrap_or_else(::thinpack_ops::OpValue::Error)
        }
        #constructor
    }
}
fn lower_async(parsed: &ParsedOp, name: &str, handler: &Ident, kind: AsyncKind) -> TokenStream {
    let run = format_ident!("__thinpack_run");
    let shared = state_kind(parsed).is_some();
    let args = quote!(&__args);
    let (conversions, call_args) = arguments(parsed, &args);
    let required = required_check(parsed, &args);
    let output = output_tokens(parsed, &call_args, true);
    let constructor = match (kind, shared) {
        (AsyncKind::Eager, false) => quote!(::thinpack_ops::OpDecl::async_op),
        (AsyncKind::Lazy, false) => quote!(::thinpack_ops::OpDecl::lazy_async),
        (AsyncKind::Eager, true) => quote!(::thinpack_ops::OpDecl::async_op_with_shared_state),
        (AsyncKind::Lazy, true) => quote!(::thinpack_ops::OpDecl::lazy_async_with_shared_state),
    };
    let constructor = with_mutable_mask(parsed, quote!(#constructor(#name, #handler)));
    let params = if shared {
        quote!(__state: ::thinpack_ops::SharedOpState, __args: ::std::vec::Vec<::thinpack_ops::OpValue>)
    } else {
        quote!(__args: ::std::vec::Vec<::thinpack_ops::OpValue>)
    };
    let call = if shared {
        quote!(#run(__state, __args))
    } else {
        quote!(#run(__args))
    };
    quote! {
        fn #handler(#params) -> ::thinpack_ops::OpFuture {
            ::std::boxed::Box::pin(async move {
                #call.await.unwrap_or_else(::thinpack_ops::OpValue::Error)
            })
        }
        async fn #run(#params) -> __ThinpackResult {
            #required
            #(#conversions)*
            #output
        }
        #constructor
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
            return ::std::result::Result::Err(::thinpack_ops::OpError::named(
                "TypeError",
                ::std::format!("expected at least {} arguments, got {}", #required, (#args).len()),
            ));
        }
    }
}
fn arguments(parsed: &ParsedOp, args: &TokenStream) -> (Vec<TokenStream>, Vec<TokenStream>) {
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
                conversions.push(convert_argument(value, &local, index, args));
                call_args.push(quote!(#local));
                index += 1;
            }
        }
    }
    (conversions, call_args)
}
fn convert_argument(
    value: &ParsedValue,
    local: &Ident,
    index: usize,
    args: &TokenStream,
) -> TokenStream {
    let raw = quote!(::thinpack_ops::arg_value(#args, #index));
    match &value.kind {
        ValueKind::MutSlice => {
            let cell = format_ident!("__mutable_cell{index}");
            let guard = format_ident!("__mutable_guard{index}");
            quote! {
                let #cell = match #raw {
                    ::thinpack_ops::OpValue::MutableBytes(__cell) => ::std::rc::Rc::clone(__cell),
                    _ => return ::std::result::Result::Err(::thinpack_ops::OpError::named(
                        "TypeError", "expected Uint8Array",
                    )),
                };
                let mut #guard = #cell.borrow_mut();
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
fn target_type(value: &ParsedValue) -> TokenStream {
    let ty = &value.ty;
    if value.optional {
        quote!(::std::option::Option<#ty>)
    } else {
        quote!(#ty)
    }
}
fn output_tokens(parsed: &ParsedOp, call_args: &[TokenStream], awaited: bool) -> TokenStream {
    let name = &parsed.name;
    let call = quote!(#name(#(#call_args),*));
    let call = if awaited { quote!(#call.await) } else { call };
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
