//! Principled detection of ECMA-402 locale-sensitive prototype method calls
//! (`toLocaleString`, `toLocaleDateString`, `toLocaleTimeString`, `localeCompare`).

use oxc_ast::AstKind;
use oxc_ast::ast::{Argument, CallExpression, Expression};
use oxc_semantic::{IsGlobalReference, Semantic, SymbolId};
use rustc_hash::FxHashSet;

use crate::{ast_util, semantic_util};

const MAX_RECEIVER_HOPS: u8 = 4;

/// Built-in constructors whose `toLocaleString` inherits `Object.prototype.toLocaleString`
/// or delegates directly to `toString()` (never invoking ECMA-402 `Intl`).
const NON_INTL_CONSTRUCTORS: &[&str] = &[
    "AbortController",
    "AbortSignal",
    "AggregateError",
    "Boolean",
    "Buffer",
    "Error",
    "EvalError",
    "EventTarget",
    "FormData",
    "Function",
    "Headers",
    "Map",
    "Object",
    "Promise",
    "Proxy",
    "RangeError",
    "ReferenceError",
    "RegExp",
    "Request",
    "Response",
    "Set",
    "String",
    "SyntaxError",
    "TextDecoder",
    "TextEncoder",
    "TypeError",
    "URIError",
    "URL",
    "URLSearchParams",
    "WeakMap",
    "WeakSet",
];

/// Common CLDR/ISO 639-2/3 three-letter bare language tags accepted without subtags.
const KNOWN_THREE_LETTER_LANGUAGES: &[&str] = &[
    "ast", "ceb", "chr", "ckb", "doi", "dsb", "fil", "fur", "gsw", "haw", "hsb", "kab", "kea",
    "kok", "ksh", "lkt", "mai", "mfe", "mni", "pcm", "sah", "sat", "shi", "smn", "tzm", "und",
    "vai", "yue", "zgh",
];

/// Extracts the locale-sensitive method name when `call` plausibly invokes an
/// ECMA-402 built-in (`Number`/`Date`/`BigInt`/`Array`/`TypedArray` `toLocale*`
/// or `String.prototype.localeCompare`).
pub(super) fn locale_method_call(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
) -> Option<&'static str> {
    if call.arguments.is_empty() {
        return None;
    }
    let (receiver, method) = match call.callee.without_parentheses() {
        Expression::StaticMemberExpression(member) => (
            member.object.without_parentheses(),
            match_locale_method(member.property.name.as_str())?,
        ),
        Expression::ComputedMemberExpression(member) => (
            member.object.without_parentheses(),
            match_locale_method(ast_util::literal_string(&member.expression)?)?,
        ),
        _ => return None,
    };

    if is_non_intl_receiver(
        receiver,
        method,
        semantic,
        full_nodes,
        &mut FxHashSet::default(),
        0,
    ) {
        return None;
    }

    if method == "localeCompare" {
        return Some(method);
    }

    if arguments_plausibly_use_intl(call, semantic, full_nodes) {
        Some(method)
    } else {
        None
    }
}

/// Whether `callee` names one of the four locale-sensitive methods (used by
/// `NodeRequirements` to enable `full_nodes` only for files containing such calls).
pub(super) fn is_locale_method_name(callee: &Expression<'_>) -> bool {
    let name = match callee.without_parentheses() {
        Expression::StaticMemberExpression(member) => Some(member.property.name.as_str()),
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression)
        }
        _ => None,
    };
    name.and_then(match_locale_method).is_some()
}

fn match_locale_method(name: &str) -> Option<&'static str> {
    match name {
        "toLocaleString" => Some("toLocaleString"),
        "toLocaleDateString" => Some("toLocaleDateString"),
        "toLocaleTimeString" => Some("toLocaleTimeString"),
        "localeCompare" => Some("localeCompare"),
        _ => None,
    }
}

