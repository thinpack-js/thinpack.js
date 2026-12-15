//! Backend-neutral `#[op2]` parser and signature metadata.
use proc_macro2::{Ident, Span, TokenStream};
use quote::ToTokens;
use syn::parse::{ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{
    Attribute, Error, FnArg, GenericArgument, ItemFn, Meta, PathArguments, PathSegment, ReturnType,
    Token, Type, TypeReference, Visibility,
};
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AsyncKind {
    Eager,
    Lazy,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ValueKind {
    Bool,
    Number { name: String, bigint: bool },
    Str { borrowed: bool },
    Slice,
    MutSlice,
    Vec,
    Boxed,
    JsBuffer,
    Serde,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ReturnKind {
    #[default]
    Value,
    BigInt,
    Serde,
}
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ReturnValue {
    pub(crate) kind: ReturnKind,
    pub(crate) optional: bool,
    pub(crate) fallible: bool,
}
#[derive(Debug, Clone)]
pub(crate) struct ParsedValue {
    pub(crate) kind: ValueKind,
    pub(crate) optional: bool,
    pub(crate) serde_type: Option<Box<Type>>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StateKind {
    Ref,
    Mut,
    Shared,
}

#[derive(Debug, Clone)]
pub(crate) enum OpInput {
    Value(ParsedValue),
    State { kind: StateKind },
}
#[derive(Debug)]
pub(crate) struct ParsedOp {
    pub(crate) name: Ident,
    pub(crate) visibility: Visibility,
    pub(crate) inputs: Vec<OpInput>,
    pub(crate) return_value: ReturnValue,
    pub(crate) async_kind: Option<AsyncKind>,
    pub(crate) required: Option<usize>,
    pub(crate) passthrough_attrs: Vec<Attribute>,
    pub(crate) function: ItemFn,
}
const fn role(is_return: bool) -> &'static str {
    if is_return {
        "return value"
    } else {
        "argument"
    }
}
fn fail<T>(span: Span, message: impl Into<String>) -> syn::Result<T> {
    Err(Error::new(span, message.into()))
}
fn ensure(ok: bool, span: Span, message: impl Into<String>) -> syn::Result<()> {
    ok.then_some(())
        .ok_or_else(|| Error::new(span, message.into()))
}

type Flag = Option<(AsyncKind, Span)>;

struct Flags {
    reentrant: Option<Span>,
    async_flag: Flag,
    required: Option<(usize, Span)>,
}

fn parse_flags(tokens: TokenStream) -> syn::Result<Flags> {
    (|input: ParseStream<'_>| -> syn::Result<Flags> {
        let (mut fast, mut nofast) = (false, false);
        let (mut reentrant, mut async_flag, mut required) = (None, None, None);
        while !input.is_empty() {
            let (name, span) = if input.peek(Token![async]) {
                let token: Token![async] = input.parse()?;
                ("async".to_owned(), token.span)
            } else {
                let ident: Ident = input.parse()?;
                (ident.to_string(), ident.span())
            };
            match name.as_str() {
                "fast" if input.peek(syn::token::Paren) => {
                    return fail(span, "`fast` takes no arguments");
                }
                "fast" if fast => return fail(span, "duplicate `fast`"),
                "fast" if nofast => return fail(span, "`fast` conflicts with `nofast`"),
                "fast" if reentrant.is_some() => {
                    return fail(span, "`reentrant` conflicts with `fast`");
                }
                "fast" => fast = true,
                "nofast" if nofast => return fail(span, "duplicate `nofast`"),
                "nofast" if fast => return fail(span, "`fast` conflicts with `nofast`"),
                "nofast" => nofast = true,
                "reentrant" if reentrant.is_some() => {
                    return fail(span, "duplicate `reentrant`");
                }
                "reentrant" if fast => return fail(span, "`reentrant` conflicts with `fast`"),
                "reentrant" => reentrant = Some(span),
                "async" if async_flag.is_some() => {
                    return fail(span, "duplicate `async` attribute");
                }
                "async" => async_flag = Some((parse_async_modifier(input)?, span)),
                "required" if required.is_some() => {
                    return fail(span, "duplicate `required` attribute");
                }
                "required" if !input.peek(syn::token::Paren) => {
                    return fail(
                        span,
                        "`required` expects a parenthesized non-negative integer, e.g. `required(2)`",
                    );
                }
                "required" => required = Some((parse_required(input)?, span)),
                other => return fail(span, format!("unsupported `#[op2]` attribute `{other}`")),
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        Ok(Flags {
            reentrant,
            async_flag,
            required,
        })
    })
    .parse2(tokens)
}

fn parse_required(input: ParseStream<'_>) -> syn::Result<usize> {
    let content;
    syn::parenthesized!(content in input);
    if content.is_empty() || content.peek(Token![-]) {
        return fail(content.span(), "`required` expects a non-negative integer");
    }
    let literal: syn::LitInt = content
        .parse()
        .map_err(|error| Error::new(error.span(), "`required` expects a non-negative integer"))?;
    if !content.is_empty() {
        return fail(content.span(), "unexpected tokens in `required(...)`");
    }
    if !literal.suffix().is_empty() {
        return fail(
            literal.span(),
            "`required` count must be an unsuffixed integer literal",
        );
    }
    literal
        .base10_parse::<usize>()
        .map_err(|_| Error::new(literal.span(), "`required` count is out of range"))
}
fn parse_async_modifier(input: ParseStream<'_>) -> syn::Result<AsyncKind> {
    if input.peek(Token![=]) {
        return fail(input.span(), "expected `async`/`async(lazy)`");
    }
    if !input.peek(syn::token::Paren) {
        return Ok(AsyncKind::Eager);
    }
    let content;
    syn::parenthesized!(content in input);
    let modifier: Ident = content.parse()?;
    if !content.is_empty() {
        return fail(content.span(), "unexpected async modifier tokens");
    }
    if modifier == "lazy" {
        Ok(AsyncKind::Lazy)
    } else {
        fail(modifier.span(), "expected `async`/`async(lazy)`")
    }
}
#[derive(Debug, Clone, Copy)]
struct ValueAttr {
    name: &'static str,
    copy: bool,
    span: Span,
}

pub(crate) fn parse_op(attr: TokenStream, item: TokenStream) -> syn::Result<ParsedOp> {
    let flags = parse_flags(attr)?;
    let mut func: ItemFn = syn::parse2(item)
        .map_err(|error| Error::new(error.span(), "`#[op2]` requires a free function"))?;
    validate_qualifiers(&func)?;
    let (return_attr, passthrough_attrs) = parse_attrs(&func.attrs, true)?;
    let is_async = func.sig.asyncness.is_some();
    let inputs = parse_inputs(&func, is_async)?;
    let value_count = inputs
        .iter()
        .filter(|input| matches!(input, OpInput::Value(_)))
        .count();
    if let Some((required, span)) = flags.required
        && required > value_count
    {
        return fail(
            span,
            format!(
                "`required({required})` exceeds the {value_count} value arguments of `{}`",
                func.sig.ident
            ),
        );
    }
    let return_value = parse_output(&func, return_attr)?;
    let async_kind = match (is_async, flags.async_flag, flags.reentrant) {
        (true, _, Some(span)) => return fail(span, "`reentrant` only valid for sync ops"),
        (true, flag, None) => Some(flag.map_or(AsyncKind::Eager, |(kind, _)| kind)),
        (false, Some((_, span)), _) => return fail(span, "`async` requires an `async fn`"),
        (false, None, _) => None,
    };
    let name = func.sig.ident.clone();
    let visibility = func.vis.clone();
    clear_attrs(&mut func);
    Ok(ParsedOp {
        name,
        visibility,
        inputs,
        return_value,
        async_kind,
        required: flags.required.map(|(required, _)| required),
        passthrough_attrs,
        function: func,
    })
}
fn validate_qualifiers(func: &ItemFn) -> syn::Result<()> {
    let sig = &func.sig;
    match (&sig.unsafety, &sig.abi, &sig.variadic) {
        (Some(token), ..) => return fail(token.span, "`unsafe fn` ops unsupported"),
        (_, Some(abi), _) => return fail(abi.span(), "extern ops unsupported"),
        (_, _, Some(variadic)) => return fail(variadic.span(), "variadic ops unsupported"),
        _ => {}
    }
    let generic = !sig.generics.params.is_empty()
        || sig
            .generics
            .where_clause
            .as_ref()
            .is_some_and(|clause| !clause.predicates.is_empty());
    ensure(!generic, sig.generics.span(), "generic ops unsupported")
}
fn parse_inputs(func: &ItemFn, is_async: bool) -> syn::Result<Vec<OpInput>> {
    let mut inputs = Vec::with_capacity(func.sig.inputs.len());
    let mut has_state = false;
    let mut value_index = 0_usize;
    for argument in &func.sig.inputs {
        let FnArg::Typed(typed) = argument else {
            return fail(argument.span(), "op receivers unsupported");
        };
        let (attr, _) = parse_attrs(&typed.attrs, false)?;
        if let Some(kind) = parse_state_arg(&typed.ty, attr)? {
            if has_state {
                return fail(typed.ty.span(), "at most one `OpState` argument");
            }
            if is_async && kind != StateKind::Shared {
                return fail(
                    typed.ty.span(),
                    "`async fn` requires `Rc<RefCell<OpState>>` for state",
                );
            }
            has_state = true;
            inputs.push(OpInput::State { kind });
        } else {
            let value = classify_value(&typed.ty, attr, false)?;
            if value.kind == ValueKind::MutSlice {
                if value.optional {
                    return fail(typed.ty.span(), "optional mutable buffers unsupported");
                }
                if is_async {
                    return fail(typed.ty.span(), "mutable buffers unsupported in async ops");
                }
                if value_index >= 64 {
                    return fail(
                        typed.ty.span(),
                        "mutable buffers must be within the first 64 value arguments",
                    );
                }
            }
            inputs.push(OpInput::Value(value));
            value_index += 1;
        }
    }
    Ok(inputs)
}
fn parse_output(func: &ItemFn, return_attr: Option<ValueAttr>) -> syn::Result<ReturnValue> {
    let output = match &func.sig.output {
        ReturnType::Default => None,
        ReturnType::Type(_, ty) => Some(ty.as_ref()),
    };
    let Some(output) = output else {
        return unit_return(return_attr, false);
    };
    if matches!(output, Type::ImplTrait(_)) {
        let message = if func.sig.asyncness.is_some() {
            "`async fn` returns output directly"
        } else {
            "`impl Trait`/Future unsupported; use `async fn`"
        };
        return fail(output.span(), message);
    }
    let (current, fallible) =
        outer_type(output, "Result", 2)?.map_or((output, false), |ok| (ok, true));
    let (current, optional) =
        outer_type(current, "Option", 1)?.map_or((current, false), |i| (i, true));
    if is_unit_type(current) {
        if optional {
            return fail(current.span(), "`Option<()>` unsupported");
        }
        return unit_return(return_attr, fallible);
    }
    let parsed = classify_base(current, return_attr, true)?;
    let kind = match &parsed.kind {
        ValueKind::Number { bigint: true, .. } => ReturnKind::BigInt,
        ValueKind::Serde => ReturnKind::Serde,
        _ => ReturnKind::Value,
    };
    Ok(ReturnValue {
        kind,
        optional,
        fallible,
    })
}
fn unit_return(return_attr: Option<ValueAttr>, fallible: bool) -> syn::Result<ReturnValue> {
    if let Some(attr) = return_attr {
        return fail(
            attr.span,
            format!("`#[{}]` invalid on unit return", attr.name),
        );
    }
    Ok(ReturnValue {
        fallible,
        ..ReturnValue::default()
    })
}
fn clear_attrs(func: &mut ItemFn) {
    func.vis = Visibility::Inherited;
    func.attrs.clear();
    for input in &mut func.sig.inputs {
        if let FnArg::Typed(typed) = input {
            typed.attrs.clear();
        }
    }
}
fn parse_attrs(
    attrs: &[Attribute],
    on_item: bool,
) -> syn::Result<(Option<ValueAttr>, Vec<Attribute>)> {
    let (mut value, mut passthrough) = (None, Vec::new());
    for attr in attrs {
        if let Some(next) = parse_value_attr(attr)? {
            let position = if on_item { "return" } else { "argument" };
            set_value_attr(&mut value, next, position)?;
            continue;
        }
        match attr
            .path()
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .as_deref()
        {
            Some("op2") => return Err(Error::new(attr.span(), "duplicate `#[op2]`")),
            _ if on_item => passthrough.push(attr.clone()),
            Some("allow" | "expect" | "warn" | "deny" | "forbid" | "doc") => {}
            _ => return Err(Error::new(attr.span(), "unsupported op argument attribute")),
        }
    }
    Ok((value, passthrough))
}
fn set_value_attr(
    slot: &mut Option<ValueAttr>,
    next: ValueAttr,
    position: &str,
) -> syn::Result<()> {
    let Some(previous) = *slot else {
        *slot = Some(next);
        return Ok(());
    };
    fail(
        next.span,
        format!(
            "conflicting {position} attrs `#[{}]`/`#[{}]`",
            previous.name, next.name
        ),
    )
}
fn parse_value_attr(attr: &Attribute) -> syn::Result<Option<ValueAttr>> {
    let Some(ident) = attr.path().get_ident() else {
        return Ok(None);
    };
    let name = match ident.to_string().as_str() {
        "string" => "string",
        "smi" => "smi",
        "number" => "number",
        "bigint" => "bigint",
        "buffer" => "buffer",
        "serde" => "serde",
        "arraybuffer" => return fail(attr.span(), "`arraybuffer` unsupported; use `#[buffer]`"),
        _ => return Ok(None),
    };
    if name == "buffer" {
        let copy = parse_buffer_copy(attr)?;
        return Ok(Some(ValueAttr {
            name,
            copy,
            span: attr.span(),
        }));
    }
    if !matches!(attr.meta, Meta::Path(_)) {
        return fail(attr.span(), "value attribute takes no arguments");
    }
    Ok(Some(ValueAttr {
        name,
        copy: false,
        span: attr.span(),
    }))
}
fn parse_buffer_copy(attr: &Attribute) -> syn::Result<bool> {
    match &attr.meta {
        Meta::Path(_) => Ok(false),
        Meta::List(list) => {
            match Punctuated::<Ident, Token![,]>::parse_terminated.parse2(list.tokens.clone()) {
                Ok(modifiers) if modifiers.len() == 1 && modifiers[0] == "copy" => Ok(true),
                _ => fail(list.span(), "expected `#[buffer(copy)]`"),
            }
        }
        Meta::NameValue(_) => fail(attr.span(), "expected `#[buffer]`"),
    }
}
fn is_op_state(ty: &Type) -> bool {
    last_segment(ty).is_some_and(|segment| {
        segment.ident == "OpState" && matches!(segment.arguments, PathArguments::None)
    })
}

fn is_shared_state(ty: &Type) -> bool {
    let Some(rc) = last_segment(ty) else {
        return false;
    };
    if rc.ident != "Rc" {
        return false;
    }
    let Ok(Type::Path(cell_path)) = type_arg(ty, rc, 1) else {
        return false;
    };
    let Some(cell) = cell_path.path.segments.last() else {
        return false;
    };
    if cell.ident != "RefCell" {
        return false;
    }
    type_arg(ty, cell, 1).is_ok_and(is_op_state)
}

fn parse_state_arg(ty: &Type, attr: Option<ValueAttr>) -> syn::Result<Option<StateKind>> {
    if let Type::Reference(reference) = ty
        && is_op_state(&reference.elem)
    {
        if let Some(attr) = attr {
            return fail(attr.span, "`OpState` takes no attributes");
        }
        return Ok(Some(if reference.mutability.is_some() {
            StateKind::Mut
        } else {
            StateKind::Ref
        }));
    }
    if is_shared_state(ty) {
        if let Some(attr) = attr {
            return fail(attr.span, "`OpState` takes no attributes");
        }
        return Ok(Some(StateKind::Shared));
    }
    if type_text(ty).contains("OpState") {
        return fail(ty.span(), "unsupported `OpState` shape");
    }
    Ok(None)
}
fn last_segment(ty: &Type) -> Option<&PathSegment> {
    match ty {
        Type::Path(path) if path.qself.is_none() => path.path.segments.last(),
        _ => None,
    }
}
fn type_text(ty: &Type) -> String {
    ty.to_token_stream().to_string().replace(' ', "")
}
fn type_arg<'a>(ty: &Type, segment: &'a PathSegment, count: usize) -> syn::Result<&'a Type> {
    if let PathArguments::AngleBracketed(args) = &segment.arguments
        && args.args.len() == count
        && let Some(GenericArgument::Type(inner)) = args.args.first()
    {
        return Ok(inner);
    }
    fail(ty.span(), format!("`{}` needs type args", segment.ident))
}
fn outer_type<'a>(ty: &'a Type, name: &str, count: usize) -> syn::Result<Option<&'a Type>> {
    match last_segment(ty) {
        Some(segment) if segment.ident == name => type_arg(ty, segment, count).map(Some),
        _ => Ok(None),
    }
}
fn is_unit_type(ty: &Type) -> bool {
    match ty {
        Type::Tuple(tuple) => tuple.elems.is_empty(),
        Type::Paren(paren) => is_unit_type(&paren.elem),
        _ => false,
    }
}
const fn required(kind: ValueKind) -> ParsedValue {
    ParsedValue {
        kind,
        optional: false,
        serde_type: None,
    }
}

