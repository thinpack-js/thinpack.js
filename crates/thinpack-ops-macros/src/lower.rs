//! Lowering of backend-neutral op metadata to engine-neutral `OpDecl` declarations.
//!
//! Future V8 or rquickjs lowerings can reuse the parser and replace this module without
//! changing signatures or diagnostics.

use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};

use crate::parse::{
    AsyncKind, OpInput, OpSignature, ParsedOp, ParsedValue, ReturnValue, StringForm, ValueKind,
};

/// Generates the `OpDecl`-returning function for a parsed op.
pub(crate) fn lower(parsed: &ParsedOp) -> TokenStream {
    debug_assert!(!parsed.attributes.fast || !parsed.attributes.nofast);
    debug_assert!(!parsed.attributes.fast || !parsed.attributes.reentrant);
    debug_assert!(!parsed.attributes.reentrant || parsed.attributes.async_mode.is_none());
    let signature = &parsed.signature;
    let name = &signature.name;
    let visibility = &signature.visibility;
    let attributes = &signature.passthrough_attrs;
    let inner_function = &parsed.function;
    let value_count = signature
        .inputs
        .iter()
        .filter(|input| matches!(input, OpInput::Value(_)))
        .count();
    let handler = format_ident!("__thinpack_handler");
    let run = format_ident!("__thinpack_run");

    let declaration = if signature.async_kind.is_some() {
        lower_async(signature, value_count, &handler, &run)
    } else {
        lower_sync(signature, value_count, &handler, &run)
    };
    quote! {
        #(#attributes)*
        #visibility fn #name() -> ::thinpack_ops::OpDecl {
            #inner_function
            #declaration
        }
    }
}

