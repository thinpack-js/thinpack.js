//! Backend-neutral `#[op2]` parser and signature metadata.

use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;
use syn::parse::{Parse, ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, FnArg, GenericArgument, ItemFn, Meta, PathArguments, PathSegment, ReturnType,
    Token, Type, Visibility,
};

/// Async scheduling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AsyncKind {
    Eager,
    Lazy,
}

/// Backend-neutral `#[op2(...)]` flags.
#[derive(Debug, Clone, Default)]
pub(crate) struct ParsedAttributes {
    pub(crate) fast: bool,
    pub(crate) nofast: bool,
    pub(crate) reentrant: bool,
    pub(crate) async_mode: Option<AsyncKind>,
    nofast_span: Option<Span>,
    reentrant_span: Option<Span>,
    async_span: Option<Span>,
}

struct Flag {
    kind: FlagKind,
    span: Span,
}

enum FlagKind {
    Fast,
    NoFast,
    Reentrant,
    Async(AsyncKind),
}

impl Parse for Flag {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let ident = if input.peek(Token![async]) {
            let token = input.parse::<Token![async]>()?;
            Ident::new("async", token.span)
        } else {
            input.parse::<Ident>()?
        };
        let span = ident.span();
        let kind = match ident.to_string().as_str() {
            "fast" => {
                if input.peek(syn::token::Paren) {
                    return Err(input.error("`fast` does not take arguments"));
                }
                FlagKind::Fast
            }
            "nofast" => FlagKind::NoFast,
            "reentrant" => FlagKind::Reentrant,
            "async" => FlagKind::Async(parse_async_modifier(input)?),
            other => {
                return Err(Error::new(
                    span,
                    format!("unsupported `#[op2]` attribute `{other}`"),
                ));
            }
        };
        Ok(Self { kind, span })
    }
}

fn parse_async_modifier(input: ParseStream<'_>) -> syn::Result<AsyncKind> {
    if input.peek(Token![=]) {
        return Err(input.error("expected `async` or `async(lazy)`"));
    }
    if !input.peek(syn::token::Paren) {
        return Ok(AsyncKind::Eager);
    }
    let content;
    syn::parenthesized!(content in input);
    let modifier: Ident = content.parse()?;
    if !content.is_empty() {
        return Err(content.error("unexpected tokens after async modifier"));
    }
    match modifier.to_string().as_str() {
        "lazy" => Ok(AsyncKind::Lazy),
        _ => Err(Error::new(
            modifier.span(),
            "expected `async` or `async(lazy)`",
        )),
    }
}

/// Parses `#[op2(...)]` tokens.
pub(crate) fn parse_attributes(tokens: TokenStream) -> syn::Result<ParsedAttributes> {
    let flags = Punctuated::<Flag, Token![,]>::parse_terminated.parse2(tokens)?;
    let mut attributes = ParsedAttributes::default();
    let mut seen_async = false;
    for flag in flags {
        let span = flag.span;
        match flag.kind {
            FlagKind::Fast => {
                if attributes.fast {
                    return Err(Error::new(span, "duplicate `fast`"));
                }
                attributes.fast = true;
            }
            FlagKind::NoFast => {
                if attributes.nofast {
                    return Err(Error::new(span, "duplicate `nofast`"));
                }
                attributes.nofast = true;
                attributes.nofast_span = Some(span);
            }
            FlagKind::Reentrant => {
                if attributes.reentrant {
                    return Err(Error::new(span, "duplicate `reentrant`"));
                }
                attributes.reentrant = true;
                attributes.reentrant_span = Some(span);
            }
            FlagKind::Async(mode) => {
                if seen_async {
                    return Err(Error::new(span, "duplicate `async` attribute"));
                }
                seen_async = true;
                attributes.async_mode = Some(mode);
                attributes.async_span = Some(span);
            }
        }
    }
    if attributes.fast && attributes.nofast {
        return Err(Error::new(
            attributes.nofast_span.unwrap_or_else(Span::call_site),
            "`fast` and `nofast` cannot be combined",
        ));
    }
    if attributes.fast && attributes.reentrant {
        return Err(Error::new(
            attributes.reentrant_span.unwrap_or_else(Span::call_site),
            "`reentrant` cannot be combined with `fast`",
        ));
    }
    Ok(attributes)
}

/// Parsed signature attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueAttrKind {
    String,
    Smi,
    Number,
    BigInt,
    Buffer { copy: bool },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ValueAttr {
    kind: ValueAttrKind,
    span: Span,
}

