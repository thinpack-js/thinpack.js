use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};
use syn::ItemFn;

use super::{MacroConfig, Op2Error};
use super::signature::*;
use super::signature_retval::RetVal;

pub const ENABLED: bool = true;

/// rquickjs implements `IntoJsFunc` for closures with at most eight parameters.
const MAX_FUNCTION_PARAMS: usize = 8;

fn unsupported(span: Span, message: impl Into<String>) -> Op2Error {
    syn::Error::new(span, format!("unsupported QuickJS op: {}", message.into())).into()
}

fn sync_config_supported(config: &MacroConfig) -> bool {
    *config
        == (MacroConfig {
            fast: config.fast,
            nofast: config.nofast,
            ..Default::default()
        })
}

fn async_config_supported(config: &MacroConfig) -> bool {
    config.async_lazy
        && *config
            == (MacroConfig {
                async_lazy: true,
                fast: config.fast,
                nofast: config.nofast,
                ..Default::default()
            })
}

fn validate_numeric(
    numeric: NumericArg,
    flag: NumericFlag,
    span: Span,
    role: &str,
) -> Result<(), Op2Error> {
    match (numeric, flag) {
        (NumericArg::__VOID__, _) => Err(unsupported(
            span,
            format!("{role}: raw pointer numeric types are not supported"),
        )),
        (
            NumericArg::i64 | NumericArg::u64 | NumericArg::isize | NumericArg::usize,
            NumericFlag::None,
        ) => Err(unsupported(
            span,
            format!("{role}: #[bigint] numeric types are not supported"),
        )),
        _ => Ok(()),
    }
}

fn validate_option_numeric(numeric: NumericArg, span: Span, role: &str) -> Result<(), Op2Error> {
    if numeric == NumericArg::__VOID__ {
        Err(unsupported(
            span,
            format!("{role}: raw pointer numeric types are not supported"),
        ))
    } else {
        Ok(())
    }
}

fn rust_arg_type<'a>(
    body: &'a ItemFn,
    index: usize,
    span: Span,
) -> Result<&'a syn::Type, Op2Error> {
    match &body.sig.inputs[index] {
        syn::FnArg::Typed(typed) => Ok(&typed.ty),
        syn::FnArg::Receiver(_) => Err(unsupported(span, "op receivers are not supported")),
    }
}

enum SyncReturn {
    Direct,
    ByteBuffer,
}

fn classify_sync_return(arg: &Arg, span: Span) -> Result<SyncReturn, Op2Error> {
    match arg {
        Arg::Void | Arg::VoidUndefined => Ok(SyncReturn::Direct),
        Arg::Numeric(numeric, flag) => {
            validate_numeric(*numeric, *flag, span, "return value")?;
            Ok(SyncReturn::Direct)
        }
        Arg::String(Strings::String | Strings::RefStr) => Ok(SyncReturn::Direct),
        Arg::OptionNumeric(numeric, _) => {
            validate_option_numeric(*numeric, span, "return value")?;
            Ok(SyncReturn::Direct)
        }
        Arg::OptionString(Strings::String | Strings::RefStr) => Ok(SyncReturn::Direct),
        Arg::Buffer(
            BufferType::Vec(NumericArg::u8) | BufferType::BoxSlice(NumericArg::u8),
            BufferMode::Default,
            BufferSource::TypedArray,
        ) => Ok(SyncReturn::ByteBuffer),
        _ => Err(unsupported(
            span,
            format!(
                "return value: only (), bool/numeric scalars, String/&str, Option scalars/strings, and owned u8 #[buffer] values are supported (got {arg:?})"
            ),
        )),
    }
}