fn classify_value(ty: &Type, attr: Option<ValueAttr>, is_return: bool) -> syn::Result<ParsedValue> {
    ensure(
        outer_type(ty, "Result", 2)?.is_none(),
        ty.span(),
        "`Result` only valid as return type",
    )?;
    match outer_type(ty, "Option", 1)? {
        Some(inner) => {
            let mut value = classify_base(inner, attr, is_return)?;
            value.optional = true;
            if value.kind == ValueKind::Serde {
                value.serde_type = Some(Box::new(ty.clone()));
            }
            Ok(value)
        }
        None => classify_base(ty, attr, is_return),
    }
}

fn classify_base(ty: &Type, attr: Option<ValueAttr>, is_return: bool) -> syn::Result<ParsedValue> {
    let ty = match ty {
        Type::Paren(paren) => return classify_base(&paren.elem, attr, is_return),
        ty => ty,
    };
    let span = ty.span();
    if type_text(ty).contains("v8::") {
        return fail(span, "V8 handle types unsupported");
    }
    if is_unit_type(ty) {
        return fail(span, format!("unit `()` invalid as {}", role(is_return)));
    }
    if let Some(value_attr) = attr
        && value_attr.name == "serde"
    {
        if matches!(ty, Type::Reference(_)) {
            return fail(span, "`#[serde]` does not support reference types");
        }
        return Ok(ParsedValue {
            kind: ValueKind::Serde,
            optional: false,
            serde_type: Some(Box::new(ty.clone())),
        });
    }
    if let Type::Reference(reference) = ty {
        return classify_reference(reference, ty, attr, is_return);
    }
    let Some(segment) = last_segment(ty) else {
        return Err(unsupported_type(ty, is_return));
    };
    let name = segment.ident.to_string();
    let kind = match name.as_str() {
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" => {
            let wide = matches!(name.as_str(), "i64" | "isize" | "u64" | "usize");
            let bigint = match attr.map(|attr| attr.name) {
                None | Some("smi" | "number") => false,
                Some("bigint") if wide => true,
                Some("bigint") => {
                    return fail(attr.unwrap().span, "`#[bigint]` needs 64-bit integer");
                }
                Some(_) => return Err(invalid_attr(attr.unwrap(), &name)),
            };
            ValueKind::Number { name, bigint }
        }
        "f32" | "f64" => {
            match attr.map(|attr| attr.name) {
                None | Some("number") => {}
                Some("smi" | "bigint") => {
                    return fail(attr.unwrap().span, "needs an integer type");
                }
                Some(_) => return Err(invalid_attr(attr.unwrap(), &name)),
            }
            ValueKind::Number {
                name,
                bigint: false,
            }
        }
        "bool" => match attr {
            Some(attr) => return Err(invalid_attr(attr, "bool")),
            None => ValueKind::Bool,
        },
        "String" => {
            require_string_attr(attr, span, is_return)?;
            ValueKind::Str { borrowed: false }
        }
        "Vec" => {
            let inner = type_arg(ty, segment, 1)?;
            if !is_u8(inner) {
                return fail(inner.span(), "only `Vec<u8>` buffers supported");
            }
            validate_buffer_attr(attr, true, is_return, span)?;
            ValueKind::Vec
        }
        "Box" => {
            let inner = type_arg(ty, segment, 1)?;
            let Type::Slice(slice) = inner else {
                return fail(inner.span(), "only `Box<[u8]>` buffers supported");
            };
            if !is_u8(&slice.elem) {
                return fail(slice.elem.span(), "only `Box<[u8]>` buffers supported");
            }
            validate_buffer_attr(attr, true, is_return, span)?;
            ValueKind::Boxed
        }
        "JsBuffer" => {
            validate_js_buffer_attr(attr, span)?;
            ValueKind::JsBuffer
        }
        "ArrayBuffer" | "SharedArrayBuffer" => {
            return fail(span, "shared/raw ArrayBuffer unsupported; use `#[buffer]`");
        }
        "Object" | "Array" | "Function" | "Symbol" | "Promise" | "Value" | "Local" | "Global" => {
            return fail(span, "JS object/promise types unsupported");
        }
        _ => return Err(unsupported_type(ty, is_return)),
    };
    Ok(required(kind))
}
fn classify_reference(
    reference: &TypeReference,
    ty: &Type,
    attr: Option<ValueAttr>,
    is_return: bool,
) -> syn::Result<ParsedValue> {
    let span = ty.span();
    match &*reference.elem {
        Type::Slice(slice) => {
            if reference.mutability.is_some() {
                if is_return {
                    return fail(span, "mutable buffer returns unsupported");
                }
                if !is_u8(&slice.elem) {
                    return fail(slice.elem.span(), "only `&mut [u8]` buffers supported");
                }
                validate_mutable_buffer_attr(attr, span)?;
                return Ok(required(ValueKind::MutSlice));
            }
            if !is_u8(&slice.elem) {
                return fail(slice.elem.span(), "only `&[u8]` buffers supported");
            }
            validate_buffer_attr(attr, false, is_return, span)?;
            Ok(required(ValueKind::Slice))
        }
        Type::Path(path)
            if path.qself.is_none()
                && path
                    .path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "str") =>
        {
            if reference.mutability.is_some() {
                return fail(span, "mutable string refs unsupported");
            }
            require_string_attr(attr, span, is_return)?;
            Ok(required(ValueKind::Str { borrowed: true }))
        }
        _ => Err(unsupported_type(ty, is_return)),
    }
}
fn require_string_attr(attr: Option<ValueAttr>, span: Span, is_return: bool) -> syn::Result<()> {
    match attr.map(|attr| attr.name) {
        Some("string") => Ok(()),
        Some(_) => Err(invalid_attr(attr.unwrap(), "string")),
        None => fail(
            span,
            format!("string {} needs `#[string]`", role(is_return)),
        ),
    }
}
fn validate_buffer_attr(
    attr: Option<ValueAttr>,
    owned: bool,
    is_return: bool,
    span: Span,
) -> syn::Result<()> {
    let Some(attr) = attr else {
        return fail(
            span,
            "buffers need `#[buffer]` (with `(copy)` for owned args)",
        );
    };
    if attr.name != "buffer" {
        return Err(invalid_attr(attr, "buffer"));
    }
    match (owned, is_return, attr.copy) {
        (false, true, _) => fail(span, "borrowed buffer returns unsupported"),
        (true, false, false) => fail(attr.span, "owned buffer args need `#[buffer(copy)]`"),
        (true, true, true) => fail(
            attr.span,
            "return buffers need `#[buffer]` without `(copy)`",
        ),
        (false, false, true) => fail(attr.span, "`#[buffer(copy)]` invalid on borrowed slice"),
        _ => Ok(()),
    }
}
fn validate_mutable_buffer_attr(attr: Option<ValueAttr>, span: Span) -> syn::Result<()> {
    let Some(attr) = attr else {
        return fail(span, "mutable buffers need `#[buffer]`");
    };
    if attr.name != "buffer" {
        return Err(invalid_attr(attr, "&mut [u8]"));
    }
    if attr.copy {
        return fail(attr.span, "`#[buffer(copy)]` invalid on mutable buffer");
    }
    Ok(())
}
fn validate_js_buffer_attr(attr: Option<ValueAttr>, span: Span) -> syn::Result<()> {
    match attr {
        None => fail(span, "`JsBuffer` needs `#[buffer]`"),
        Some(attr) if attr.name == "buffer" => Ok(()),
        Some(attr) => Err(invalid_attr(attr, "JsBuffer")),
    }
}
fn is_u8(ty: &Type) -> bool {
    last_segment(ty).is_some_and(|segment| {
        segment.ident == "u8" && matches!(segment.arguments, PathArguments::None)
    })
}
fn invalid_attr(attr: ValueAttr, type_name: &str) -> Error {
    Error::new(
        attr.span,
        format!("`#[{}]` is not valid on `{type_name}`", attr.name),
    )
}
fn unsupported_type(ty: &Type, is_return: bool) -> Error {
    Error::new(
        ty.span(),
        format!(
            "unsupported op {} type `{}`; use scalars, `#[string]`, `#[bigint]`, `#[buffer]`, or `#[serde]`",
            role(is_return),
            ty.to_token_stream()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use quote::quote;
    fn parse_with(attrs: &str, source: &str) -> syn::Result<ParsedOp> {
        let attr_tokens: TokenStream = attrs.parse().expect("attrs");
        let item: ItemFn = syn::parse_str(source).expect("item");
        parse_op(attr_tokens, quote!(#item))
    }
    #[test]
    fn parses_serde_and_jsbuffer_shapes() {
        let parsed = parse_with(
            "",
            "fn op(#[serde] value: Payload, #[buffer] data: Option<JsBuffer>) {}",
        )
        .expect("serde/JsBuffer args");
        assert!(
            matches!(&parsed.inputs[0], OpInput::Value(value) if value.kind == ValueKind::Serde && value.serde_type.is_some())
        );
        assert!(
            matches!(&parsed.inputs[1], OpInput::Value(value) if value.kind == ValueKind::JsBuffer && value.optional)
        );
        let parsed = parse_with(
            "",
            "#[serde] fn op(#[serde] value: Payload) -> Result<Payload, JsErrorBox> { todo!() }",
        )
        .expect("serde return");
        assert_eq!(parsed.return_value.kind, ReturnKind::Serde);
        assert!(parsed.return_value.fallible);
        let parsed =
            parse_with("", "#[serde] fn op() -> Mode { todo!() }").expect("plain serde return");
        assert_eq!(parsed.return_value.kind, ReturnKind::Serde);
        assert!(!parsed.return_value.fallible);
        let parsed = parse_with(
            "",
            "#[buffer] fn op(#[buffer] data: JsBuffer) -> Option<JsBuffer> { todo!() }",
        )
        .expect("JsBuffer returns");
        assert!(
            matches!(&parsed.inputs[0], OpInput::Value(value) if value.kind == ValueKind::JsBuffer)
        );
    }

    #[test]
    fn parses_modes_and_rejects_invalid_shapes() {
        let mode = |attrs: &str, source: &str| parse_with(attrs, source).expect("ok").async_kind;
        assert_eq!(mode("", "async fn op() {}"), Some(AsyncKind::Eager));
        assert_eq!(
            mode("async(lazy)", "async fn op() {}"),
            Some(AsyncKind::Lazy)
        );
        for attrs in [
            "",
            "fast",
            "nofast",
            "nofast, reentrant",
            "reentrant",
            "required(0)",
        ] {
            parse_with(attrs, "fn op(a: u32) {}").expect("sync attribute combination");
        }
        for attrs in [
            "async",
            "async(lazy)",
            "async(lazy), fast",
            "fast, async(lazy)",
            "async(lazy), fast, required(1)",
        ] {
            parse_with(attrs, "async fn op(a: u32) {}").expect("async attribute combination");
        }
        for (attrs, source, needle) in [
            ("fast, nofast", "fn op() {}", "conflict"),
            ("fast, reentrant", "fn op() {}", "reentrant"),
            ("async, reentrant", "async fn op() {}", "reentrant"),
            ("async", "fn op() {}", "requires an `async fn`"),
            ("async", "async fn op(state: &OpState) {}", "OpState"),
            ("", "fn op(state: Arc<Mutex<OpState>>) {}", "OpState"),
            ("", "async fn op(state: &mut OpState) {}", "OpState"),
            ("", "fn op(a: &OpState, b: &mut OpState) {}", "at most one"),
            ("", "fn op(v: v8::Local<'_, v8::Value>) {}", "V8 handle"),
            ("", "fn op(#[serde] v: &str) {}", "reference"),
            ("", "fn op(v: &mut [u8]) {}", "mutable buffers need"),
            (
                "",
                "fn op(#[buffer(copy)] v: &mut [u8]) {}",
                "mutable buffer",
            ),
            (
                "",
                "async fn op(#[buffer] v: &mut [u8]) {}",
                "unsupported in async",
            ),
            (
                "",
                "#[buffer] fn op()->&mut [u8]{todo!()}",
                "mutable buffer returns",
            ),
            (
                "",
                "fn op(#[buffer] v: Option<&mut [u8]>) {}",
                "optional mutable",
            ),
            ("", "fn op(v: SharedArrayBuffer) {}", "ArrayBuffer"),
            ("", "fn op(v: Promise) {}", "promise"),
            ("", "fn op(#[arraybuffer] v: &[u8]) {}", "arraybuffer"),
            ("", "fn op()->impl Future<Output=u32>{todo!()}", "async fn"),
            ("", "unsafe fn op() {}", "unsafe fn"),
            ("", "extern \"C\" fn op() {}", "extern"),
            ("", "fn op<T>(v: T) {}", "generic"),
            ("", "fn op(&self) {}", "receivers"),
            ("", "fn op(#[buffer] data: Vec<u8>) {}", "copy"),
            ("", "fn op(#[buffer(copy)] data: &[u8]) {}", "borrowed"),
            ("", "fn op()->String{todo!()}", "#[string]"),
            ("", "#[buffer] fn op()->&[u8]{todo!()}", "return"),
            ("", "#[buffer(copy)] fn op()->Vec<u8>{vec![]}", "without"),
            ("", "fn op(#[bigint] v: u32) {}", "#[bigint]"),
            ("", "fn op(#[smi] v: f64) {}", "integer"),
            ("", "fn op(v: Result<u32, OpError>) {}", "return type"),
            ("", "#[serde] fn op() {}", "unit return"),
            ("", "fn op(v: JsBuffer) {}", "#[buffer]"),
            ("required", "fn op(a: u32) {}", "parenthesized"),
            ("required = 1", "fn op(a: u32) {}", "parenthesized"),
            ("required()", "fn op(a: u32) {}", "non-negative integer"),
            ("required(-1)", "fn op(a: u32) {}", "non-negative integer"),
            (
                "required(\"1\")",
                "fn op(a: u32) {}",
                "non-negative integer",
            ),
            ("required(1), required(1)", "fn op(a: u32) {}", "duplicate"),
            (
                "required(2)",
                "fn op(a: u32) {}",
                "exceeds the 1 value argument",
            ),
            (
                "required(1)",
                "fn op(state: &OpState) {}",
                "exceeds the 0 value arguments",
            ),
        ] {
            let message = parse_with(attrs, source).expect_err("error").to_string();
            assert!(message.contains(needle), "`{attrs}` `{source}`: {message}");
        }
    }

    #[test]
    fn parses_const_required_and_mutable_buffer_arguments() {
        let parsed = parse_with("fast", "const fn op(a: u32) -> u32 { a + 1 }").expect("const op");
        assert!(
            parsed.function.sig.constness.is_some(),
            "const qualifier must be preserved on the inner function"
        );
        assert_eq!(parsed.required, None);

        let parsed = parse_with(
            "async(lazy), fast, required(2)",
            "async fn op(state: Rc<RefCell<OpState>>, a: u32, b: u32) {}",
        )
        .expect("required async op");
        assert_eq!(parsed.required, Some(2));
        assert_eq!(parsed.async_kind, Some(AsyncKind::Lazy));

        let parsed = parse_with(
            "required(1)",
            "fn op(state: &OpState, #[buffer] target: &mut [u8], #[number] offset: usize) {}",
        )
        .expect("state does not consume a JS value index");
        assert_eq!(parsed.required, Some(1));
        assert!(
            matches!(&parsed.inputs[1], OpInput::Value(value) if value.kind == ValueKind::MutSlice)
        );
        assert!(matches!(
            &parsed.inputs[2],
            OpInput::Value(value)
                if matches!(value.kind, ValueKind::Number { bigint: false, .. })
        ));
    }
}
