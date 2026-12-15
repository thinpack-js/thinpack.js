use proc_macro2::{Ident, Span, TokenStream};
use quote::{format_ident, quote};
use syn::ItemFn;

use super::signature::*;
use super::signature_retval::RetVal;
use super::{MacroConfig, Op2Error};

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

#[derive(Copy, Clone)]
enum AsyncScheduling {
    Eager,
    Lazy,
    Deferred,
}

fn async_scheduling(config: &MacroConfig, span: Span) -> Result<AsyncScheduling, Op2Error> {
    if config.fake_async {
        return Err(unsupported(
            span,
            "config: async(fake) ops are not supported",
        ));
    }
    let scheduling_flags = usize::from(config.async_eager)
        + usize::from(config.async_lazy)
        + usize::from(config.async_deferred);
    if scheduling_flags > 1 {
        return Err(unsupported(
            span,
            "config: conflicting async scheduling flags",
        ));
    }
    let scheduling = if config.async_lazy {
        AsyncScheduling::Lazy
    } else if config.async_deferred {
        AsyncScheduling::Deferred
    } else {
        AsyncScheduling::Eager
    };
    let expected = MacroConfig {
        async_eager: config.async_eager,
        async_lazy: config.async_lazy,
        async_deferred: config.async_deferred,
        fast: config.fast,
        nofast: config.nofast,
        ..Default::default()
    };
    if *config != expected {
        return Err(unsupported(
            span,
            "config: async ops only support the async scheduling flags and fast/nofast",
        ));
    }
    Ok(scheduling)
}

fn numeric_type_tokens(numeric: NumericArg) -> TokenStream {
    match numeric {
        NumericArg::bool => quote!(bool),
        NumericArg::i8 => quote!(i8),
        NumericArg::u8 => quote!(u8),
        NumericArg::i16 => quote!(i16),
        NumericArg::u16 => quote!(u16),
        NumericArg::i32 => quote!(i32),
        NumericArg::u32 => quote!(u32),
        NumericArg::i64 => quote!(i64),
        NumericArg::u64 => quote!(u64),
        NumericArg::isize => quote!(isize),
        NumericArg::usize => quote!(usize),
        NumericArg::f32 => quote!(f32),
        NumericArg::f64 => quote!(f64),
        NumericArg::__SMI__ | NumericArg::__VOID__ => quote!(()),
    }
}

fn is_bigint_numeric(numeric: NumericArg, flag: NumericFlag) -> bool {
    matches!(
        numeric,
        NumericArg::i64 | NumericArg::u64 | NumericArg::isize | NumericArg::usize
    ) && flag == NumericFlag::None
}

fn is_unsigned_bigint(numeric: NumericArg) -> bool {
    matches!(numeric, NumericArg::u64 | NumericArg::usize)
}

fn validate_numeric(
    numeric: NumericArg,
    _flag: NumericFlag,
    span: Span,
    role: &str,
) -> Result<(), Op2Error> {
    match numeric {
        NumericArg::__VOID__ => Err(unsupported(
            span,
            format!("{role}: raw pointer numeric types are not supported"),
        )),
        NumericArg::__SMI__ => Err(unsupported(
            span,
            format!("{role}: #[smi] numeric types are not supported"),
        )),
        _ => Ok(()),
    }
}

fn validate_option_numeric(
    numeric: NumericArg,
    _flag: NumericFlag,
    span: Span,
    role: &str,
) -> Result<(), Op2Error> {
    match numeric {
        NumericArg::__VOID__ => Err(unsupported(
            span,
            format!("{role}: raw pointer numeric types are not supported"),
        )),
        NumericArg::__SMI__ => Err(unsupported(
            span,
            format!("{role}: #[smi] numeric types are not supported"),
        )),
        _ => Ok(()),
    }
}

fn validate_string_kind(source: Strings, span: Span, role: &str) -> Result<(), Op2Error> {
    match source {
        Strings::String | Strings::RefStr | Strings::CowStr => Ok(()),
        Strings::CowByte => Err(unsupported(
            span,
            format!("{role}: #[string(onebyte)] Cow<[u8]> strings are not supported"),
        )),
    }
}

#[derive(Copy, Clone, Debug)]
enum BufferShape {
    Slice(RefType),
    Vec,
    BoxSlice,
    Bytes,
    BytesMut,
}

#[derive(Copy, Clone, Debug)]
struct ValidatedBuffer {
    shape: BufferShape,
    element: NumericArg,
    mode: BufferMode,
    source: BufferSource,
}