fn validate_async_return(arg: &Arg, span: Span) -> Result<(), Op2Error> {
    match arg {
        Arg::Void | Arg::VoidUndefined => Ok(()),
        Arg::Numeric(numeric, flag) => validate_numeric(*numeric, *flag, span, "return value"),
        Arg::String(Strings::String) => Ok(()),
        Arg::Buffer(
            BufferType::Vec(NumericArg::u8) | BufferType::BoxSlice(NumericArg::u8),
            BufferMode::Default,
            BufferSource::TypedArray,
        ) => Ok(()),
        _ => Err(unsupported(
            span,
            format!(
                "async return value: only (), bool/numeric scalars, owned String, and owned u8 #[buffer] values are supported (got {arg:?})"
            ),
        )),
    }
}

pub fn lower(
    config: MacroConfig,
    name: Ident,
    body: ItemFn,
    sig: ParsedSignature,
) -> Result<TokenStream, Op2Error> {
    if sig.ret_val.is_async() {
        return lower_async(config, name, body, sig);
    }
    if !sync_config_supported(&config) || !sig.generic_bounds.is_empty() {
        return Err(unsupported(
            name.span(),
            "config/generics: sync ops only support the fast/nofast flags",
        ));
    }

    let (ret_arg, fallible) = match &sig.ret_val {
        RetVal::Value(arg) => (arg, false),
        RetVal::Result(inner) => match &**inner {
            RetVal::Value(arg) => (arg, true),
            _ => {
                return Err(unsupported(
                    sig.ret_span,
                    "return value: nested or async Result values are not supported",
                ));
            }
        },
        RetVal::Future(_) => unreachable!(),
    };
    let return_kind = classify_sync_return(ret_arg, sig.ret_span)?;

    let mut params = Vec::new();
    let mut conversions = Vec::new();
    let mut args = Vec::new();
    for (index, (arg, _)) in sig.args.iter().enumerate() {
        let id = format_ident!("arg{index}");
        let span = sig
            .arg_spans
            .get(index)
            .copied()
            .unwrap_or_else(|| name.span());
        match arg {
            Arg::Ref(RefType::Ref, Special::OpState) => args.push(quote!(&state.borrow())),
            Arg::Ref(RefType::Mut, Special::OpState) => {
                args.push(quote!(&mut *state.borrow_mut()))
            }
            Arg::RcRefCell(Special::OpState) => args.push(quote!(state.clone())),
            Arg::Numeric(numeric, flag) => {
                validate_numeric(*numeric, *flag, span, "argument")?;
                let ty = rust_arg_type(&body, index, span)?;
                params.push(quote!(#id: #ty));
                args.push(quote!(#id));
            }
            Arg::String(Strings::String) => {
                params.push(quote!(#id: std::string::String));
                args.push(quote!(#id));
            }
            Arg::String(Strings::RefStr) => {
                params.push(quote!(#id: std::string::String));
                args.push(quote!(&#id));
            }
            Arg::OptionNumeric(numeric, _) => {
                validate_option_numeric(*numeric, span, "argument")?;
                let ty = rust_arg_type(&body, index, span)?;
                params.push(quote!(#id: #ty));
                args.push(quote!(#id));
            }
            Arg::OptionString(Strings::String) => {
                params.push(quote!(#id: std::option::Option<std::string::String>));
                args.push(quote!(#id));
            }
            Arg::OptionString(Strings::RefStr) => {
                params.push(quote!(#id: std::option::Option<std::string::String>));
                args.push(quote!(#id.as_deref()));
            }
            Arg::Buffer(
                BufferType::Slice(RefType::Ref, NumericArg::u8),
                BufferMode::Default,
                BufferSource::TypedArray,
            ) => {
                params.push(quote!(#id: rquickjs::TypedArray<'js, u8>));
                let holder = format_ident!("arg{index}_array");
                conversions.push(quote! {
                    let #holder = #id;
                    let #id = unsafe { #holder.as_bytes() }.ok_or_else(|| {
                        rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                    })?;
                });
                args.push(quote!(#id));
            }
            Arg::Buffer(
                BufferType::Slice(RefType::Mut, NumericArg::u8),
                BufferMode::Default,
                BufferSource::TypedArray,
            ) => {
                params.push(quote!(#id: rquickjs::TypedArray<'js, u8>));
                let holder = format_ident!("arg{index}_raw");
                conversions.push(quote! {
                    let mut #holder = #id.as_raw().ok_or_else(|| {
                        rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                    })?;
                });
                args.push(quote!(unsafe { #holder.as_mut() }));
            }
            Arg::Buffer(
                BufferType::Vec(NumericArg::u8),
                BufferMode::Copy,
                BufferSource::TypedArray,
            )
            | Arg::Buffer(
                BufferType::BoxSlice(NumericArg::u8),
                BufferMode::Copy,
                BufferSource::TypedArray,
            ) => {
                params.push(quote!(#id: rquickjs::TypedArray<'js, u8>));
                let holder = format_ident!("arg{index}_array");
                let owned = if matches!(
                    arg,
                    Arg::Buffer(BufferType::BoxSlice(_), _, _)
                ) {
                    quote!(.to_vec().into_boxed_slice())
                } else {
                    quote!(.to_vec())
                };
                conversions.push(quote! {
                    let #holder = #id;
                    let #id = unsafe { #holder.as_bytes() }.ok_or_else(|| {
                        rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                    })?#owned;
                });
                args.push(quote!(#id));
            }
            _ => {
                return Err(unsupported(
                    span,
                    format!(
                        "argument: only &OpState/&mut OpState/Rc<RefCell<OpState>>, bool/numeric scalars, String/&str, Option scalars/strings, and u8 #[buffer] values are supported (got {arg:?})"
                    ),
                ));
            }
        }
    }
    if params.len() + 1 > MAX_FUNCTION_PARAMS {
        return Err(unsupported(
            name.span(),
            format!(
                "argument count: rquickjs callbacks support at most {} arguments",
                MAX_FUNCTION_PARAMS - 1
            ),
        ));
    }

    let outcome = match (return_kind, fallible) {
        (SyncReturn::Direct, false) => quote!(Ok::<_, rquickjs::Error>(call(#(#args),*))),
        (SyncReturn::Direct, true) => quote! {
            call(#(#args),*).map_err(|err| crate::throw_js_error(&call_ctx, &err))
        },
        (SyncReturn::ByteBuffer, false) => quote! {
            rquickjs::TypedArray::new(call_ctx.clone(), Vec::<u8>::from(call(#(#args),*)))
        },
        (SyncReturn::ByteBuffer, true) => quote! {
            call(#(#args),*)
                .map_err(|err| crate::throw_js_error(&call_ctx, &err))
                .and_then(|value| {
                    rquickjs::TypedArray::new(call_ctx.clone(), Vec::<u8>::from(value))
                })
        },
    };
    let arity = params.len();
    let name_str = name.to_string();
    Ok(quote! {
        const fn #name() -> crate::OpDecl {
            #body
            fn install<'js>(ctx: rquickjs::Ctx<'js>, state: crate::SharedState, _op_id: crate::OpId)
                -> rquickjs::Result<rquickjs::Function<'js>>
            {
                rquickjs::Function::new(ctx, move |call_ctx: rquickjs::Ctx<'js>, #(#params),*| {
                    #(#conversions)*
                    #outcome
                })?.with_length(#arity)
            }
            crate::OpDecl { name: #name_str, is_async: false, install }
        }
    })
}

fn lower_async(
    config: MacroConfig,
    name: Ident,
    body: ItemFn,
    sig: ParsedSignature,
) -> Result<TokenStream, Op2Error> {
    if !async_config_supported(&config) {
        return Err(unsupported(
            name.span(),
            "config: async ops require the async(lazy) flag (only fast/nofast are additionally accepted)",
        ));
    }
    if !sig.generic_bounds.is_empty() || !sig.lifetimes.is_empty() {
        return Err(unsupported(
            name.span(),
            "generics/lifetimes: async ops cannot be generic",
        ));
    }

    let (ret_arg, fallible) = match &sig.ret_val {
        RetVal::Future(inner) => match &**inner {
            RetVal::Value(arg) => (arg, false),
            RetVal::Result(result) => match &**result {
                RetVal::Value(arg) => (arg, true),
                _ => {
                    return Err(unsupported(
                        sig.ret_span,
                        "return value: nested Result/Future values are not supported",
                    ));
                }
            },
            RetVal::Future(_) => {
                return Err(unsupported(
                    sig.ret_span,
                    "return value: nested Future values are not supported",
                ));
            }
        },
        RetVal::Value(_) | RetVal::Result(_) => {
            return Err(unsupported(
                sig.ret_span,
                "return value: only async fn return types are supported",
            ));
        }
    };
    validate_async_return(ret_arg, sig.ret_span)?;

    let mut params = Vec::new();
    let mut conversions = Vec::new();
    let mut args = Vec::new();
    for (index, (arg, _)) in sig.args.iter().enumerate() {
        let id = format_ident!("arg{index}");
        let span = sig
            .arg_spans
            .get(index)
            .copied()
            .unwrap_or_else(|| name.span());
        match arg {
            Arg::RcRefCell(Special::OpState) => args.push(quote!(state.clone())),
            Arg::Numeric(numeric, flag) => {
                validate_numeric(*numeric, *flag, span, "argument")?;
                let ty = rust_arg_type(&body, index, span)?;
                params.push(quote!(#id: #ty));
                args.push(quote!(#id));
            }
            Arg::String(Strings::String) => {
                params.push(quote!(#id: rquickjs::Value<'js>));
                conversions.push(quote! {
                    let #id = #id.as_string().ok_or_else(|| {
                        rquickjs::Exception::throw_type(&call_ctx, "expected string")
                    })?.to_string()?;
                });
                args.push(quote!(#id));
            }
            Arg::Buffer(
                BufferType::Vec(NumericArg::u8),
                BufferMode::Copy,
                BufferSource::TypedArray,
            )
            | Arg::Buffer(
                BufferType::BoxSlice(NumericArg::u8),
                BufferMode::Copy,
                BufferSource::TypedArray,
            ) => {
                params.push(quote!(#id: rquickjs::TypedArray<'js, u8>));
                let holder = format_ident!("arg{index}_array");
                let owned = if matches!(
                    arg,
                    Arg::Buffer(BufferType::BoxSlice(_), _, _)
                ) {
                    quote!(.to_vec().into_boxed_slice())
                } else {
                    quote!(.to_vec())
                };
                conversions.push(quote! {
                    let #holder = #id;
                    let #id = unsafe { #holder.as_bytes() }.ok_or_else(|| {
                        rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                    })?#owned;
                });
                args.push(quote!(#id));
            }
            _ => {
                return Err(unsupported(
                    span,
                    format!(
                        "async argument: only Rc<RefCell<OpState>>, bool/numeric scalars, owned String, and copied u8 #[buffer] values are supported (got {arg:?})"
                    ),
                ));
            }
        }
    }
    if params.len() + 2 > MAX_FUNCTION_PARAMS {
        return Err(unsupported(
            name.span(),
            format!(
                "argument count: async rquickjs callbacks support at most {} arguments",
                MAX_FUNCTION_PARAMS - 2
            ),
        ));
    }

    let submit = if fallible {
        quote!(crate::submit_lazy(&state, op_id, promise_id, future);)
    } else {
        quote!(crate::submit_lazy_infallible(&state, op_id, promise_id, future);)
    };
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
                    #submit
                    Ok::<_, rquickjs::Error>(())
                })?.with_length(#arity)
            }
            crate::OpDecl { name: #name_str, is_async: true, install }
        }
    })
}