fn lower_sync(
    signature: &OpSignature,
    value_count: usize,
    handler: &Ident,
    run: &Ident,
) -> TokenStream {
    let has_state = signature
        .inputs
        .iter()
        .any(|input| matches!(input, OpInput::State(_)));
    let args_param = if value_count > 0 {
        quote!(__args: &[::thinpack_ops::OpValue])
    } else {
        quote!(_args: &[::thinpack_ops::OpValue])
    };
    let run_params = if has_state {
        quote!(__state: &mut ::thinpack_ops::OpState, #args_param)
    } else {
        args_param
    };
    let handler_params = if has_state {
        quote!(__state: &mut ::thinpack_ops::OpState, __args: &[::thinpack_ops::OpValue])
    } else {
        quote!(__args: &[::thinpack_ops::OpValue])
    };
    let run_call = if has_state {
        quote!(#run(__state, __args))
    } else {
        quote!(#run(__args))
    };
    let Components {
        conversions,
        call_args,
    } = components(signature, &quote!(__args));
    let call = call_inner(signature, &call_args);
    let output = output_tokens(signature, quote!(#call), false);
    let name_str = &signature.name_str;
    let constructor = if has_state {
        quote!(::thinpack_ops::OpDecl::sync_with_state(#name_str, #handler))
    } else {
        quote!(::thinpack_ops::OpDecl::sync(#name_str, #handler))
    };
    quote! {
        fn #handler(#handler_params) -> ::thinpack_ops::OpValue {
            match #run_call {
                ::std::result::Result::Ok(__value) => __value,
                ::std::result::Result::Err(__error) => ::thinpack_ops::OpValue::Error(__error),
            }
        }

        fn #run(
            #run_params
        ) -> ::std::result::Result<::thinpack_ops::OpValue, ::thinpack_ops::OpError> {
            #(#conversions)*
            #output
        }

        #constructor
    }
}

fn lower_async(
    signature: &OpSignature,
    value_count: usize,
    handler: &Ident,
    run: &Ident,
) -> TokenStream {
    let handler_arg = if value_count > 0 {
        format_ident!("__args")
    } else {
        format_ident!("_args")
    };
    let run_param = if value_count > 0 {
        quote!(__args: ::std::vec::Vec<::thinpack_ops::OpValue>)
    } else {
        quote!(_args: ::std::vec::Vec<::thinpack_ops::OpValue>)
    };
    let Components {
        conversions,
        call_args,
    } = components(signature, &quote!(&__args));
    let call = call_inner(signature, &call_args);
    let output = output_tokens(signature, quote!(#call), true);
    let name_str = &signature.name_str;
    let constructor = match signature.async_kind {
        Some(AsyncKind::Eager) => {
            quote!(::thinpack_ops::OpDecl::async_op(#name_str, #handler))
        }
        Some(AsyncKind::Lazy) => {
            quote!(::thinpack_ops::OpDecl::lazy_async(#name_str, #handler))
        }
        None => quote!(::thinpack_ops::OpDecl::async_op(#name_str, #handler)),
    };
    quote! {
        fn #handler(
            #handler_arg: ::std::vec::Vec<::thinpack_ops::OpValue>
        ) -> ::thinpack_ops::OpFuture {
            let __future: ::thinpack_ops::OpFuture = ::std::boxed::Box::pin(async move {
                match #run(#handler_arg).await {
                    ::std::result::Result::Ok(__value) => __value,
                    ::std::result::Result::Err(__error) => {
                        ::thinpack_ops::OpValue::Error(__error)
                    }
                }
            });
            __future
        }

        async fn #run(
            #run_param
        ) -> ::std::result::Result<::thinpack_ops::OpValue, ::thinpack_ops::OpError> {
            #(#conversions)*
            #output
        }

        #constructor
    }
}

fn components(signature: &OpSignature, args_source: &TokenStream) -> Components {
    let mut conversions = Vec::new();
    let mut call_args = Vec::new();
    let mut index = 0_usize;
    for input in &signature.inputs {
        match input {
            OpInput::State(state) => {
                if state.mutable {
                    call_args.push(quote!(__state));
                } else {
                    call_args.push(quote!(&*__state));
                }
            }
            OpInput::Value(value) => {
                let local = format_ident!("__arg{index}");
                conversions.push(convert_argument(*value, &local, index, args_source));
                call_args.push(quote!(#local));
                index += 1;
            }
        }
    }
    Components {
        conversions,
        call_args,
    }
}

struct Components {
    conversions: Vec<TokenStream>,
    call_args: Vec<TokenStream>,
}

fn convert_argument(
    value: ParsedValue,
    local: &Ident,
    index: usize,
    args_source: &TokenStream,
) -> TokenStream {
    if let ValueKind::Integer { kind, bigint: true } = value.kind {
        let ty = Ident::new(kind.rust_name(), Span::call_site());
        let raw = quote!(::thinpack_ops::arg_value(#args_source, #index));
        if value.optional {
            quote! {
                let #local: ::std::option::Option<#ty> = match #raw {
                    ::thinpack_ops::OpValue::Void | ::thinpack_ops::OpValue::Null => None,
                    __value => Some(::thinpack_ops::from_op_bigint::<#ty>(__value)?),
                };
            }
        } else {
            quote! {
                let #local: #ty = ::thinpack_ops::from_op_bigint::<#ty>(#raw)?;
            }
        }
    } else {
        let target = type_tokens(value);
        quote! {
            let #local: #target = ::thinpack_ops::from_op_value(
                ::thinpack_ops::arg_value(#args_source, #index)
            )?;
        }
    }
}

fn type_tokens(value: ParsedValue) -> TokenStream {
    let inner = match value.kind {
        ValueKind::Bool => quote!(bool),
        ValueKind::Integer { kind, .. } => {
            let ident = Ident::new(kind.rust_name(), Span::call_site());
            quote!(#ident)
        }
        ValueKind::Float { kind } => {
            let ident = Ident::new(kind.rust_name(), Span::call_site());
            quote!(#ident)
        }
        ValueKind::String {
            form: StringForm::Owned,
        } => quote!(::std::string::String),
        ValueKind::String {
            form: StringForm::Ref,
        } => quote!(&str),
        ValueKind::String {
            form: StringForm::Cow,
        } => quote!(::std::borrow::Cow<'_, str>),
        ValueKind::Buffer {
            shape: crate::parse::BufferShape::Slice,
        } => quote!(&[u8]),
        ValueKind::Buffer {
            shape: crate::parse::BufferShape::Vec,
        } => quote!(::std::vec::Vec<u8>),
        ValueKind::Buffer {
            shape: crate::parse::BufferShape::Box,
        } => quote!(::std::boxed::Box<[u8]>),
    };
    if value.optional {
        quote!(::std::option::Option<#inner>)
    } else {
        inner
    }
}

fn call_inner(signature: &OpSignature, call_args: &[TokenStream]) -> TokenStream {
    let name = &signature.name;
    quote!(#name(#(#call_args),*))
}

fn output_tokens(signature: &OpSignature, call: TokenStream, awaited: bool) -> TokenStream {
    let value = format_ident!("__out");
    let call = if awaited { quote!(#call.await) } else { call };
    let bind = if signature.return_value.fallible {
        quote! {
            let #value = #call
                .map_err(|__error| ::thinpack_ops::IntoOpError::into_op_error(__error))?;
        }
    } else {
        quote!(let #value = #call;)
    };
    let convert = return_conversion(signature.return_value, &value);
    quote! {
        #bind
        #convert
    }
}

fn return_conversion(return_value: ReturnValue, value: &Ident) -> TokenStream {
    if return_value.bigint {
        if return_value.optional {
            quote! {
                match #value {
                    ::std::option::Option::None => {
                        ::std::result::Result::Ok(::thinpack_ops::OpValue::Null)
                    }
                    ::std::option::Option::Some(__value) => {
                        ::std::result::Result::Ok(
                            ::thinpack_ops::bigint_to_op_value(__value)
                        )
                    }
                }
            }
        } else {
            quote! {
                ::std::result::Result::Ok(::thinpack_ops::bigint_to_op_value(#value))
            }
        }
    } else {
        quote!(::thinpack_ops::IntoOpValue::into_op_value(#value))
    }
}