fn validate_buffer(
    buffer_type: BufferType,
    mode: BufferMode,
    source: BufferSource,
    span: Span,
    role: &str,
) -> Result<ValidatedBuffer, Op2Error> {
    let (shape, element) = match buffer_type {
        BufferType::Slice(mutability, element) => (BufferShape::Slice(mutability), element),
        BufferType::Vec(element) => (BufferShape::Vec, element),
        BufferType::BoxSlice(element) => (BufferShape::BoxSlice, element),
        BufferType::Bytes => (BufferShape::Bytes, NumericArg::u8),
        BufferType::BytesMut => (BufferShape::BytesMut, NumericArg::u8),
        BufferType::Ptr(..) => {
            return Err(unsupported(
                span,
                format!("{role}: raw pointer buffer types are not supported"),
            ));
        }
        other => {
            return Err(unsupported(
                span,
                format!("{role}: buffer type {other:?} is not supported"),
            ));
        }
    };
    match element {
        NumericArg::__VOID__ => {
            return Err(unsupported(
                span,
                format!("{role}: raw pointer buffer element types are not supported"),
            ));
        }
        NumericArg::__SMI__ => {
            return Err(unsupported(
                span,
                format!("{role}: #[smi] buffer element types are not supported"),
            ));
        }
        NumericArg::bool => {
            return Err(unsupported(
                span,
                format!("{role}: bool buffer element types are not supported"),
            ));
        }
        numeric => {
            if !matches!(source, BufferSource::TypedArray) && numeric != NumericArg::u8 {
                return Err(unsupported(
                    span,
                    format!(
                        "{role}: non-u8 buffer elements require the #[buffer] TypedArray source (got {numeric:?} with {source:?})"
                    ),
                ));
            }
        }
    }
    Ok(ValidatedBuffer {
        shape,
        element,
        mode,
        source,
    })
}

