use proc_macro2::{Ident, TokenStream};
use quote::{format_ident, quote};
use syn::{ItemFn, spanned::Spanned};

use super::signature::*;
use super::signature_retval::RetVal;
use super::{MacroConfig, Op2Error};

pub const ENABLED: bool = true;

pub fn lower(
    config: MacroConfig,
    name: Ident,
    body: ItemFn,
    sig: ParsedSignature,
) -> Result<TokenStream, Op2Error> {
    let unsupported = || syn::Error::new(name.span(), "unsupported QuickJS probe op signature");
    if sig.ret_val.is_async() {
        return lower_async(config, name, body, sig);
    }
    if config
            != (MacroConfig {
                nofast: config.nofast,
                ..Default::default()
            })
        || !sig.generic_bounds.is_empty()
    {
        return Err(unsupported().into());
    }
    let mut params = Vec::new();
    let mut conversions = Vec::new();
    let mut args = Vec::new();
    for (i, (arg, _)) in sig.args.iter().enumerate() {
        let id = format_ident!("arg{i}");
        match arg {
            Arg::Ref(RefType::Ref, Special::OpState) => args.push(quote!(&state.borrow())),
            Arg::Numeric(_, NumericFlag::None) => {
                let syn::FnArg::Typed(typed) = &body.sig.inputs[i] else {
                    return Err(unsupported().into());
                };
                let ty = &typed.ty;
                params.push(quote!(#id: #ty));
                args.push(quote!(#id));
            }
            Arg::String(Strings::RefStr) => {
                params.push(quote!(#id: std::string::String));
                args.push(quote!(&#id));
            }
            Arg::Buffer(
                BufferType::Slice(RefType::Mut, NumericArg::u8),
                BufferMode::Default,
                BufferSource::TypedArray,
            ) => {
                if !conversions.is_empty() {
                    return Err(unsupported().into());
                }
                params.push(quote!(#id: rquickjs::TypedArray<'js, u8>));
                conversions.push(quote! {
                    let mut #id = #id.as_raw().ok_or(rquickjs::Error::Unknown)?;
                });
                args.push(quote!(unsafe { #id.as_mut() }));
            }
            _ => {
                return Err(syn::Error::new(
                    body.sig.inputs[i].span(),
                    "unsupported QuickJS probe argument",
                )
                .into());
            }
        }
    }
    let fallible = matches!(sig.ret_val, RetVal::Result(_));
    if fallible {
        params.insert(0, quote!(errors: rquickjs::Ctx<'js>));
    }
    let outcome = match sig.ret_val {
        RetVal::Value(Arg::Numeric(_, _) | Arg::Void) => {
            quote!(Ok::<_, rquickjs::Error>(call(#(#args),*)))
        }
        RetVal::Result(inner) if matches!(*inner, RetVal::Value(Arg::Numeric(_, _))) => {
            quote!(call(#(#args),*).map_err(|err| rquickjs::Exception::throw_message(&errors, &err.to_string())))
        }
        _ => return Err(unsupported().into()),
    };
    let arity = params.len() - usize::from(fallible);
    let name_str = name.to_string();
    Ok(quote! {
        const fn #name() -> crate::OpDecl {
            #body
            fn install<'js>(ctx: rquickjs::Ctx<'js>, state: crate::SharedState, _op_id: crate::OpId)
                -> rquickjs::Result<rquickjs::Function<'js>>
            {
                rquickjs::Function::new(ctx, move |#(#params),*| {
                    #(#conversions)*
                    #outcome
                })?.with_length(#arity)
            }
            crate::OpDecl { name: #name_str, is_async: false, install }
        }
    })
}

fn lower_async(
    config: MacroConfig, name: Ident, body: ItemFn, sig: ParsedSignature,
) -> Result<TokenStream, Op2Error> {
    let unsupported = || syn::Error::new(name.span(), "unsupported QuickJS lazy op signature");
    if !config.async_lazy || config != (MacroConfig { async_lazy: true, fast: config.fast, ..Default::default() })
        || !sig.generic_bounds.is_empty()
        || !matches!(sig.ret_val.get_future(), Some(RetVal::Result(inner))
            if matches!(&**inner, RetVal::Value(
                Arg::Buffer(BufferType::Vec(NumericArg::u8) | BufferType::BoxSlice(NumericArg::u8), _, BufferSource::TypedArray)
                | Arg::String(Strings::String)
                | Arg::Numeric(NumericArg::u32, NumericFlag::None)
                | Arg::Void
            )))
    {
        return Err(unsupported().into());
    }

    let mut params = Vec::new();
    let mut conversions = Vec::new();
    let mut args = Vec::new();
    for (index, (arg, _)) in sig.args.iter().enumerate() {
        let id = format_ident!("arg{index}");
        match arg {
            Arg::RcRefCell(Special::OpState) => args.push(quote!(state.clone())),
            Arg::String(Strings::String) => {
                params.push(quote!(#id: rquickjs::Value<'js>));
                conversions.push(quote! {
                    let #id = #id.as_string().ok_or_else(|| {
                        rquickjs::Exception::throw_type(&call_ctx, "expected path string")
                    })?.to_string()?;
                });
                args.push(quote!(#id));
            }
            Arg::Buffer(BufferType::Vec(NumericArg::u8), BufferMode::Copy, BufferSource::TypedArray) => {
                params.push(quote!(#id: rquickjs::TypedArray<'js, u8>));
                conversions.push(quote! {
                    let #id = unsafe { #id.as_bytes() }.ok_or_else(|| {
                        rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                    })?.to_vec();
                });
                args.push(quote!(#id));
            }
            Arg::Numeric(_, NumericFlag::None) => {
                let syn::FnArg::Typed(typed) = &body.sig.inputs[index] else {
                    return Err(unsupported().into());
                };
                let ty = &typed.ty;
                params.push(quote!(#id: #ty));
                args.push(quote!(#id));
            }
            _ => return Err(unsupported().into()),
        }
    }
    let arity = params.len() + 1;
    let name_str = name.to_string();
    Ok(quote! {
        const fn #name() -> crate::OpDecl {
            #body
            fn install<'js>(ctx: rquickjs::Ctx<'js>, state: crate::SharedState, op_id: crate::OpId)
                -> rquickjs::Result<rquickjs::Function<'js>>
            {
                rquickjs::Function::new(ctx, move |call_ctx: rquickjs::Ctx<'js>, promise_id: i32, #(#params),*| {
                    #(#conversions)*
                    let future = call(#(#args),*);
                    crate::submit_lazy(&state, op_id, promise_id, future);
                    Ok::<_, rquickjs::Error>(())
                })?.with_length(#arity)
            }
            crate::OpDecl { name: #name_str, is_async: true, install }
        }
    })
}