fn is_non_intl_receiver(
    expression: &Expression<'_>,
    method: &str,
    semantic: &Semantic<'_>,
    full_nodes: bool,
    visiting: &mut FxHashSet<SymbolId>,
    depth: u8,
) -> bool {
    if depth >= MAX_RECEIVER_HOPS {
        return false;
    }
    match expression.without_parentheses() {
        Expression::ObjectExpression(_)
        | Expression::FunctionExpression(_)
        | Expression::ArrowFunctionExpression(_)
        | Expression::ClassExpression(_)
        | Expression::RegExpLiteral(_)
        | Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_) => true,
        Expression::StringLiteral(_)
        | Expression::TemplateLiteral(_)
        | Expression::TaggedTemplateExpression(_) => method != "localeCompare",
        Expression::NumericLiteral(_)
        | Expression::BigIntLiteral(_)
        | Expression::ArrayExpression(_) => method != "toLocaleString",
        Expression::NewExpression(new_expr) => {
            is_non_intl_constructor(&new_expr.callee, method, semantic, full_nodes)
        }
        Expression::CallExpression(call) => is_non_intl_factory_call(call, semantic),
        Expression::Identifier(identifier) => {
            if !full_nodes {
                return false;
            }
            let Some(symbol) = semantic_util::referenced_symbol(identifier, semantic.scoping())
            else {
                return false;
            };
            if !visiting.insert(symbol) {
                return false;
            }
            let excluded = match semantic.symbol_declaration(symbol).kind() {
                AstKind::Function(_) | AstKind::Class(_) => true,
                _ => semantic_util::initializer(symbol, semantic).is_some_and(|init| {
                    is_non_intl_receiver(init, method, semantic, full_nodes, visiting, depth + 1)
                }),
            };
            visiting.remove(&symbol);
            excluded
        }
        _ => false,
    }
}

fn is_non_intl_constructor(
    callee: &Expression<'_>,
    method: &str,
    semantic: &Semantic<'_>,
    full_nodes: bool,
) -> bool {
    let Expression::Identifier(identifier) = callee.without_parentheses() else {
        return false;
    };
    if identifier.is_global_reference(semantic.scoping()) {
        let name = identifier.name.as_str();
        return match method {
            "toLocaleDateString" | "toLocaleTimeString" => name != "Date",
            "localeCompare" => name != "String",
            _ => NON_INTL_CONSTRUCTORS.binary_search(&name).is_ok(),
        };
    }
    if !full_nodes {
        return false;
    }
    let Some(symbol) = semantic_util::referenced_symbol(identifier, semantic.scoping()) else {
        return false;
    };
    match semantic.symbol_declaration(symbol).kind() {
        AstKind::Class(_) | AstKind::Function(_) => true,
        AstKind::VariableDeclarator(decl) => decl.init.as_ref().is_some_and(|init| {
            matches!(
                init.without_parentheses(),
                Expression::ClassExpression(_) | Expression::FunctionExpression(_)
            )
        }),
        _ => false,
    }
}

fn is_non_intl_factory_call(call: &CallExpression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::StaticMemberExpression(member) = call.callee.without_parentheses() else {
        return false;
    };
    let Expression::Identifier(object) = member.object.without_parentheses() else {
        return false;
    };
    if !object.is_global_reference(semantic.scoping()) {
        return false;
    }
    matches!(
        (object.name.as_str(), member.property.name.as_str()),
        ("Object", "create" | "assign" | "fromEntries")
            | (
                "Buffer",
                "from" | "alloc" | "allocUnsafe" | "allocUnsafeSlow" | "concat"
            )
    )
}

fn arguments_plausibly_use_intl(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
) -> bool {
    if call
        .arguments
        .iter()
        .any(|argument| matches!(argument, Argument::SpreadElement(_)))
    {
        return true;
    }
    let Some(first) = call.arguments.first().and_then(Argument::as_expression) else {
        return false;
    };
    let has_options = call
        .arguments
        .get(1)
        .and_then(Argument::as_expression)
        .is_some_and(|expr| {
            !semantic_util::is_undefined(expr, semantic) && !is_non_options_literal(expr)
        });

    if semantic_util::is_undefined(first, semantic) {
        return has_options;
    }
    if is_non_locale_primitive_literal(first) {
        return false;
    }
    if let Some(locale) = static_string_arg(first, semantic, full_nodes) {
        return is_plausible_bcp47_locale(&locale);
    }
    if let Expression::ArrayExpression(array) = first.without_parentheses() {
        if array.elements.is_empty() {
            return has_options;
        }
        let mut all_literal_strings = true;
        let mut any_plausible = false;
        for element in &array.elements {
            let Some(expr) = element.as_expression() else {
                return true;
            };
            if let Some(locale) = static_string_arg(expr, semantic, full_nodes) {
                if is_plausible_bcp47_locale(&locale) {
                    any_plausible = true;
                }
            } else {
                all_literal_strings = false;
                break;
            }
        }
        if all_literal_strings {
            return any_plausible || has_options;
        }
    }
    true
}

fn is_non_options_literal(expression: &Expression<'_>) -> bool {
    matches!(
        expression.without_parentheses(),
        Expression::NumericLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::StringLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::RegExpLiteral(_)
    )
}