fn validate_buffer_arg(buffer: ValidatedBuffer, span: Span, role: &str) -> Result<(), Op2Error> {
    match buffer.shape {
        BufferShape::Slice(_) => {
            if buffer.mode != BufferMode::Default {
                return Err(unsupported(
                    span,
                    format!("{role}: borrowed #[buffer] slices require default buffer mode"),
                ));
            }
        }
        BufferShape::Vec | BufferShape::BoxSlice | BufferShape::Bytes | BufferShape::BytesMut => {
            if buffer.mode != BufferMode::Copy {
                return Err(unsupported(
                    span,
                    format!("{role}: owned buffer arguments require #[buffer(copy)]"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_buffer_return(buffer: ValidatedBuffer, span: Span) -> Result<(), Op2Error> {
    match buffer.shape {
        BufferShape::Slice(_) => Err(unsupported(
            span,
            "return value: borrowed #[buffer] slice returns are not supported",
        )),
        BufferShape::Vec | BufferShape::BoxSlice | BufferShape::Bytes | BufferShape::BytesMut => {
            if buffer.mode != BufferMode::Default {
                return Err(unsupported(
                    span,
                    "return value: owned #[buffer] returns require default buffer mode",
                ));
            }
            Ok(())
        }
    }
}

enum ReturnKind {
    Void,
    Number {
        optional: bool,
        bigint: bool,
        unsigned: bool,
        is_bool: bool,
    },
    String {
        optional: bool,
        source: Strings,
    },
    Buffer {
        optional: bool,
        shape: BufferShape,
        element: NumericArg,
        source: BufferSource,
    },
}

fn classify_sync_return(arg: &Arg, span: Span) -> Result<ReturnKind, Op2Error> {
    match arg {
        Arg::Void | Arg::VoidUndefined => Ok(ReturnKind::Void),
        Arg::Numeric(numeric, flag) => {
            validate_numeric(*numeric, *flag, span, "return value")?;
            let bigint = is_bigint_numeric(*numeric, *flag);
            Ok(ReturnKind::Number {
                optional: false,
                bigint,
                unsigned: bigint && is_unsigned_bigint(*numeric),
                is_bool: *numeric == NumericArg::bool,
            })
        }
        Arg::OptionNumeric(numeric, flag) => {
            validate_option_numeric(*numeric, *flag, span, "return value")?;
            let bigint = is_bigint_numeric(*numeric, *flag);
            Ok(ReturnKind::Number {
                optional: true,
                bigint,
                unsigned: bigint && is_unsigned_bigint(*numeric),
                is_bool: *numeric == NumericArg::bool,
            })
        }
        Arg::String(source) => {
            validate_string_kind(*source, span, "return value")?;
            Ok(ReturnKind::String {
                optional: false,
                source: *source,
            })
        }
        Arg::OptionString(source) => {
            validate_string_kind(*source, span, "return value")?;
            Ok(ReturnKind::String {
                optional: true,
                source: *source,
            })
        }
        Arg::Buffer(buffer_type, mode, source) => {
            let buffer = validate_buffer(*buffer_type, *mode, *source, span, "return value")?;
            validate_buffer_return(buffer, span)?;
            Ok(ReturnKind::Buffer {
                optional: false,
                shape: buffer.shape,
                element: buffer.element,
                source: buffer.source,
            })
        }
        Arg::OptionBuffer(buffer_type, mode, source) => {
            let buffer = validate_buffer(*buffer_type, *mode, *source, span, "return value")?;
            validate_buffer_return(buffer, span)?;
            Ok(ReturnKind::Buffer {
                optional: true,
                shape: buffer.shape,
                element: buffer.element,
                source: buffer.source,
            })
        }
        _ => Err(unsupported(
            span,
            format!(
                "return value: only (), bool/numeric scalars, #[bigint] integers, String/&str/Cow<str> (optionally Option), and owned #[buffer] values are supported (got {arg:?})"
            ),
        )),
    }
}

fn classify_async_return(arg: &Arg, span: Span) -> Result<ReturnKind, Op2Error> {
    match arg {
        Arg::Void | Arg::VoidUndefined => Ok(ReturnKind::Void),
        Arg::Numeric(numeric, flag) => {
            validate_numeric(*numeric, *flag, span, "return value")?;
            let bigint = is_bigint_numeric(*numeric, *flag);
            Ok(ReturnKind::Number {
                optional: false,
                bigint,
                unsigned: bigint && is_unsigned_bigint(*numeric),
                is_bool: *numeric == NumericArg::bool,
            })
        }
        Arg::OptionNumeric(numeric, flag) => {
            validate_option_numeric(*numeric, *flag, span, "async return value")?;
            let bigint = is_bigint_numeric(*numeric, *flag);
            Ok(ReturnKind::Number {
                optional: true,
                bigint,
                unsigned: bigint && is_unsigned_bigint(*numeric),
                is_bool: *numeric == NumericArg::bool,
            })
        }
        Arg::String(source) => {
            validate_string_kind(*source, span, "async return value")?;
            Ok(ReturnKind::String {
                optional: false,
                source: *source,
            })
        }
        Arg::OptionString(source) => {
            validate_string_kind(*source, span, "async return value")?;
            Ok(ReturnKind::String {
                optional: true,
                source: *source,
            })
        }
        Arg::Buffer(buffer_type, mode, source) => {
            let buffer = validate_buffer(*buffer_type, *mode, *source, span, "async return value")?;
            validate_buffer_return(buffer, span)?;
            Ok(ReturnKind::Buffer {
                optional: false,
                shape: buffer.shape,
                element: buffer.element,
                source: buffer.source,
            })
        }
        Arg::OptionBuffer(buffer_type, mode, source) => {
            let buffer = validate_buffer(*buffer_type, *mode, *source, span, "async return value")?;
            validate_buffer_return(buffer, span)?;
            Ok(ReturnKind::Buffer {
                optional: true,
                shape: buffer.shape,
                element: buffer.element,
                source: buffer.source,
            })
        }
        _ => Err(unsupported(
            span,
            format!(
                "async return value: only (), bool/numeric scalars, #[bigint] integers, String/&str/Cow<str> (optionally Option), and owned #[buffer] values are supported (got {arg:?})"
            ),
        )),
    }
}

fn buffer_into_vec_tokens(
    shape: BufferShape,
    element: NumericArg,
    value: TokenStream,
) -> TokenStream {
    let elem = numeric_type_tokens(element);
    match shape {
        BufferShape::Bytes | BufferShape::BytesMut => quote!(#value.to_vec()),
        BufferShape::Vec | BufferShape::BoxSlice => quote!(Vec::<#elem>::from(#value)),
        BufferShape::Slice(_) => unreachable!("borrowed buffer returns are rejected by validation"),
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

fn push_slice_buffer_arg(
    params: &mut Vec<TokenStream>,
    conversions: &mut Vec<TokenStream>,
    args: &mut Vec<TokenStream>,
    id: &Ident,
    index: usize,
    buffer: ValidatedBuffer,
    optional: bool,
) {
    let holder = format_ident!("arg{index}_holder");
    let mutable = matches!(buffer.shape, BufferShape::Slice(RefType::Mut));
    match buffer.source {
        BufferSource::TypedArray => {
            let elem = numeric_type_tokens(buffer.element);
            let slicer = if mutable {
                format_ident!("typed_array_slice_mut")
            } else {
                format_ident!("typed_array_slice")
            };
            if optional {
                params.push(quote!(
                    #id: std::option::Option<rquickjs::TypedArray<'js, #elem>>
                ));
                let holder_decl = if mutable {
                    quote!(let mut #holder = #id;)
                } else {
                    quote!(let #holder = #id;)
                };
                let holder_ref = if mutable {
                    quote!(&mut #holder)
                } else {
                    quote!(&#holder)
                };
                conversions.push(quote! {
                    #holder_decl
                    let #id = match #holder_ref {
                        Some(array) => Some(
                            crate::op2_support::#slicer::<#elem>(array).ok_or_else(|| {
                                rquickjs::Exception::throw_type(
                                    &call_ctx,
                                    "detached or misaligned buffer",
                                )
                            })?
                        ),
                        None => None,
                    };
                });
            } else {
                params.push(quote!(#id: rquickjs::TypedArray<'js, #elem>));
                let holder_decl = if mutable {
                    quote!(let mut #holder = #id;)
                } else {
                    quote!(let #holder = #id;)
                };
                let holder_ref = if mutable {
                    quote!(&mut #holder)
                } else {
                    quote!(&#holder)
                };
                conversions.push(quote! {
                    #holder_decl
                    let #id = crate::op2_support::#slicer::<#elem>(#holder_ref).ok_or_else(|| {
                        rquickjs::Exception::throw_type(
                            &call_ctx,
                            "detached or misaligned buffer",
                        )
                    })?;
                });
            }
        }
        BufferSource::ArrayBuffer | BufferSource::Any => {
            let ctor = if matches!(buffer.source, BufferSource::ArrayBuffer) {
                quote!(crate::op2_support::byte_view_from_array_buffer(&call_ctx, #id)?)
            } else {
                quote!(crate::op2_support::byte_view_from_any(&call_ctx, #id)?)
            };
            let method = if mutable {
                format_ident!("as_mut_bytes")
            } else {
                format_ident!("as_bytes")
            };
            params.push(quote!(#id: rquickjs::Value<'js>));
            if optional {
                let holder_decl = if mutable {
                    quote! {
                        let mut #holder = if #id.is_null() || #id.is_undefined() {
                            None
                        } else {
                            Some(#ctor)
                        };
                    }
                } else {
                    quote! {
                        let #holder = if #id.is_null() || #id.is_undefined() {
                            None
                        } else {
                            Some(#ctor)
                        };
                    }
                };
                let holder_ref = if mutable {
                    quote!(&mut #holder)
                } else {
                    quote!(&#holder)
                };
                conversions.push(quote! {
                    #holder_decl
                    let #id = match #holder_ref {
                        Some(view) => Some(view.#method().ok_or_else(|| {
                            rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                        })?),
                        None => None,
                    };
                });
            } else {
                let holder_decl = if mutable {
                    quote! {
                        let mut #holder = #ctor;
                    }
                } else {
                    quote! {
                        let #holder = #ctor;
                    }
                };
                conversions.push(quote! {
                    #holder_decl
                    let #id = #holder.#method().ok_or_else(|| {
                        rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                    })?;
                });
            }
        }
    }
    args.push(quote!(#id));
}

fn push_owned_buffer_arg(
    params: &mut Vec<TokenStream>,
    conversions: &mut Vec<TokenStream>,
    args: &mut Vec<TokenStream>,
    id: &Ident,
    index: usize,
    buffer: ValidatedBuffer,
    optional: bool,
) {
    let holder = format_ident!("arg{index}_holder");
    let elem = numeric_type_tokens(buffer.element);
    let owned_slice = match buffer.shape {
        BufferShape::BoxSlice => quote!(slice.to_vec().into_boxed_slice()),
        BufferShape::Bytes => quote!(::bytes::Bytes::copy_from_slice(slice)),
        BufferShape::BytesMut => quote!(::bytes::BytesMut::from(slice)),
        BufferShape::Vec | BufferShape::Slice(_) => quote!(slice.to_vec()),
    };
    match buffer.source {
        BufferSource::TypedArray => {
            if optional {
                params.push(quote!(
                    #id: std::option::Option<rquickjs::TypedArray<'js, #elem>>
                ));
                conversions.push(quote! {
                    let #holder = #id;
                    let #id = match &#holder {
                        Some(array) => Some({
                            let slice = crate::op2_support::typed_array_slice::<#elem>(array)
                                .ok_or_else(|| {
                                    rquickjs::Exception::throw_type(
                                        &call_ctx,
                                        "detached or misaligned buffer",
                                    )
                                })?;
                            #owned_slice
                        }),
                        None => None,
                    };
                });
            } else {
                params.push(quote!(#id: rquickjs::TypedArray<'js, #elem>));
                conversions.push(quote! {
                    let #holder = #id;
                    let #id = {
                        let slice = crate::op2_support::typed_array_slice::<#elem>(&#holder)
                            .ok_or_else(|| {
                                rquickjs::Exception::throw_type(
                                    &call_ctx,
                                    "detached or misaligned buffer",
                                )
                            })?;
                        #owned_slice
                    };
                });
            }
        }
        BufferSource::ArrayBuffer | BufferSource::Any => {
            let ctor = if matches!(buffer.source, BufferSource::ArrayBuffer) {
                quote!(crate::op2_support::byte_view_from_array_buffer(&call_ctx, #id)?)
            } else {
                quote!(crate::op2_support::byte_view_from_any(&call_ctx, #id)?)
            };
            params.push(quote!(#id: rquickjs::Value<'js>));
            if optional {
                conversions.push(quote! {
                    let #holder = if #id.is_null() || #id.is_undefined() {
                        None
                    } else {
                        Some(#ctor)
                    };
                    let #id = match &#holder {
                        Some(view) => Some({
                            let slice = view.as_bytes().ok_or_else(|| {
                                rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                            })?;
                            #owned_slice
                        }),
                        None => None,
                    };
                });
            } else {
                conversions.push(quote! {
                    let #holder = #ctor;
                    let #id = {
                        let slice = #holder.as_bytes().ok_or_else(|| {
                            rquickjs::Exception::throw_type(&call_ctx, "detached buffer")
                        })?;
                        #owned_slice
                    };
                });
            }
        }
    }
    args.push(quote!(#id));
}

fn sync_return_outcome(kind: ReturnKind, fallible: bool, call_expr: TokenStream) -> TokenStream {
    match kind {
        ReturnKind::Void => {
            if fallible {
                quote! {
                    {
                        let value = #call_expr;
                        value.map_err(|err| crate::throw_js_error(&call_ctx, &err))
                    }
                }
            } else {
                quote! {
                    {
                        let value = #call_expr;
                        Ok::<_, rquickjs::Error>(value)
                    }
                }
            }
        }
        ReturnKind::Number { bigint: false, .. } => {
            if fallible {
                quote! {
                    {
                        let value = #call_expr;
                        value.map_err(|err| crate::throw_js_error(&call_ctx, &err))
                    }
                }
            } else {
                quote! {
                    {
                        let value = #call_expr;
                        Ok::<_, rquickjs::Error>(value)
                    }
                }
            }
        }
        ReturnKind::Number {
            optional,
            bigint: true,
            unsigned,
            ..
        } => {
            let ctor = if unsigned {
                quote!(rquickjs::BigInt::from_u64(call_ctx.clone(), value as u64))
            } else {
                quote!(rquickjs::BigInt::from_i64(call_ctx.clone(), value as i64))
            };
            let convert = if optional {
                quote! {
                    match value {
                        Some(value) => #ctor.map(Some),
                        None => Ok(None),
                    }
                }
            } else {
                quote!(#ctor)
            };
            if fallible {
                quote! {
                    {
                        let value = #call_expr;
                        value
                            .map_err(|err| crate::throw_js_error(&call_ctx, &err))
                            .and_then(|value| #convert)
                    }
                }
            } else {
                quote! {
                    {
                        let value = #call_expr;
                        #convert
                    }
                }
            }
        }
        ReturnKind::String { optional, source } => {
            let convert = match (optional, source) {
                (false, Strings::String) => quote!(value),
                (false, Strings::RefStr) => quote!(value.to_owned()),
                (false, Strings::CowStr) => quote!(value.into_owned()),
                (true, Strings::String) => quote!(value),
                (true, Strings::RefStr) => quote!(value.map(|value| value.to_owned())),
                (true, Strings::CowStr) => quote!(value.map(|value| value.into_owned())),
                (_, Strings::CowByte) => unreachable!(),
            };
            if fallible {
                quote! {
                    {
                        let value = #call_expr;
                        value
                            .map_err(|err| crate::throw_js_error(&call_ctx, &err))
                            .map(|value| #convert)
                    }
                }
            } else {
                quote! {
                    {
                        let value = #call_expr;
                        Ok::<_, rquickjs::Error>(#convert)
                    }
                }
            }
        }
        ReturnKind::Buffer {
            optional,
            shape,
            element,
            source,
        } => {
            let elem = numeric_type_tokens(element);
            let into_vec = buffer_into_vec_tokens(shape, element, quote!(value));
            let ctor = if matches!(source, BufferSource::ArrayBuffer) {
                quote!(rquickjs::ArrayBuffer::new(
                    call_ctx.clone(),
                    #into_vec
                ))
            } else {
                quote!(rquickjs::TypedArray::<#elem>::new(
                    call_ctx.clone(),
                    #into_vec
                ))
            };
            let try_expr = if optional {
                quote! {
                    match value {
                        Some(value) => Ok::<_, rquickjs::Error>(Some(#ctor?)),
                        None => Ok(None),
                    }
                }
            } else {
                quote!(#ctor)
            };
            if fallible {
                quote! {
                    {
                        let value = #call_expr;
                        value
                            .map_err(|err| crate::throw_js_error(&call_ctx, &err))
                            .and_then(|value| #try_expr)
                    }
                }
            } else {
                quote! {
                    {
                        let value = #call_expr;
                        #try_expr
                    }
                }
            }
        }
    }
}

fn async_op_value(kind: ReturnKind, value: &Ident) -> TokenStream {
    match kind {
        ReturnKind::Void => quote!({
            let _ = #value;
            crate::OpValue::Void
        }),
        ReturnKind::Number {
            optional,
            bigint,
            unsigned,
            is_bool,
        } => {
            let convert = |value: TokenStream| {
                if bigint {
                    if unsigned {
                        quote!(crate::OpValue::BigIntUnsigned(#value as u64))
                    } else {
                        quote!(crate::OpValue::BigIntSigned(#value as i64))
                    }
                } else if is_bool {
                    quote!(crate::OpValue::Bool(#value))
                } else {
                    quote!(crate::OpValue::Number(#value as f64))
                }
            };
            if optional {
                let inner = convert(quote!(value));
                quote! {
                    match #value {
                        Some(value) => #inner,
                        None => crate::OpValue::Void,
                    }
                }
            } else {
                convert(quote!(#value))
            }
        }
        ReturnKind::String {
            optional: false,
            source: Strings::String,
        } => quote!(crate::OpValue::Text(#value)),
        ReturnKind::String {
            optional: false,
            source: Strings::RefStr,
        } => quote!(crate::OpValue::Text(#value.to_owned())),
        ReturnKind::String {
            optional: false,
            source: Strings::CowStr,
        } => quote!(crate::OpValue::Text(#value.into_owned())),
        ReturnKind::String {
            optional: true,
            source: Strings::String,
        } => quote! {
            match #value {
                Some(text) => crate::OpValue::Text(text),
                None => crate::OpValue::Void,
            }
        },
        ReturnKind::String {
            optional: true,
            source: Strings::RefStr,
        } => quote! {
            match #value {
                Some(text) => crate::OpValue::Text(text.to_owned()),
                None => crate::OpValue::Void,
            }
        },
        ReturnKind::String {
            optional: true,
            source: Strings::CowStr,
        } => quote! {
            match #value {
                Some(text) => crate::OpValue::Text(text.into_owned()),
                None => crate::OpValue::Void,
            }
        },
        ReturnKind::Buffer {
            optional,
            shape,
            element,
            source,
        } => {
            let convert = |value: TokenStream| {
                let into_vec = buffer_into_vec_tokens(shape, element, value);
                if matches!(source, BufferSource::ArrayBuffer) {
                    quote!(crate::OpValue::ArrayBuffer(#into_vec))
                } else {
                    quote!(crate::OpValue::typed_array(#into_vec))
                }
            };
            if optional {
                let inner = convert(quote!(value));
                quote! {
                    match #value {
                        Some(value) => #inner,
                        None => crate::OpValue::Void,
                    }
                }
            } else {
                convert(quote!(#value))
            }
        }
        ReturnKind::String {
            source: Strings::CowByte,
            ..
        } => unreachable!(),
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
            Arg::Ref(RefType::Mut, Special::OpState) => args.push(quote!(&mut *state.borrow_mut())),
            Arg::RcRefCell(Special::OpState) => args.push(quote!(state.clone())),
            Arg::Numeric(numeric, flag) => {
                validate_numeric(*numeric, *flag, span, "argument")?;
                if is_bigint_numeric(*numeric, *flag) {
                    let ty = numeric_type_tokens(*numeric);
                    params.push(quote!(#id: rquickjs::Value<'js>));
                    conversions.push(quote! {
                        let #id =
                            crate::op2_support::bigint_from_value::<#ty>(&call_ctx, #id)?;
                    });
                    args.push(quote!(#id));
                } else {
                    let ty = rust_arg_type(&body, index, span)?;
                    params.push(quote!(#id: #ty));
                    args.push(quote!(#id));
                }
            }
            Arg::OptionNumeric(numeric, flag) => {
                validate_option_numeric(*numeric, *flag, span, "argument")?;
                if is_bigint_numeric(*numeric, *flag) {
                    let ty = numeric_type_tokens(*numeric);
                    params.push(quote!(#id: rquickjs::Value<'js>));
                    conversions.push(quote! {
                        let #id =
                            crate::op2_support::bigint_option_from_value::<#ty>(&call_ctx, #id)?;
                    });
                    args.push(quote!(#id));
                } else {
                    let ty = rust_arg_type(&body, index, span)?;
                    params.push(quote!(#id: #ty));
                    args.push(quote!(#id));
                }
            }
            Arg::String(source) => {
                validate_string_kind(*source, span, "argument")?;
                params.push(quote!(#id: std::string::String));
                match source {
                    Strings::String => args.push(quote!(#id)),
                    Strings::RefStr => args.push(quote!(&#id)),
                    Strings::CowStr => args.push(quote!(
                        std::borrow::Cow::Borrowed(#id.as_str())
                    )),
                    Strings::CowByte => unreachable!(),
                }
            }
            Arg::OptionString(source) => {
                validate_string_kind(*source, span, "argument")?;
                params.push(quote!(#id: std::option::Option<std::string::String>));
                match source {
                    Strings::String => args.push(quote!(#id)),
                    Strings::RefStr => args.push(quote!(#id.as_deref())),
                    Strings::CowStr => args.push(quote!(
                        #id.map(|value| std::borrow::Cow::Owned(value))
                    )),
                    Strings::CowByte => unreachable!(),
                }
            }
            Arg::Buffer(buffer_type, mode, source) => {
                let buffer = validate_buffer(*buffer_type, *mode, *source, span, "argument")?;
                validate_buffer_arg(buffer, span, "argument")?;
                if matches!(buffer.shape, BufferShape::Slice(_)) {
                    push_slice_buffer_arg(
                        &mut params,
                        &mut conversions,
                        &mut args,
                        &id,
                        index,
                        buffer,
                        false,
                    );
                } else {
                    push_owned_buffer_arg(
                        &mut params,
                        &mut conversions,
                        &mut args,
                        &id,
                        index,
                        buffer,
                        false,
                    );
                }
            }
            Arg::OptionBuffer(buffer_type, mode, source) => {
                let buffer = validate_buffer(*buffer_type, *mode, *source, span, "argument")?;
                validate_buffer_arg(buffer, span, "argument")?;
                if matches!(buffer.shape, BufferShape::Slice(_)) {
                    push_slice_buffer_arg(
                        &mut params,
                        &mut conversions,
                        &mut args,
                        &id,
                        index,
                        buffer,
                        true,
                    );
                } else {
                    push_owned_buffer_arg(
                        &mut params,
                        &mut conversions,
                        &mut args,
                        &id,
                        index,
                        buffer,
                        true,
                    );
                }
            }
            _ => {
                return Err(unsupported(
                    span,
                    format!(
                        "argument: only &OpState/&mut OpState/Rc<RefCell<OpState>>, bool/numeric scalars (optionally Option), #[bigint] integers (optionally Option), String/&str/Cow<str> (optionally Option), and #[buffer]/#[arraybuffer]/#[anybuffer] values are supported (got {arg:?})"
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

    let call_expr = quote!(call(#(#args),*));
    let outcome = sync_return_outcome(return_kind, fallible, call_expr);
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
    let scheduling = async_scheduling(&config, name.span())?;
    let scheduling_tokens = match scheduling {
        AsyncScheduling::Eager => quote!(crate::OpScheduling::Eager),
        AsyncScheduling::Lazy => quote!(crate::OpScheduling::Lazy),
        AsyncScheduling::Deferred => quote!(crate::OpScheduling::Deferred),
    };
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
    let return_kind = classify_async_return(ret_arg, sig.ret_span)?;

    let mut params = Vec::new();
    let mut conversions = Vec::new();
    let mut call_args = Vec::new();
    for (index, (arg, _)) in sig.args.iter().enumerate() {
        let id = format_ident!("arg{index}");
        let span = sig
            .arg_spans
            .get(index)
            .copied()
            .unwrap_or_else(|| name.span());
        match arg {
            Arg::RcRefCell(Special::OpState) => {
                let owned = format_ident!("arg{index}_state");
                conversions.push(quote!(let #owned = state.clone();));
                call_args.push(quote!(#owned));
            }
            Arg::Numeric(numeric, flag) => {
                validate_numeric(*numeric, *flag, span, "argument")?;
                if is_bigint_numeric(*numeric, *flag) {
                    let ty = numeric_type_tokens(*numeric);
                    params.push(quote!(#id: rquickjs::Value<'js>));
                    conversions.push(quote! {
                        let #id =
                            crate::op2_support::bigint_from_value::<#ty>(&call_ctx, #id)?;
                    });
                    call_args.push(quote!(#id));
                } else {
                    let ty = rust_arg_type(&body, index, span)?;
                    params.push(quote!(#id: #ty));
                    call_args.push(quote!(#id));
                }
            }
            Arg::OptionNumeric(numeric, flag) => {
                validate_option_numeric(*numeric, *flag, span, "argument")?;
                if is_bigint_numeric(*numeric, *flag) {
                    let ty = numeric_type_tokens(*numeric);
                    params.push(quote!(#id: rquickjs::Value<'js>));
                    conversions.push(quote! {
                        let #id =
                            crate::op2_support::bigint_option_from_value::<#ty>(&call_ctx, #id)?;
                    });
                    call_args.push(quote!(#id));
                } else {
                    let ty = rust_arg_type(&body, index, span)?;
                    params.push(quote!(#id: #ty));
                    call_args.push(quote!(#id));
                }
            }
            Arg::String(source) => {
                validate_string_kind(*source, span, "argument")?;
                params.push(quote!(#id: rquickjs::Value<'js>));
                conversions.push(quote! {
                    let #id = #id
                        .as_string()
                        .ok_or_else(|| {
                            rquickjs::Exception::throw_type(&call_ctx, "expected string")
                        })?
                        .to_string()?;
                });
                match source {
                    Strings::String => call_args.push(quote!(#id)),
                    Strings::RefStr => call_args.push(quote!(&#id)),
                    Strings::CowStr => call_args.push(quote!(
                        std::borrow::Cow::Owned(#id)
                    )),
                    Strings::CowByte => unreachable!(),
                }
            }
            Arg::OptionString(source) => {
                validate_string_kind(*source, span, "argument")?;
                params.push(quote!(#id: rquickjs::Value<'js>));
                conversions.push(quote! {
                    let #id = if #id.is_null() || #id.is_undefined() {
                        None
                    } else {
                        Some(
                            #id.as_string()
                                .ok_or_else(|| {
                                    rquickjs::Exception::throw_type(
                                        &call_ctx,
                                        "expected string",
                                    )
                                })?
                                .to_string()?,
                        )
                    };
                });
                match source {
                    Strings::String => call_args.push(quote!(#id)),
                    Strings::RefStr => call_args.push(quote!(#id.as_deref())),
                    Strings::CowStr => call_args.push(quote!(
                        #id.map(|value| std::borrow::Cow::Owned(value))
                    )),
                    Strings::CowByte => unreachable!(),
                }
            }
            Arg::Buffer(buffer_type, mode, source) => {
                let buffer = validate_buffer(*buffer_type, *mode, *source, span, "async argument")?;
                validate_buffer_arg(buffer, span, "async argument")?;
                if matches!(buffer.shape, BufferShape::Slice(_)) {
                    return Err(unsupported(
                        span,
                        "async argument: borrowed #[buffer] slices are not supported; use #[buffer(copy)] owned values",
                    ));
                }
                push_owned_buffer_arg(
                    &mut params,
                    &mut conversions,
                    &mut call_args,
                    &id,
                    index,
                    buffer,
                    false,
                );
            }
            Arg::OptionBuffer(buffer_type, mode, source) => {
                let buffer = validate_buffer(*buffer_type, *mode, *source, span, "async argument")?;
                validate_buffer_arg(buffer, span, "async argument")?;
                if matches!(buffer.shape, BufferShape::Slice(_)) {
                    return Err(unsupported(
                        span,
                        "async argument: borrowed #[buffer] slices are not supported; use #[buffer(copy)] owned values",
                    ));
                }
                push_owned_buffer_arg(
                    &mut params,
                    &mut conversions,
                    &mut call_args,
                    &id,
                    index,
                    buffer,
                    true,
                );
            }
            _ => {
                return Err(unsupported(
                    span,
                    format!(
                        "async argument: only Rc<RefCell<OpState>>, bool/numeric scalars (optionally Option), #[bigint] integers (optionally Option), String/&str/Cow<str> (optionally Option), and copied #[buffer] values are supported (got {arg:?})"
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

    let call_expr = quote!(call(#(#call_args),*));
    let op_value_ident = format_ident!("__op_value");
    let map_value = async_op_value(return_kind, &op_value_ident);
    let future = if fallible {
        quote! {
            let future = async move {
                let #op_value_ident = #call_expr.await;
                #op_value_ident.map(|#op_value_ident| #map_value)
            };
        }
    } else {
        quote! {
            let future = async move {
                let #op_value_ident = #call_expr.await;
                #map_value
            };
        }
    };
    let submit = if fallible {
        quote! {
            match crate::submit_op(&state, #scheduling_tokens, op_id, promise_id, future) {
                Some(result) => crate::resolve_immediate_result(&call_ctx, result),
                None => Ok(rquickjs::Value::new_undefined(call_ctx.clone())),
            }
        }
    } else {
        quote! {
            match crate::submit_op_infallible(&state, #scheduling_tokens, op_id, promise_id, future) {
                Some(result) => crate::resolve_immediate_result(&call_ctx, result),
                None => Ok(rquickjs::Value::new_undefined(call_ctx.clone())),
            }
        }
    };
    let arity = params.len() + 1;
    let name_str = name.to_string();
    Ok(quote! {
        const fn #name() -> crate::OpDecl {
            #body
            fn install<'js>(ctx: rquickjs::Ctx<'js>, state: crate::SharedState, op_id: crate::OpId)
                -> rquickjs::Result<rquickjs::Function<'js>>
            {
                rquickjs::Function::new(
                    ctx,
                    move |call_ctx: rquickjs::Ctx<'js>, promise_id: i32, #(#params),*| -> rquickjs::Result<rquickjs::Value<'js>> {
                        #(#conversions)*
                        #future
                        #submit
                    },
                )?.with_length(#arity)
            }
            crate::OpDecl { name: #name_str, is_async: true, install }
        }
    })
}
