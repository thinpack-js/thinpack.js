//! Detection of ECMA-402 locale-sensitive prototype method calls
//! (`toLocaleString`, `toLocaleDateString`, `toLocaleTimeString`, `localeCompare`).

use oxc_ast::AstKind;
use oxc_ast::ast::{Argument, CallExpression, Expression};

use crate::ast_util;
use crate::eval::{Evaluator, ParamMode, semantic};

/// Extracts the locale-sensitive method name when `call` plausibly invokes an
/// ECMA-402 built-in (`toLocale*` or `localeCompare`).
pub(super) fn locale_method_call<'a>(
    call: &CallExpression<'a>,
    eval: &mut Evaluator<'a, '_>,
) -> Option<&'static str> {
    if call.arguments.is_empty() {
        return None;
    }
    let (receiver, method) = callee_locale_method(&call.callee)?;
    if is_non_intl_receiver(receiver, method, eval) {
        return None;
    }
    let uses_intl = if method == "localeCompare" {
        call.arguments.iter().any(|arg| {
            arg.as_expression()
                .is_none_or(|expr| !semantic::is_undefined(expr, eval.semantic()))
        })
    } else {
        arguments_plausibly_use_intl(call, eval)
    };
    uses_intl.then_some(method)
}

fn callee_locale_method<'a, 'b>(
    callee: &'b Expression<'a>,
) -> Option<(&'b Expression<'a>, &'static str)> {
    let (object, name) = match callee.without_parentheses() {
        Expression::StaticMemberExpression(m) => (&m.object, m.property.name.as_str()),
        Expression::ComputedMemberExpression(m) => {
            (&m.object, ast_util::literal_string(&m.expression)?)
        }
        _ => return None,
    };
    let method = match name {
        "toLocaleString" => "toLocaleString",
        "toLocaleDateString" => "toLocaleDateString",
        "toLocaleTimeString" => "toLocaleTimeString",
        "localeCompare" => "localeCompare",
        _ => return None,
    };
    Some((object.without_parentheses(), method))
}

fn is_non_intl_receiver<'a>(
    expression: &Expression<'a>,
    method: &str,
    eval: &Evaluator<'a, '_>,
) -> bool {
    let semantic = eval.semantic();
    let resolved = match expression.without_parentheses() {
        Expression::Identifier(id) => semantic::referenced_symbol(id, semantic.scoping())
            .and_then(|sym| semantic::initializer(sym, semantic))
            .unwrap_or(expression),
        other => other,
    };
    match resolved.without_parentheses() {
        Expression::ObjectExpression(_)
        | Expression::FunctionExpression(_)
        | Expression::ArrowFunctionExpression(_)
        | Expression::ClassExpression(_)
        | Expression::RegExpLiteral(_)
        | Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_) => true,
        Expression::StringLiteral(_) | Expression::TemplateLiteral(_) => method != "localeCompare",
        Expression::NewExpression(new_expr) => matches!(
            new_expr.callee.without_parentheses(),
            Expression::Identifier(id)
                if semantic::referenced_symbol(id, semantic.scoping())
                    .is_some_and(|sym| matches!(semantic.symbol_declaration(sym).kind(), AstKind::Class(_)))
        ),
        _ => false,
    }
}

fn arguments_plausibly_use_intl<'a>(
    call: &CallExpression<'a>,
    eval: &mut Evaluator<'a, '_>,
) -> bool {
    if call
        .arguments
        .iter()
        .any(|arg| matches!(arg, Argument::SpreadElement(_)))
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
            !semantic::is_undefined(expr, eval.semantic())
                && !is_non_locale_literal(expr)
                && !matches!(expr.without_parentheses(), Expression::StringLiteral(_))
        });

    if semantic::is_undefined(first, eval.semantic()) {
        return has_options;
    }
    if is_non_locale_literal(first) {
        return false;
    }
    if let Expression::ArrayExpression(array) = first.without_parentheses() {
        return !array.elements.is_empty() || has_options;
    }
    let locale = eval
        .eval_with_mode(first, ParamMode::None)
        .exact_string()
        .map(str::to_owned);
    locale.is_none_or(|tag| is_plausible_bcp47_locale(&tag))
}

fn is_non_locale_literal(expression: &Expression<'_>) -> bool {
    matches!(
        expression.without_parentheses(),
        Expression::NumericLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::RegExpLiteral(_)
    )
}

/// Checks whether `tag` looks like a BCP 47 locale tag (`en`, `en-US`,
/// `zh-Hans-CN`, `es-419`, `fil-PH`, `en-u-nu-latn`), rejecting arbitrary
/// strings such as `"foo"`, `"foo-bar"`, `"YYYY-MM-DD"`, or `"not a locale"`.
pub(super) fn is_plausible_bcp47_locale(tag: &str) -> bool {
    let alpha = |s: &str| s.bytes().all(|b| b.is_ascii_alphabetic());
    let alnum = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric());
    let mut parts = tag.split('-').peekable();
    let Some(lang) = parts.next().filter(|s| alpha(s)) else {
        return false;
    };
    if parts.peek().is_none() {
        return lang.len() == 2;
    }
    if !(2..=3).contains(&lang.len()) {
        return false;
    }
    // Optional script (4 letters) and region (2 letters or 3 digits).
    parts.next_if(|p| p.len() == 4 && alpha(p));
    parts.next_if(|p| {
        (p.len() == 2 && alpha(p)) || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()))
    });
    // Remaining subtags: variants (5..=8 alnum) or singleton extensions (`u-nu-latn`).
    let ext_sub = |s: &&str| (2..=8).contains(&s.len()) && alnum(s);
    while let Some(part) = parts.next() {
        if part.len() == 1 && alnum(part) && parts.next_if(ext_sub).is_some() {
            while parts.next_if(ext_sub).is_some() {}
        } else if !((5..=8).contains(&part.len()) && alnum(part)) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::is_plausible_bcp47_locale;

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
            "fil-PH",
            "yue-Hant-HK",
        ] {
            assert!(is_plausible_bcp47_locale(valid), "expected valid: {valid}");
        }
        for invalid in [
            "",
            "foo",
            "bar",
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
