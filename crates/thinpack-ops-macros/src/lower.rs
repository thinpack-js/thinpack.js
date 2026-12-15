//! Lowering of backend-neutral op metadata to engine-neutral `OpDecl` declarations.

use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};

use crate::parse::{AsyncKind, OpInput, ParsedOp, ParsedValue, ValueKind};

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
        #visibility fn #ident() -> ::thinpack_ops::OpDecl {
            type __ThinpackResult = ::std::result::Result<::thinpack_ops::OpValue, ::thinpack_ops::OpError>;
            #inner_function
            #declaration
        }
    }
}
fn lower_sync(parsed: &ParsedOp, name: &str, handler: &Ident) -> TokenStream {
    let has_state = parsed
        .inputs
        .iter()
        .any(|input| matches!(input, OpInput::State { .. }));
    let (conversions, call_args) = arguments(parsed, &quote!(__args));
    let call = call_inner(parsed, &call_args);
    let output = output_tokens(parsed, call, false);
    let params = if has_state {
        quote!(__state: &mut ::thinpack_ops::OpState, __args: &[::thinpack_ops::OpValue])
    } else {
        quote!(__args: &[::thinpack_ops::OpValue])
    };
    let constructor = if has_state {
        quote!(::thinpack_ops::OpDecl::sync_with_state(#name, #handler))
    } else {
        quote!(::thinpack_ops::OpDecl::sync(#name, #handler))
    };
    quote! {
        fn #handler(#params) -> ::thinpack_ops::OpValue {
            let __result: __ThinpackResult = (move || -> __ThinpackResult {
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
    let (conversions, call_args) = arguments(parsed, &quote!(&__args));
    let call = call_inner(parsed, &call_args);
    let output = output_tokens(parsed, call, true);
    let constructor = match kind {
        AsyncKind::Eager => quote!(::thinpack_ops::OpDecl::async_op(#name, #handler)),
        AsyncKind::Lazy => quote!(::thinpack_ops::OpDecl::lazy_async(#name, #handler)),
    };
    quote! {
        fn #handler(__args: ::std::vec::Vec<::thinpack_ops::OpValue>) -> ::thinpack_ops::OpFuture {
            ::std::boxed::Box::pin(async move {
                #run(__args).await.unwrap_or_else(::thinpack_ops::OpValue::Error)
            })
        }
        async fn #run(__args: ::std::vec::Vec<::thinpack_ops::OpValue>) -> __ThinpackResult {
            #(#conversions)*
            #output
        }
        #constructor
    }
}
fn arguments(parsed: &ParsedOp, args: &TokenStream) -> (Vec<TokenStream>, Vec<TokenStream>) {
    let (mut conversions, mut call_args) = (Vec::new(), Vec::new());
    let mut index = 0_usize;
    for input in &parsed.inputs {
        match input {
            OpInput::State { mutable } => call_args.push(if *mutable {
                quote!(__state)
            } else {
                quote!(&*__state)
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
    if let ValueKind::Number { name, bigint: true } = &value.kind {
        let ty = Ident::new(name, Span::call_site());
        return if value.optional {
            quote! {
                let #local: ::std::option::Option<#ty> = match #raw {
                    ::thinpack_ops::OpValue::Void | ::thinpack_ops::OpValue::Null => ::std::option::Option::None,
                    __value => ::std::option::Option::Some(::thinpack_ops::from_op_bigint::<#ty>(__value)?),
                };
            }
        } else {
            quote!(let #local: #ty = ::thinpack_ops::from_op_bigint::<#ty>(#raw)?;)
        };
    }
    let target = type_tokens(value);
    quote!(let #local: #target = ::thinpack_ops::FromOpValue::from_op_value(#raw)?;)
}
fn type_tokens(value: &ParsedValue) -> TokenStream {
    let inner = match &value.kind {
        ValueKind::Bool => quote!(bool),
        ValueKind::Number { name, .. } => {
            let ty = Ident::new(name, Span::call_site());
            quote!(#ty)
        }
        ValueKind::Str { borrowed: true } => quote!(&str),
        ValueKind::Str { borrowed: false } => quote!(::std::string::String),
        ValueKind::Slice => quote!(&[u8]),
        ValueKind::Vec => quote!(::std::vec::Vec<u8>),
        ValueKind::Boxed => quote!(::std::boxed::Box<[u8]>),
    };
    if value.optional {
        quote!(::std::option::Option<#inner>)
    } else {
        inner
    }
}
fn call_inner(parsed: &ParsedOp, call_args: &[TokenStream]) -> TokenStream {
    let name = &parsed.name;
    quote!(#name(#(#call_args),*))
}
fn output_tokens(parsed: &ParsedOp, call: TokenStream, awaited: bool) -> TokenStream {
    let call = if awaited { quote!(#call.await) } else { call };
    let return_value = parsed.return_value;
    let bind = if return_value.fallible {
        quote!(let __value = #call.map_err(::thinpack_ops::IntoOpError::into_op_error)?;)
    } else {
        quote!(let __value = #call;)
    };
    let convert = if !return_value.bigint {
        quote!(::thinpack_ops::IntoOpValue::into_op_value(__value))
    } else if return_value.optional {
        quote! {
            match __value {
                ::std::option::Option::None => ::std::result::Result::Ok(::thinpack_ops::OpValue::Null),
                ::std::option::Option::Some(__value) => ::std::result::Result::Ok(::thinpack_ops::bigint_to_op_value(__value)),
            }
        }
    } else {
        quote!(::std::result::Result::Ok(
            ::thinpack_ops::bigint_to_op_value(__value)
        ))
    };
    quote! {
        #bind
        #convert
    }
}
