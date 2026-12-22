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
    Number { bigint: bool },
    Str,
    Slice,
    MutSlice,
    Vec,
    Boxed,
    JsBuffer,
    OpValue,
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
    pub(crate) ty: Box<Type>,
}
impl ParsedValue {
    fn new(kind: ValueKind, ty: &Type) -> Self {
        Self {
            kind,
            optional: false,
            ty: Box::new(ty.clone()),
        }
    }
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

struct Flags {
    reentrant: Option<Span>,
    async_flag: Option<(AsyncKind, Span)>,
    required: Option<(usize, Span)>,
}

const REQUIRED_HINT: &str =
    "`required` expects a parenthesized non-negative integer, e.g. `required(2)`";
const REQUIRED_INT: &str = "`required` expects a non-negative integer";
const REQUIRED_TOKENS: &str = "unexpected tokens in `required(...)`";
const REQUIRED_SUFFIX: &str = "`required` count must be an unsuffixed integer literal";
const REQUIRED_RANGE: &str = "`required` count is out of range";
const MUTABLE_INDEX: &str = "mutable buffers must be within the first 64 value arguments";
const ASYNC_STATE: &str = "`async fn` requires `Rc<RefCell<OpState>>` for state";
const OPTIONAL_MUTABLE: &str = "optional mutable buffers unsupported";
const ASYNC_MODIFIER: &str = "expected `async`/`async(lazy)`";
const ASYNC_TOKENS: &str = "unexpected async modifier tokens";
const VALUE_ATTR_NO_ARGS: &str = "value attribute takes no arguments";
const BUFFER_NEEDS: &str = "buffers need `#[buffer]` (with `(copy)` for owned args)";
const BUFFER_RETURN_COPY: &str = "return buffers need `#[buffer]` without `(copy)`";
const BORROWED_BUFFER_COPY: &str = "`#[buffer(copy)]` invalid on borrowed slice";
const MUTABLE_BUFFER_NEEDS: &str = "mutable buffers need `#[buffer]`";
const MUTABLE_BUFFER_COPY: &str = "`#[buffer(copy)]` invalid on mutable buffer";
const JSBUFFER_NEEDS: &str = "`JsBuffer` needs `#[buffer]`";
const VEC_U8: &str = "only `Vec<u8>` buffers supported";
const BOX_U8: &str = "only `Box<[u8]>` buffers supported";
const MUT_SLICE: &str = "only `&mut [u8]` buffers supported";
const SLICE: &str = "only `&[u8]` buffers supported";
const MUTABLE_STR: &str = "mutable string refs unsupported";
const BIGINT_64: &str = "`#[bigint]` needs 64-bit integer";
const INTEGER_NEEDED: &str = "needs an integer type";
const RESULT_RETURN: &str = "`Result` only valid as return type";

fn parse_flags(tokens: TokenStream) -> syn::Result<Flags> {
    (|input: ParseStream<'_>| {
        let (mut fast, mut nofast, mut reentrant) = (None, None, None);
        let (mut async_flag, mut required) = (None, None);
        while !input.is_empty() {
            let (name, span) = if input.peek(Token![async]) {
                let token: Token![async] = input.parse()?;
                ("async".to_owned(), token.span)
            } else {
                let ident: Ident = input.parse()?;
                (ident.to_string(), ident.span())
            };
            if matches!(name.as_str(), "fast" | "nofast") && input.peek(syn::token::Paren) {
                return fail(span, format!("`{name}` takes no arguments"));
            }
            match name.as_str() {
                "fast" if fast.is_some() => return fail(span, "duplicate `fast`"),
                "fast" => fast = Some(span),
                "nofast" if nofast.is_some() => return fail(span, "duplicate `nofast`"),
                "nofast" => nofast = Some(span),
                "reentrant" if reentrant.is_some() => return fail(span, "duplicate `reentrant`"),
                "reentrant" => reentrant = Some(span),
                "async" if async_flag.is_some() => {
                    return fail(span, "duplicate `async` attribute");
                }
                "async" => async_flag = Some((parse_async_modifier(input)?, span)),
                "required" if required.is_some() => {
                    return fail(span, "duplicate `required` attribute");
                }
                "required" if !input.peek(syn::token::Paren) => return fail(span, REQUIRED_HINT),
                "required" => required = Some((parse_required(input)?, span)),
                other => return fail(span, format!("unsupported `#[op2]` attribute `{other}`")),
            }
            if !input.is_empty() {
                input.parse::<Token![,]>()?;
            }
        }
        if let (Some(_), Some(nofast)) = (fast, nofast) {
            return fail(nofast, "`fast` conflicts with `nofast`");
        }
        if let (Some(_), Some(reentrant)) = (fast, reentrant) {
            return fail(reentrant, "`reentrant` conflicts with `fast`");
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
        return fail(content.span(), REQUIRED_INT);
    }
    let literal = content
        .parse::<syn::LitInt>()
        .map_err(|error| Error::new(error.span(), REQUIRED_INT))?;
    ensure(content.is_empty(), content.span(), REQUIRED_TOKENS)?;
    ensure(literal.suffix().is_empty(), literal.span(), REQUIRED_SUFFIX)?;
    literal
        .base10_parse::<usize>()
        .map_err(|_| Error::new(literal.span(), REQUIRED_RANGE))
}
fn parse_async_modifier(input: ParseStream<'_>) -> syn::Result<AsyncKind> {
    if input.peek(Token![=]) {
        return fail(input.span(), ASYNC_MODIFIER);
    }
    if !input.peek(syn::token::Paren) {
        return Ok(AsyncKind::Eager);
    }
    let content;
    syn::parenthesized!(content in input);
    let modifier: Ident = content.parse()?;
    ensure(content.is_empty(), content.span(), ASYNC_TOKENS)?;
    ensure(modifier == "lazy", modifier.span(), ASYNC_MODIFIER)?;
    Ok(AsyncKind::Lazy)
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
    let (inputs, value_count) = parse_inputs(&func, is_async)?;
    if let Some((required, span)) = flags.required
        && required > value_count
    {
        let name = &func.sig.ident;
        let message =
            format!("`required({required})` exceeds the {value_count} value arguments of `{name}`");
        return fail(span, message);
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
    if let syn::Safety::Unsafe(token) = &sig.safety {
        return fail(token.span, "`unsafe fn` ops unsupported");
    }
    if let Some(abi) = &sig.abi {
        return fail(abi.span(), "extern ops unsupported");
    }
    if let Some(variadic) = &sig.variadic {
        return fail(variadic.span(), "variadic ops unsupported");
    }
    let generics = &sig.generics;
    let generic = !generics.params.is_empty()
        || generics
            .where_clause
            .as_ref()
            .is_some_and(|clause| !clause.predicates.is_empty());
    ensure(!generic, generics.span(), "generic ops unsupported")
}
fn parse_inputs(func: &ItemFn, is_async: bool) -> syn::Result<(Vec<OpInput>, usize)> {
    let mut inputs = Vec::with_capacity(func.sig.inputs.len());
    let mut has_state = false;
    let mut value_index = 0_usize;
    for argument in &func.sig.inputs {
        let FnArg::Typed(typed) = argument else {
            return fail(argument.span(), "op receivers unsupported");
        };
        let (attr, _) = parse_attrs(&typed.attrs, false)?;
        let ty = typed.ty.as_ref();
        let span = ty.span();
        let Some(kind) = parse_state_arg(ty, attr)? else {
            let value = classify_value(ty, attr, false)?;
            if value.kind == ValueKind::MutSlice {
                ensure(!value.optional, span, OPTIONAL_MUTABLE)?;
                ensure(!is_async, span, "mutable buffers unsupported in async ops")?;
                ensure(value_index < 64, span, MUTABLE_INDEX)?;
            }
            inputs.push(OpInput::Value(value));
            value_index += 1;
            continue;
        };
        ensure(!has_state, span, "at most one `OpState` argument")?;
        ensure(!is_async || kind == StateKind::Shared, span, ASYNC_STATE)?;
        has_state = true;
        inputs.push(OpInput::State { kind });
    }
    Ok((inputs, value_index))
}
fn parse_output(func: &ItemFn, return_attr: Option<ValueAttr>) -> syn::Result<ReturnValue> {
    let output = match &func.sig.output {
        ReturnType::Default => return unit_return(return_attr, false),
        ReturnType::Type(_, ty) => ty.as_ref(),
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
    let kind = match parsed.kind {
        ValueKind::Number { bigint: true } => ReturnKind::BigInt,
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
        let message = format!("`#[{}]` invalid on unit return", attr.name);
        return fail(attr.span, message);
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
    let (mut value, mut passthrough) = (Option::<ValueAttr>::None, Vec::new());
    for attr in attrs {
        if let Some(next) = parse_value_attr(attr)? {
            if let Some(previous) = value {
                let position = if on_item { "return" } else { "argument" };
                let pair = format!("`#[{}]`/`#[{}]`", previous.name, next.name);
                return fail(next.span, format!("conflicting {position} attrs {pair}"));
            }
            value = Some(next);
            continue;
        }
        let name = attr.path().segments.last().map(|s| s.ident.to_string());
        match name.as_deref() {
            Some("op2") => return Err(Error::new(attr.span(), "duplicate `#[op2]`")),
            _ if on_item => passthrough.push(attr.clone()),
            Some("allow" | "expect" | "warn" | "deny" | "forbid" | "doc") => {}
            _ => return Err(Error::new(attr.span(), "unsupported op argument attribute")),
        }
    }
    Ok((value, passthrough))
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
    let copy = if name == "buffer" {
        parse_buffer_copy(attr)?
    } else {
        let is_path = matches!(attr.meta, Meta::Path(_));
        ensure(is_path, attr.span(), VALUE_ATTR_NO_ARGS)?;
        false
    };
    Ok(Some(ValueAttr {
        name,
        copy,
        span: attr.span(),
    }))
}
fn parse_buffer_copy(attr: &Attribute) -> syn::Result<bool> {
    match &attr.meta {
        Meta::Path(_) => Ok(false),
        Meta::List(list) => {
            let modifiers =
                Punctuated::<Ident, Token![,]>::parse_terminated.parse2(list.tokens.clone());
            let valid =
                modifiers.is_ok_and(|modifiers| modifiers.len() == 1 && modifiers[0] == "copy");
            ensure(valid, list.span(), "expected `#[buffer(copy)]`")?;
            Ok(true)
        }
        Meta::NameValue(_) => fail(attr.span(), "expected `#[buffer]`"),
    }
}
fn is_op_state(ty: &Type) -> bool {
    last_segment(ty)
        .is_some_and(|s| s.ident == "OpState" && matches!(s.arguments, PathArguments::None))
}

fn parse_state_arg(ty: &Type, attr: Option<ValueAttr>) -> syn::Result<Option<StateKind>> {
    let kind = match ty {
        Type::Reference(reference) if is_op_state(&reference.elem) => Some(
            reference
                .mutability
                .map_or(StateKind::Ref, |_| StateKind::Mut),
        ),
        _ if last_segment(ty)
            .filter(|s| s.ident == "Rc")
            .is_some_and(|rc| {
                matches!(type_arg(ty, rc, 1), Ok(Type::Path(cell))
                if cell.path.segments.last().is_some_and(|cell|
                    cell.ident == "RefCell" && type_arg(ty, cell, 1).is_ok_and(is_op_state)))
            }) =>
        {
            Some(StateKind::Shared)
        }
        _ if contains_op_state(ty) => {
            return fail(ty.span(), "unsupported `OpState` shape");
        }
        _ => None,
    };
    if kind.is_some()
        && let Some(attr) = attr
    {
        return fail(attr.span, "`OpState` takes no attributes");
    }
    Ok(kind)
}
fn last_segment(ty: &Type) -> Option<&PathSegment> {
    match ty {
        Type::Path(path) if path.qself.is_none() => path.path.segments.last(),
        _ => None,
    }
}
fn any_type_path(ty: &Type, predicate: &impl Fn(&syn::TypePath) -> bool) -> bool {
    match ty {
        Type::Path(path) => {
            predicate(path)
                || path
                    .qself
                    .as_ref()
                    .is_some_and(|qself| any_type_path(&qself.ty, predicate))
                || path.path.segments.iter().any(|segment| {
                    let PathArguments::AngleBracketed(args) = &segment.arguments else {
                        return false;
                    };
                    args.args.iter().any(|arg| {
                        matches!(arg, GenericArgument::Type(inner) if any_type_path(inner, predicate))
                    })
                })
        }
        Type::Reference(reference) => any_type_path(&reference.elem, predicate),
        Type::Slice(slice) => any_type_path(&slice.elem, predicate),
        Type::Array(array) => any_type_path(&array.elem, predicate),
        Type::Paren(paren) => any_type_path(&paren.elem, predicate),
        Type::Group(group) => any_type_path(&group.elem, predicate),
        Type::Tuple(tuple) => tuple
            .elems
            .iter()
            .any(|elem| any_type_path(elem, predicate)),
        _ => false,
    }
}
fn contains_op_state(ty: &Type) -> bool {
    any_type_path(ty, &|path| {
        path.path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "OpState")
    })
}
fn contains_v8_path(ty: &Type) -> bool {
    any_type_path(ty, &|path| {
        let len = path.path.segments.len();
        len > 1
            && path
                .path
                .segments
                .iter()
                .take(len - 1)
                .any(|segment| segment.ident == "v8")
    })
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
fn classify_value(ty: &Type, attr: Option<ValueAttr>, is_return: bool) -> syn::Result<ParsedValue> {
    let is_return_ok = outer_type(ty, "Result", 2)?.is_none();
    ensure(is_return_ok, ty.span(), RESULT_RETURN)?;
    let (inner, optional) = outer_type(ty, "Option", 1)?.map_or((ty, false), |inner| (inner, true));
    let mut value = classify_base(inner, attr, is_return)?;
    value.optional = optional;
    Ok(value)
}

fn classify_base(ty: &Type, attr: Option<ValueAttr>, is_return: bool) -> syn::Result<ParsedValue> {
    if let Type::Paren(paren) = ty {
        return classify_base(&paren.elem, attr, is_return);
    }
    let span = ty.span();
    if contains_v8_path(ty) {
        return fail(span, "V8 handle types unsupported");
    }
    if is_unit_type(ty) {
        return fail(span, format!("unit `()` invalid as {}", role(is_return)));
    }
    if attr.is_some_and(|attr| attr.name == "serde") {
        if matches!(ty, Type::Reference(_)) {
            return fail(span, "`#[serde]` does not support reference types");
        }
        return Ok(ParsedValue::new(ValueKind::Serde, ty));
    }
    if let Type::Reference(reference) = ty {
        return classify_reference(reference, ty, attr, is_return);
    }
    let Some(segment) = last_segment(ty) else {
        return Err(unsupported_type(ty, is_return));
    };
    let name = segment.ident.to_string();
    let kind = match name.as_str() {
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32" | "u64" | "usize" | "f32"
        | "f64" => {
            let integer = !matches!(name.as_str(), "f32" | "f64");
            let wide = matches!(name.as_str(), "i64" | "isize" | "u64" | "usize");
            let bigint = match attr.map(|attr| attr.name) {
                None | Some("number") => false,
                Some("smi") if integer => false,
                Some("bigint") if integer && wide => true,
                Some("bigint") if integer => return fail(attr.unwrap().span, BIGINT_64),
                Some("smi" | "bigint") => return fail(attr.unwrap().span, INTEGER_NEEDED),
                Some(_) => return Err(invalid_attr(attr.unwrap(), &name)),
            };
            ValueKind::Number { bigint }
        }
        "bool" => match attr {
            Some(attr) => return Err(invalid_attr(attr, "bool")),
            None => ValueKind::Bool,
        },
        "String" => ValueKind::Str,
        "Vec" => {
            let inner = type_arg(ty, segment, 1)?;
            ensure(is_u8(inner), inner.span(), VEC_U8)?;
            ValueKind::Vec
        }
        "Box" => {
            let inner = type_arg(ty, segment, 1)?;
            let Type::Slice(slice) = inner else {
                return fail(inner.span(), BOX_U8);
            };
            ensure(is_u8(&slice.elem), slice.elem.span(), BOX_U8)?;
            ValueKind::Boxed
        }
        "JsBuffer" => ValueKind::JsBuffer,
        "OpValue" => ValueKind::OpValue,
        "ArrayBuffer" | "SharedArrayBuffer" => {
            return fail(span, "shared/raw ArrayBuffer unsupported; use `#[buffer]`");
        }
        "Object" | "Array" | "Function" | "Symbol" | "Promise" | "Value" | "Local" | "Global" => {
            return fail(span, "JS object/promise types unsupported");
        }
        _ => return Err(unsupported_type(ty, is_return)),
    };
    validate_value_attr(&kind, attr, is_return, span)?;
    Ok(ParsedValue::new(kind, ty))
}
fn classify_reference(
    reference: &TypeReference,
    ty: &Type,
    attr: Option<ValueAttr>,
    is_return: bool,
) -> syn::Result<ParsedValue> {
    let span = ty.span();
    let kind = match &*reference.elem {
        Type::Slice(slice) if reference.mutability.is_some() => {
            ensure(!is_return, span, "mutable buffer returns unsupported")?;
            ensure(is_u8(&slice.elem), slice.elem.span(), MUT_SLICE)?;
            ValueKind::MutSlice
        }
        Type::Slice(slice) => {
            ensure(is_u8(&slice.elem), slice.elem.span(), SLICE)?;
            ValueKind::Slice
        }
        Type::Path(_) if last_segment(&reference.elem).is_some_and(|s| s.ident == "str") => {
            ensure(reference.mutability.is_none(), span, MUTABLE_STR)?;
            ValueKind::Str
        }
        _ => return Err(unsupported_type(ty, is_return)),
    };
    validate_value_attr(&kind, attr, is_return, span)?;
    Ok(ParsedValue::new(kind, ty))
}
fn require_attr(
    attr: Option<ValueAttr>,
    expected: &str,
    type_name: &str,
    span: Span,
    missing: &str,
) -> syn::Result<ValueAttr> {
    let Some(attr) = attr else {
        return fail(span, missing);
    };
    if attr.name != expected {
        return Err(invalid_attr(attr, type_name));
    }
    Ok(attr)
}
fn validate_value_attr(
    kind: &ValueKind,
    attr: Option<ValueAttr>,
    is_return: bool,
    span: Span,
) -> syn::Result<()> {
    match kind {
        ValueKind::Str => {
            let missing = format!("string {} needs `#[string]`", role(is_return));
            require_attr(attr, "string", "string", span, &missing)?;
        }
        ValueKind::Slice | ValueKind::Vec | ValueKind::Boxed => {
            let attr = require_attr(attr, "buffer", "buffer", span, BUFFER_NEEDS)?;
            let owned = matches!(kind, ValueKind::Vec | ValueKind::Boxed);
            match (owned, is_return, attr.copy) {
                (false, true, _) => fail(span, "borrowed buffer returns unsupported"),
                (true, false, false) => fail(attr.span, "owned buffer args need `#[buffer(copy)]`"),
                (true, true, true) => fail(attr.span, BUFFER_RETURN_COPY),
                (false, false, true) => fail(attr.span, BORROWED_BUFFER_COPY),
                _ => Ok(()),
            }?;
        }
        ValueKind::MutSlice => {
            let attr = require_attr(attr, "buffer", "&mut [u8]", span, MUTABLE_BUFFER_NEEDS)?;
            ensure(!attr.copy, attr.span, MUTABLE_BUFFER_COPY)?;
        }
        ValueKind::JsBuffer => {
            require_attr(attr, "buffer", "JsBuffer", span, JSBUFFER_NEEDS)?;
        }
        ValueKind::Bool | ValueKind::Number { .. } | ValueKind::OpValue | ValueKind::Serde => {}
    }
    Ok(())
}
fn is_u8(ty: &Type) -> bool {
    last_segment(ty).is_some_and(|segment| {
        segment.ident == "u8" && matches!(segment.arguments, PathArguments::None)
    })
}
fn invalid_attr(attr: ValueAttr, type_name: &str) -> Error {
    let message = format!("`#[{}]` is not valid on `{type_name}`", attr.name);
    Error::new(attr.span, message)
}
fn unsupported_type(ty: &Type, is_return: bool) -> Error {
    let message = format!(
        "unsupported op {} type `{}`; use scalars, `#[string]`, `#[bigint]`, `#[buffer]`, or `#[serde]`",
        role(is_return),
        ty.to_token_stream()
    );
    Error::new(ty.span(), message)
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
            matches!(&parsed.inputs[0], OpInput::Value(value) if value.kind == ValueKind::Serde)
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
            "fn op(#[serde] config: MyOpStateConfig, #[serde] meta: my_v8::Config) {}",
        )
        .expect("segment matching must not reject user types containing OpState or v8");
        assert_eq!(parsed.inputs.len(), 2);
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
                if matches!(value.kind, ValueKind::Number { bigint: false })
        ));
    }
}