fn is_non_locale_primitive_literal(expression: &Expression<'_>) -> bool {
    matches!(
        expression.without_parentheses(),
        Expression::NumericLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::RegExpLiteral(_)
            | Expression::FunctionExpression(_)
            | Expression::ArrowFunctionExpression(_)
    )
}

fn static_string_arg(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
) -> Option<String> {
    if full_nodes {
        semantic_util::static_string(expression, semantic)
    } else {
        ast_util::literal_string(expression).map(str::to_owned)
    }
}

/// Checks whether `tag` is structurally a plausible BCP 47 locale tag
/// (e.g. `en`, `en-US`, `de-DE`, `zh-Hans-CN`, `es-419`, `en-u-nu-latn`),
/// rejecting arbitrary non-locale strings such as `"foo"`, `"bar"`, `"YYYY-MM-DD"`,
/// or `"hello world"`.
pub(super) fn is_plausible_bcp47_locale(tag: &str) -> bool {
    if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    let mut parts = tag.split('-');
    let Some(lang) = parts.next() else {
        return false;
    };
    if !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    let rest: Vec<&str> = parts.collect();
    if rest.is_empty() {
        return match lang.len() {
            2 => true,
            3 => KNOWN_THREE_LETTER_LANGUAGES
                .iter()
                .any(|known| known.eq_ignore_ascii_case(lang)),
            _ => false,
        };
    }
    if !(2..=3).contains(&lang.len()) {
        return false;
    }
    let mut index = 0;
    if let Some(&part) = rest.get(index)
        && part.len() == 4
        && part.bytes().all(|b| b.is_ascii_alphabetic())
    {
        index += 1;
    }
    if let Some(&part) = rest.get(index)
        && ((part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
            || (part.len() == 3 && part.bytes().all(|b| b.is_ascii_digit())))
    {
        index += 1;
    }
    while let Some(&part) = rest.get(index) {
        let is_variant = ((5..=8).contains(&part.len())
            && part.bytes().all(|b| b.is_ascii_alphanumeric()))
            || (part.len() == 4
                && part.as_bytes()[0].is_ascii_digit()
                && part.bytes().all(|b| b.is_ascii_alphanumeric()));
        if !is_variant {
            break;
        }
        index += 1;
    }
    while let Some(&singleton) = rest.get(index) {
        if singleton.len() != 1 || !singleton.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return false;
        }
        index += 1;
        let min_len = if singleton.eq_ignore_ascii_case("x") {
            1
        } else {
            2
        };
        let mut count = 0;
        while let Some(&subtag) = rest.get(index) {
            if subtag.len() == 1 {
                break;
            }
            if !(min_len..=8).contains(&subtag.len())
                || !subtag.bytes().all(|b| b.is_ascii_alphanumeric())
            {
                return false;
            }
            count += 1;
            index += 1;
        }
        if count == 0 {
            return false;
        }
    }
    index == rest.len()
}

#[cfg(test)]
mod tests {
    use super::{NON_INTL_CONSTRUCTORS, is_plausible_bcp47_locale};

    #[test]
    fn non_intl_constructors_table_is_sorted_for_binary_search() {
        assert!(
            NON_INTL_CONSTRUCTORS
                .windows(2)
                .all(|pair| pair[0] < pair[1])
        );
    }

    #[test]
    fn bcp47_locale_classifier_distinguishes_locales_from_arbitrary_strings() {
        for valid in [
            "en",
            "de",
            "fr",
            "zh",
            "ja",
            "en-US",
            "de-DE",
            "zh-Hans-CN",
            "es-419",
            "sr-Cyrl-RS",
            "en-u-nu-latn",
            "en-GB-oxendict",
            "ja-JP-u-ca-japanese",
            "fil",
            "fil-PH",
            "yue-Hant-HK",
            "und",
        ] {
            assert!(is_plausible_bcp47_locale(valid), "expected valid: {valid}");
        }
        for invalid in [
            "",
            "foo",
            "bar",
            "baz",
            "hex",
            "csv",
            "iso",
            "utc",
            "json",
            "hello",
            "custom",
            "foo-bar",
            "hello-world",
            "YYYY-MM-DD",
            "not a locale",
            "en_US",
            "utf-8",
            "123",
            "en-",
            "-US",
            "en-u",
        ] {
            assert!(
                !is_plausible_bcp47_locale(invalid),
                "expected invalid: {invalid}"
            );
        }
    }
}