impl ValueAttr {
    const fn name(self) -> &'static str {
        match self.kind {
            ValueAttrKind::String => "string",
            ValueAttrKind::Smi => "smi",
            ValueAttrKind::Number => "number",
            ValueAttrKind::BigInt => "bigint",
            ValueAttrKind::Buffer { .. } => "buffer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IntegerKind {
    I8,
    I16,
    I32,
    I64,
    Isize,
    U8,
    U16,
    U32,
    U64,
    Usize,
}

impl IntegerKind {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "i8" => Self::I8,
            "i16" => Self::I16,
            "i32" => Self::I32,
            "i64" => Self::I64,
            "isize" => Self::Isize,
            "u8" => Self::U8,
            "u16" => Self::U16,
            "u32" => Self::U32,
            "u64" => Self::U64,
            "usize" => Self::Usize,
            _ => return None,
        })
    }

    const fn is_wide(self) -> bool {
        matches!(self, Self::I64 | Self::U64 | Self::Isize | Self::Usize)
    }

    pub(crate) const fn rust_name(self) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::Isize => "isize",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::U64 => "u64",
            Self::Usize => "usize",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FloatKind {
    F32,
    F64,
}

impl FloatKind {
    pub(crate) const fn rust_name(self) -> &'static str {
        match self {
            Self::F32 => "f32",
            Self::F64 => "f64",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StringForm {
    Owned,
    Ref,
    Cow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BufferShape {
    Slice,
    Vec,
    Box,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueKind {
    Bool,
    Integer { kind: IntegerKind, bigint: bool },
    Float { kind: FloatKind },
    String { form: StringForm },
    Buffer { shape: BufferShape },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ParsedValue {
    pub(crate) kind: ValueKind,
    pub(crate) optional: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct StateInput {
    pub(crate) mutable: bool,
}

#[derive(Debug, Clone)]
pub(crate) enum OpInput {
    Value(ParsedValue),
    State(StateInput),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ReturnValue {
    pub(crate) bigint: bool,
    pub(crate) optional: bool,
    pub(crate) fallible: bool,
}

/// Backend-neutral op signature metadata.
#[derive(Debug, Clone)]
pub(crate) struct OpSignature {
    pub(crate) name: Ident,
    pub(crate) name_str: String,
    pub(crate) visibility: Visibility,
    pub(crate) inputs: Vec<OpInput>,
    pub(crate) return_value: ReturnValue,
    pub(crate) async_kind: Option<AsyncKind>,
    pub(crate) passthrough_attrs: Vec<Attribute>,
}

/// Parsed metadata and the cleaned original function item.
#[derive(Debug)]
pub(crate) struct ParsedOp {
    pub(crate) attributes: ParsedAttributes,
    pub(crate) signature: OpSignature,
    pub(crate) function: ItemFn,
}

#[derive(Clone, Copy)]
enum Position {
    Argument,
    Return,
}

impl Position {
    const fn role(self) -> &'static str {
        match self {
            Self::Argument => "argument",
            Self::Return => "return value",
        }
    }
}

/// Parses attributes and a function item into backend-neutral op metadata.
pub(crate) fn parse_op(attr: TokenStream, item: TokenStream) -> syn::Result<ParsedOp> {
    let mut attributes = parse_attributes(attr)?;
    let mut func: ItemFn = syn::parse2(item)
        .map_err(|error| Error::new(error.span(), "`#[op2]` requires a free function"))?;
    validate_qualifiers(&func)?;
    let (return_attr, passthrough_attrs) = parse_item_attrs(&func.attrs)?;
    let is_async_fn = func.sig.asyncness.is_some();
    let inputs = parse_inputs(&func, is_async_fn)?;
    let return_value = parse_output(&func, return_attr.as_ref())?;
    if is_async_fn {
        attributes.async_mode = Some(attributes.async_mode.unwrap_or(AsyncKind::Eager));
    } else if let Some(span) = attributes.async_span {
        return Err(Error::new(span, "`async` requires an `async fn`"));
    }
    if attributes.reentrant && is_async_fn {
        return Err(Error::new(
            attributes.reentrant_span.unwrap_or_else(Span::call_site),
            "`reentrant` is only valid for synchronous ops",
        ));
    }
    let async_kind = attributes.async_mode;
    let name = func.sig.ident.clone();
    let name_str = name.to_string();
    let visibility = func.vis.clone();
    clear_attrs(&mut func);
    Ok(ParsedOp {
        attributes,
        signature: OpSignature {
            name,
            name_str,
            visibility,
            inputs,
            return_value,
            async_kind,
            passthrough_attrs,
        },
        function: func,
    })
}

fn validate_qualifiers(func: &ItemFn) -> syn::Result<()> {
    if let Some(token) = &func.sig.constness {
        return Err(Error::new(token.span, "`const fn` ops are not supported"));
    }
    if let Some(token) = &func.sig.unsafety {
        return Err(Error::new(token.span, "`unsafe fn` ops are not supported"));
    }
    if let Some(abi) = &func.sig.abi {
        return Err(Error::new(
            abi.span(),
            "extern op functions are not supported",
        ));
    }
    if !func.sig.generics.params.is_empty()
        || func
            .sig
            .generics
            .where_clause
            .as_ref()
            .is_some_and(|clause| !clause.predicates.is_empty())
    {
        return Err(Error::new(
            func.sig.generics.span(),
            "generic op functions are not supported",
        ));
    }
    if let Some(variadic) = &func.sig.variadic {
        return Err(Error::new(
            variadic.span(),
            "variadic ops are not supported",
        ));
    }
    Ok(())
}

fn parse_inputs(func: &ItemFn, is_async_fn: bool) -> syn::Result<Vec<OpInput>> {
    let mut inputs = Vec::with_capacity(func.sig.inputs.len());
    let mut has_state = false;
    for argument in &func.sig.inputs {
        let FnArg::Typed(typed) = argument else {
            return Err(Error::new(
                argument.span(),
                "op methods and receivers are not supported",
            ));
        };
        let attr = parse_arg_attrs(&typed.attrs)?;
        if let Some(state) = parse_state_arg(&typed.ty, attr.as_ref())? {
            if has_state {
                return Err(Error::new(
                    typed.ty.span(),
                    "an op may take at most one `OpState` argument",
                ));
            }
            if is_async_fn {
                return Err(Error::new(
                    typed.ty.span(),
                    "`async fn` ops cannot take `OpState` because engine futures are `'static`",
                ));
            }
            has_state = true;
            inputs.push(OpInput::State(state));
        } else {
            inputs.push(OpInput::Value(classify_value_type(
                &typed.ty,
                attr.as_ref(),
                Position::Argument,
            )?));
        }
    }
    Ok(inputs)
}

fn parse_output(func: &ItemFn, return_attr: Option<&ValueAttr>) -> syn::Result<ReturnValue> {
    let output = match &func.sig.output {
        ReturnType::Default => None,
        ReturnType::Type(_, ty) => Some(ty.as_ref()),
    };
    if let Some(ty) = output
        && matches!(ty, Type::ImplTrait(_))
    {
        return Err(Error::new(
            ty.span(),
            if func.sig.asyncness.is_some() {
                "`async fn` returns its output directly, not `impl Trait`"
            } else {
                "`impl Trait`/Future returns are not supported; use `async fn`"
            },
        ));
    }
    let Some(mut current) = output.cloned() else {
        if let Some(attr) = return_attr {
            return Err(Error::new(
                attr.span,
                format!("`#[{}]` is invalid on a unit return", attr.name()),
            ));
        }
        return Ok(ReturnValue {
            bigint: false,
            optional: false,
            fallible: false,
        });
    };
    let mut fallible = false;
    if let Some(ok) = result_ok_type(&current)? {
        fallible = true;
        if result_ok_type(&ok)?.is_some() {
            return Err(Error::new(
                ok.span(),
                "nested `Result` returns are not supported",
            ));
        }
        current = ok;
    }
    let mut optional = false;
    if let Some(inner) = option_inner(&current)? {
        if result_ok_type(&inner)?.is_some() {
            return Err(Error::new(
                inner.span(),
                "use `Result<Option<T>, E>` instead of `Option<Result<T, E>>`",
            ));
        }
        if option_inner(&inner)?.is_some() {
            return Err(Error::new(inner.span(), "nested `Option` is not supported"));
        }
        optional = true;
        current = inner;
    }
    while let Type::Paren(paren) = current {
        current = *paren.elem;
    }
    if is_unit_type(&current) {
        if optional {
            return Err(Error::new(current.span(), "`Option<()>` is not supported"));
        }
        if let Some(attr) = return_attr {
            return Err(Error::new(
                attr.span,
                format!("`#[{}]` is invalid on a unit return", attr.name()),
            ));
        }
        return Ok(ReturnValue {
            bigint: false,
            optional: false,
            fallible,
        });
    }
    let parsed = classify_base_value_type(&current, return_attr, Position::Return)?;
    Ok(ReturnValue {
        bigint: matches!(parsed.kind, ValueKind::Integer { bigint: true, .. }),
        optional,
        fallible,
    })
}

fn clear_attrs(func: &mut ItemFn) {
    func.vis = Visibility::Inherited;
    func.attrs.clear();
    for argument in &mut func.sig.inputs {
        match argument {
            FnArg::Typed(typed) => typed.attrs.clear(),
            FnArg::Receiver(receiver) => receiver.attrs.clear(),
        }
    }
}

fn parse_item_attrs(attrs: &[Attribute]) -> syn::Result<(Option<ValueAttr>, Vec<Attribute>)> {
    const PASSTHROUGH: &[&str] = &[
        "cfg",
        "cfg_attr",
        "allow",
        "expect",
        "warn",
        "deny",
        "forbid",
        "doc",
        "inline",
        "must_use",
        "cold",
        "track_caller",
        "deprecated",
    ];
    let mut return_attr: Option<ValueAttr> = None;
    let mut passthrough = Vec::new();
    for attr in attrs {
        if let Some(value) = parse_signature_attr(attr)? {
            if let Some(previous) = return_attr {
                return Err(Error::new(
                    value.span,
                    format!(
                        "conflicting return attributes `#[{}]` and `#[{}]`",
                        previous.name(),
                        value.name()
                    ),
                ));
            }
            return_attr = Some(value);
            continue;
        }
        let name = attr
            .path()
            .segments
            .last()
            .map(|segment| segment.ident.to_string());
        if attr.path().get_ident().is_some()
            && name
                .as_deref()
                .is_some_and(|name| PASSTHROUGH.contains(&name))
        {
            passthrough.push(attr.clone());
            continue;
        }
        if name.as_deref().is_some_and(|name| name == "rustfmt") {
            passthrough.push(attr.clone());
            continue;
        }
        return Err(unsupported_attr(attr, "function"));
    }
    Ok((return_attr, passthrough))
}

fn parse_arg_attrs(attrs: &[Attribute]) -> syn::Result<Option<ValueAttr>> {
    let mut value_attr: Option<ValueAttr> = None;
    for attr in attrs {
        if let Some(value) = parse_signature_attr(attr)? {
            if let Some(previous) = value_attr {
                return Err(Error::new(
                    value.span,
                    format!(
                        "conflicting argument attributes `#[{}]` and `#[{}]`",
                        previous.name(),
                        value.name()
                    ),
                ));
            }
            value_attr = Some(value);
            continue;
        }
        if let Some(ident) = attr.path().get_ident()
            && matches!(
                ident.to_string().as_str(),
                "allow" | "expect" | "warn" | "deny" | "forbid" | "doc"
            )
        {
            continue;
        }
        return Err(unsupported_attr(attr, "argument"));
    }
    Ok(value_attr)
}

fn unsupported_attr(attr: &Attribute, position: &str) -> Error {
    let name = attr.path().segments.last().map_or_else(
        || "attribute".to_owned(),
        |segment| segment.ident.to_string(),
    );
    let message = match name.as_str() {
        "serde" => "`serde` object conversions are not supported".to_owned(),
        "arraybuffer" => "`arraybuffer` is not supported; use `#[buffer]`".to_owned(),
        "op2" => "duplicate `#[op2]` attribute".to_owned(),
        _ => format!("unsupported attribute `#[{name}]` on op {position}"),
    };
    Error::new(attr.span(), message)
}

fn parse_signature_attr(attr: &Attribute) -> syn::Result<Option<ValueAttr>> {
    let Some(ident) = attr.path().get_ident() else {
        return Ok(None);
    };
    let name = ident.to_string();
    let span = attr.path().span();
    let kind = match name.as_str() {
        "string" => {
            if !matches!(attr.meta, Meta::Path(_)) {
                return Err(Error::new(attr.span(), "expected `#[string]`"));
            }
            ValueAttrKind::String
        }
        "smi" | "number" | "bigint" => {
            if !matches!(attr.meta, Meta::Path(_)) {
                return Err(Error::new(
                    attr.span(),
                    format!("`#[{name}]` does not take arguments"),
                ));
            }
            match name.as_str() {
                "smi" => ValueAttrKind::Smi,
                "number" => ValueAttrKind::Number,
                _ => ValueAttrKind::BigInt,
            }
        }
        "buffer" => ValueAttrKind::Buffer {
            copy: parse_buffer_modifier(attr)?,
        },
        "arraybuffer" => {
            return Err(Error::new(
                attr.span(),
                "`#[arraybuffer]` is not supported; use `#[buffer]`",
            ));
        }
        _ => return Ok(None),
    };
    Ok(Some(ValueAttr { kind, span }))
}

fn parse_buffer_modifier(attr: &Attribute) -> syn::Result<bool> {
    match &attr.meta {
        Meta::Path(_) => Ok(false),
        Meta::List(list) => {
            let modifiers = Punctuated::<Ident, Token![,]>::parse_terminated
                .parse2(list.tokens.clone())
                .map_err(|_| Error::new(list.span(), "expected `#[buffer(copy)]`"))?;
            if modifiers.len() == 1 && modifiers[0] == "copy" {
                Ok(true)
            } else {
                Err(Error::new(list.span(), "expected `#[buffer(copy)]`"))
            }
        }
        Meta::NameValue(_) => Err(Error::new(attr.span(), "expected `#[buffer]`")),
    }
}

fn parse_state_arg(ty: &Type, attr: Option<&ValueAttr>) -> syn::Result<Option<StateInput>> {
    if let Type::Reference(reference) = ty
        && let Some(segment) = last_segment(&reference.elem)
        && segment.ident == "OpState"
        && matches!(segment.arguments, PathArguments::None)
    {
        if let Some(attr) = attr {
            return Err(Error::new(
                attr.span,
                "`OpState` arguments do not take op attributes",
            ));
        }
        return Ok(Some(StateInput {
            mutable: reference.mutability.is_some(),
        }));
    }
    if ty.to_token_stream().to_string().contains("OpState") {
        return Err(Error::new(
            ty.span(),
            "unsupported `OpState` shape; use `&OpState` or `&mut OpState`",
        ));
    }
    Ok(None)
}

fn last_segment(ty: &Type) -> Option<&PathSegment> {
    match ty {
        Type::Path(path) if path.qself.is_none() => path.path.segments.last(),
        _ => None,
    }
}

fn option_inner(ty: &Type) -> syn::Result<Option<Type>> {
    let Some(segment) = last_segment(ty) else {
        return Ok(None);
    };
    if segment.ident != "Option" {
        return Ok(None);
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(Error::new(ty.span(), "`Option` requires a type argument"));
    };
    match args.args.first() {
        Some(GenericArgument::Type(inner)) if args.args.len() == 1 => Ok(Some(inner.clone())),
        _ => Err(Error::new(ty.span(), "`Option` requires one type argument")),
    }
}

fn result_ok_type(ty: &Type) -> syn::Result<Option<Type>> {
    let Some(segment) = last_segment(ty) else {
        return Ok(None);
    };
    if segment.ident != "Result" {
        return Ok(None);
    }
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(Error::new(
            ty.span(),
            "`Result` requires two type arguments",
        ));
    };
    match args.args.first() {
        Some(GenericArgument::Type(ok)) if args.args.len() == 2 => Ok(Some(ok.clone())),
        _ => Err(Error::new(
            ty.span(),
            "`Result` requires two type arguments",
        )),
    }
}

fn is_unit_type(ty: &Type) -> bool {
    match ty {
        Type::Tuple(tuple) => tuple.elems.is_empty(),
        Type::Paren(paren) => is_unit_type(&paren.elem),
        _ => false,
    }
}

fn classify_value_type(
    ty: &Type,
    attr: Option<&ValueAttr>,
    position: Position,
) -> syn::Result<ParsedValue> {
    if result_ok_type(ty)?.is_some() {
        return Err(Error::new(
            ty.span(),
            "`Result` is only supported as the op return type",
        ));
    }
    if let Some(inner) = option_inner(ty)? {
        if option_inner(&inner)?.is_some() {
            return Err(Error::new(inner.span(), "nested `Option` is not supported"));
        }
        let mut parsed = classify_value_type(&inner, attr, position)?;
        parsed.optional = true;
        return Ok(parsed);
    }
    classify_base_value_type(ty, attr, position)
}

fn classify_base_value_type(
    ty: &Type,
    attr: Option<&ValueAttr>,
    position: Position,
) -> syn::Result<ParsedValue> {
    let ty = match ty {
        Type::Paren(paren) => return classify_base_value_type(&paren.elem, attr, position),
        other => other,
    };
    let span = ty.span();
    if mentions_v8(ty) {
        return Err(Error::new(span, "V8 handle types are not supported"));
    }
    if is_unit_type(ty) {
        return Err(Error::new(
            span,
            format!("unit `()` is not a valid op {}", position.role()),
        ));
    }
    if let Type::Reference(reference) = ty {
        return classify_reference(reference, attr, position, span);
    }
    let Some(segment) = last_segment(ty) else {
        return Err(unsupported_type(ty, position));
    };
    let name = segment.ident.to_string();
    if let Some(parsed) = classify_scalar(&name, attr, span)? {
        return Ok(parsed);
    }
    match name.as_str() {
        "bool" => {
            if let Some(attr) = attr {
                return Err(invalid_attr(*attr, "bool"));
            }
            Ok(ParsedValue {
                kind: ValueKind::Bool,
                optional: false,
            })
        }
        "String" => {
            require_string_attr(attr, span, position)?;
            Ok(ParsedValue {
                kind: ValueKind::String {
                    form: StringForm::Owned,
                },
                optional: false,
            })
        }
        "Cow" => {
            validate_cow(ty, segment)?;
            require_string_attr(attr, span, position)?;
            Ok(ParsedValue {
                kind: ValueKind::String {
                    form: StringForm::Cow,
                },
                optional: false,
            })
        }
        "Vec" => {
            let inner = single_type_arg(ty, segment)?;
            if !is_u8(inner) {
                return Err(Error::new(
                    inner.span(),
                    "only `Vec<u8>` buffers are supported",
                ));
            }
            validate_buffer_attr(attr, BufferShape::Vec, position, span)?;
            Ok(ParsedValue {
                kind: ValueKind::Buffer {
                    shape: BufferShape::Vec,
                },
                optional: false,
            })
        }
        "Box" => {
            let inner = single_type_arg(ty, segment)?;
            let Type::Slice(slice) = inner else {
                return Err(Error::new(
                    inner.span(),
                    "only `Box<[u8]>` buffers are supported",
                ));
            };
            if !is_u8(&slice.elem) {
                return Err(Error::new(
                    slice.elem.span(),
                    "only `Box<[u8]>` buffers are supported",
                ));
            }
            validate_buffer_attr(attr, BufferShape::Box, position, span)?;
            Ok(ParsedValue {
                kind: ValueKind::Buffer {
                    shape: BufferShape::Box,
                },
                optional: false,
            })
        }
        _ => Err(unsupported_named_type(ty, &name, span, position)),
    }
}

fn classify_scalar(
    name: &str,
    attr: Option<&ValueAttr>,
    span: Span,
) -> syn::Result<Option<ParsedValue>> {
    if let Some(kind) = IntegerKind::from_name(name) {
        let bigint = match attr.map(|value| value.kind) {
            None | Some(ValueAttrKind::Smi | ValueAttrKind::Number) => false,
            Some(ValueAttrKind::BigInt) => {
                if !kind.is_wide() {
                    return Err(Error::new(
                        attr.map_or(span, |value| value.span),
                        "`#[bigint]` requires `i64`, `u64`, `isize`, or `usize`",
                    ));
                }
                true
            }
            Some(_) => return Err(invalid_attr(*attr.unwrap(), kind.rust_name())),
        };
        return Ok(Some(ParsedValue {
            kind: ValueKind::Integer { kind, bigint },
            optional: false,
        }));
    }
    let Some(kind) = (match name {
        "f32" => Some(FloatKind::F32),
        "f64" => Some(FloatKind::F64),
        _ => None,
    }) else {
        return Ok(None);
    };
    match attr.map(|value| value.kind) {
        None | Some(ValueAttrKind::Number) => {}
        Some(ValueAttrKind::Smi | ValueAttrKind::BigInt) => {
            return Err(Error::new(
                attr.map_or(span, |value| value.span),
                "annotation requires an integer type",
            ));
        }
        Some(_) => return Err(invalid_attr(*attr.unwrap(), kind.rust_name())),
    }
    Ok(Some(ParsedValue {
        kind: ValueKind::Float { kind },
        optional: false,
    }))
}

fn classify_reference(
    reference: &syn::TypeReference,
    attr: Option<&ValueAttr>,
    position: Position,
    span: Span,
) -> syn::Result<ParsedValue> {
    let elem = &*reference.elem;
    if let Type::Slice(slice) = elem {
        if reference.mutability.is_some() {
            return Err(Error::new(span, "mutable buffers are not supported"));
        }
        if !is_u8(&slice.elem) {
            return Err(Error::new(
                slice.elem.span(),
                "only `&[u8]` buffers are supported",
            ));
        }
        validate_buffer_attr(attr, BufferShape::Slice, position, span)?;
        return Ok(ParsedValue {
            kind: ValueKind::Buffer {
                shape: BufferShape::Slice,
            },
            optional: false,
        });
    }
    if last_segment(elem).is_some_and(|segment| segment.ident == "str") {
        if reference.mutability.is_some() {
            return Err(Error::new(
                span,
                "mutable string references are not supported",
            ));
        }
        require_string_attr(attr, span, position)?;
        return Ok(ParsedValue {
            kind: ValueKind::String {
                form: StringForm::Ref,
            },
            optional: false,
        });
    }
    Err(unsupported_type(
        &Type::Reference(reference.clone()),
        position,
    ))
}

fn require_string_attr(
    attr: Option<&ValueAttr>,
    span: Span,
    position: Position,
) -> syn::Result<()> {
    match attr {
        Some(ValueAttr {
            kind: ValueAttrKind::String,
            ..
        }) => Ok(()),
        Some(value) => Err(invalid_attr(*value, "string")),
        None => Err(Error::new(
            span,
            format!("string op {} requires `#[string]`", position.role()),
        )),
    }
}

fn validate_cow(ty: &Type, segment: &PathSegment) -> syn::Result<()> {
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(Error::new(ty.span(), "expected `Cow<'_, str>`"));
    };
    let types: Vec<&Type> = args
        .args
        .iter()
        .filter_map(|argument| match argument {
            GenericArgument::Type(inner) => Some(inner),
            _ => None,
        })
        .collect();
    let lifetimes = args
        .args
        .iter()
        .filter(|argument| matches!(argument, GenericArgument::Lifetime(_)))
        .count();
    if types.len() != 1
        || lifetimes + types.len() != args.args.len()
        || last_segment(types[0]).is_none_or(|segment| segment.ident != "str")
    {
        return Err(Error::new(ty.span(), "expected `Cow<'_, str>`"));
    }
    Ok(())
}

fn single_type_arg<'a>(ty: &Type, segment: &'a PathSegment) -> syn::Result<&'a Type> {
    let PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Err(Error::new(ty.span(), "expected one type argument"));
    };
    match (args.args.len(), args.args.first()) {
        (1, Some(GenericArgument::Type(inner))) => Ok(inner),
        _ => Err(Error::new(ty.span(), "expected one type argument")),
    }
}

fn validate_buffer_attr(
    attr: Option<&ValueAttr>,
    shape: BufferShape,
    position: Position,
    span: Span,
) -> syn::Result<()> {
    let Some(value) = attr else {
        return Err(Error::new(
            span,
            "buffer types require `#[buffer]` (with `(copy)` for owned arguments)",
        ));
    };
    let ValueAttrKind::Buffer { copy } = value.kind else {
        return Err(invalid_attr(*value, "buffer"));
    };
    match shape {
        BufferShape::Slice => {
            if matches!(position, Position::Return) {
                return Err(Error::new(
                    span,
                    "borrowed buffer returns are not supported",
                ));
            }
            if copy {
                return Err(Error::new(
                    value.span,
                    "`#[buffer(copy)]` cannot be used on a borrowed slice",
                ));
            }
        }
        BufferShape::Vec | BufferShape::Box => {
            if matches!(position, Position::Argument) && !copy {
                return Err(Error::new(
                    value.span,
                    "owned buffer arguments require `#[buffer(copy)]`",
                ));
            }
            if matches!(position, Position::Return) && copy {
                return Err(Error::new(
                    value.span,
                    "return buffers take `#[buffer]` without `(copy)`",
                ));
            }
        }
    }
    Ok(())
}

fn is_u8(ty: &Type) -> bool {
    last_segment(ty).is_some_and(|segment| {
        segment.ident == "u8" && matches!(segment.arguments, PathArguments::None)
    })
}

fn mentions_v8(ty: &Type) -> bool {
    ty.to_token_stream()
        .to_string()
        .split_whitespace()
        .collect::<String>()
        .contains("v8::")
}

fn invalid_attr(attr: ValueAttr, type_name: &str) -> Error {
    Error::new(
        attr.span,
        format!("`#[{}]` is not valid on `{type_name}`", attr.name()),
    )
}

fn unsupported_named_type(ty: &Type, name: &str, span: Span, position: Position) -> Error {
    let message = match name {
        "ArrayBuffer" | "SharedArrayBuffer" => {
            "shared/raw ArrayBuffer types are not supported; use `#[buffer]`"
        }
        "JsBuffer" | "ToJsBuffer" | "V8Slice" | "Bytes" | "BytesMut" => {
            "`deno_core`/V8 buffer wrapper types are not supported; use `#[buffer]`"
        }
        "Object" | "Array" | "Function" | "Symbol" | "Promise" | "Value" | "Local" | "Global"
        | "Map" | "Set" | "Date" | "RegExp" => {
            "JavaScript object, array, function, symbol, and promise types are not supported"
        }
        _ => return unsupported_type(ty, position),
    };
    Error::new(span, message)
}

fn unsupported_type(ty: &Type, position: Position) -> Error {
    Error::new(
        ty.span(),
        format!(
            "unsupported op {} type `{}`; use scalars, `#[string]` strings, `#[bigint]` integers, or `#[buffer]` buffers",
            position.role(),
            ty.to_token_stream()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;

    fn parse_with(attrs: &str, source: &str) -> syn::Result<ParsedOp> {
        let attr_tokens: TokenStream = attrs.parse().expect("attribute tokens");
        let item: ItemFn = syn::parse_str(source).expect("function item");
        parse_op(attr_tokens, quote!(#item))
    }

    fn parse(attrs: &str, source: &str) -> ParsedOp {
        parse_with(attrs, source).expect("op should parse")
    }

    fn error(attrs: &str, source: &str) -> String {
        parse_with(attrs, source)
            .expect_err("op should fail")
            .to_string()
    }

    #[test]
    fn parses_flags_async_and_state() {
        let flags = parse("fast, async(lazy)", "async fn op() {}");
        assert!(flags.attributes.fast);
        assert_eq!(flags.signature.async_kind, Some(AsyncKind::Lazy));
        assert_eq!(
            parse("", "async fn op() {}").signature.async_kind,
            Some(AsyncKind::Eager)
        );
        let state = parse("nofast, reentrant", "fn op(state: &mut OpState) {}");
        assert!(state.attributes.reentrant);
        assert!(matches!(
            state.signature.inputs.as_slice(),
            [OpInput::State(StateInput { mutable: true })]
        ));
        assert!(error("fast, nofast", "fn op() {}").contains("cannot be combined"));
        assert!(error("fast, reentrant", "fn op() {}").contains("reentrant"));
        assert!(error("async, reentrant", "async fn op() {}").contains("reentrant"));
        assert!(error("async", "fn op() {}").contains("requires an `async fn`"));
        assert!(
            error("async", "async fn op(state: &OpState) {}").contains("cannot take `OpState`")
        );
        assert!(error("", "fn op(state: Rc<RefCell<OpState>>) {}").contains("OpState"));
    }

    #[test]
    fn rejects_unsupported_shapes() {
        assert!(error("", "fn op(v: v8::Local<'_, v8::Value>) {}").contains("V8 handle"));
        assert!(error("", "fn op(#[serde] v: Key) {}").contains("serde"));
        assert!(error("", "fn op(#[buffer] v: &mut [u8]) {}").contains("mutable buffers"));
        assert!(error("", "fn op(v: SharedArrayBuffer) {}").contains("ArrayBuffer"));
        assert!(error("", "fn op(v: Promise) {}").contains("promise"));
        assert!(error("", "fn op(#[arraybuffer] v: &[u8]) {}").contains("arraybuffer"));
        assert!(error("", "fn op() -> impl Future<Output = u32> { todo!() }").contains("async fn"));
        assert!(error("", "const fn op() {}").contains("const fn"));
        assert!(error("", "fn op<T>(v: T) {}").contains("generic"));
        assert!(error("", "fn op(&self) {}").contains("receivers"));
    }

    #[test]
    fn validates_values_and_returns() {
        let op = parse(
            "",
            "#[string]\nfn op(#[string] name: &str, #[buffer] data: &[u8], #[bigint] n: u64) -> Option<String> { todo!() }",
        );
        assert!(!op.signature.return_value.bigint);
        assert!(op.signature.return_value.optional);
        assert!(matches!(
            op.signature.inputs[2],
            OpInput::Value(ParsedValue {
                kind: ValueKind::Integer { bigint: true, .. },
                ..
            })
        ));
        let buffer = parse(
            "",
            "#[buffer]\nfn op(#[buffer(copy)] data: Vec<u8>) -> Box<[u8]> { todo!() }",
        );
        assert!(!buffer.signature.return_value.fallible);
        let fallible = parse(
            "",
            "#[string]\nfn op() -> Result<Option<String>, OpError> { todo!() }",
        );
        assert!(fallible.signature.return_value.fallible);
        assert!(fallible.signature.return_value.optional);
        assert!(error("", "fn op(#[buffer] data: Vec<u8>) {}").contains("copy"));
        assert!(error("", "fn op(#[buffer(copy)] data: &[u8]) {}").contains("borrowed"));
        assert!(error("", "fn op() -> String { todo!() }").contains("#[string]"));
        assert!(error("", "#[buffer]\nfn op() -> &[u8] { todo!() }").contains("return"));
        assert!(
            error(
                "",
                "#[buffer(copy)]\nfn op(#[buffer(copy)] d: Vec<u8>) -> Vec<u8> { d }"
            )
            .contains("without")
        );
        assert!(error("", "fn op(#[bigint] v: u32) {}").contains("#[bigint]"));
        assert!(
            error(
                "",
                "fn op() -> Result<Result<u32, OpError>, OpError> { todo!() }"
            )
            .contains("nested")
        );
        assert!(error("", "fn op(v: Result<u32, OpError>) {}").contains("return type"));
    }

    #[test]
    fn lowering_selects_op_decl_constructors() {
        let lowered =
            |attrs: &str, source: &str| crate::lower::lower(&parse(attrs, source)).to_string();
        assert!(lowered("", "fn op() {}").contains("OpDecl :: sync"));
        assert!(lowered("", "fn op(state: &mut OpState) {}").contains("sync_with_state"));
        assert!(lowered("", "async fn op() {}").contains("async_op"));
        assert!(lowered("async(lazy)", "async fn op() {}").contains("lazy_async"));
    }
}
