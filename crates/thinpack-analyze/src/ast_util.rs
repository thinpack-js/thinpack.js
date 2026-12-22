//! Pure AST shape helpers shared across analyzer passes.

use oxc_ast::ast::{
    ArrowFunctionExpression, AssignmentExpression, AssignmentTarget, BindingPattern,
    CallExpression, Expression, ImportDeclarationSpecifier, ObjectExpression, ObjectPropertyKind,
    Program, PropertyKey, Statement,
};
use oxc_semantic::SymbolId;
use rustc_hash::{FxHashMap, FxHashSet};

/// The callee a call invokes. TypeScript emits `(0, path_1.join)(...)` when it
/// compiles an imported function call to `CommonJS`; the leading literal `0` is
/// inert, so evaluate the final expression exactly like `path_1.join(...)`.
/// Any other sequence keeps its side effects and stays unknown.
pub(crate) fn call_callee<'a, 'b>(callee: &'b Expression<'a>) -> &'b Expression<'a> {
    let callee = callee.without_parentheses();
    if let Expression::SequenceExpression(sequence) = callee
        && let [first, target] = sequence.expressions.as_slice()
        && matches!(
            first.without_parentheses(),
            Expression::NumericLiteral(literal) if literal.value == 0.0
        )
    {
        return target.without_parentheses();
    }
    callee
}

/// The argument at `index`, unless a spread makes the position ambiguous.
pub(crate) fn call_argument<'a>(
    call: &'a CallExpression<'a>,
    index: usize,
) -> Option<&'a Expression<'a>> {
    if call
        .arguments
        .iter()
        .any(|argument| matches!(argument, oxc_ast::ast::Argument::SpreadElement(_)))
    {
        return None;
    }
    call.arguments.get(index)?.as_expression()
}

/// A plain object literal: no spread, methods, accessors, computed keys, duplicate
/// keys, or `__proto__`. The remaining properties have one unambiguous value.
pub(crate) fn plain_object<'a>(expression: &'a Expression<'a>) -> Option<&'a ObjectExpression<'a>> {
    let Expression::ObjectExpression(object) = expression.without_parentheses() else {
        return None;
    };
    plain_object_expression(object).then_some(object)
}

/// [`plain_object`] for the object node itself.
pub(crate) fn plain_object_expression(object: &ObjectExpression<'_>) -> bool {
    let mut keys = FxHashSet::default();
    object.properties.iter().all(|entry| {
        let ObjectPropertyKind::ObjectProperty(property) = entry else {
            return false;
        };
        if property.key.is_computed() {
            return false;
        }
        property_key(&property.key).is_some_and(|key| key != "__proto__" && keys.insert(key))
    })
}

/// The static name of a data property key.
pub(crate) fn property_key<'a>(key: &PropertyKey<'a>) -> Option<&'a str> {
    match key {
        PropertyKey::StaticIdentifier(identifier) => Some(identifier.name.as_str()),
        PropertyKey::StaticStringLiteral(literal) => literal.value.as_str(),
        _ => None,
    }
}

/// A string literal expression, ignoring parentheses.
pub(crate) fn string_literal<'a>(expression: &'a Expression<'a>) -> Option<&'a str> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => literal.value.as_str(),
        _ => None,
    }
}

/// A string literal or expressionless template literal, borrowed from the AST.
pub(crate) fn literal_string<'a>(expression: &'a Expression<'a>) -> Option<&'a str> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => literal.value.as_str(),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
            template.quasis.first()?.value.cooked?.as_str()
        }
        _ => None,
    }
}

/// The expression a zero-argument arrow or function factory returns, when its
/// body is a single expression or a single return statement.
pub(crate) fn factory_return<'a>(expression: &'a Expression<'a>) -> Option<&'a Expression<'a>> {
    match expression {
        Expression::ArrowFunctionExpression(factory)
            if !factory.r#async
                && factory.params.items.is_empty()
                && factory.params.rest.is_none() =>
        {
            if let Some(body) = factory.get_expression() {
                return Some(body);
            }
            let body = factory.get_function_body()?;
            match body.statements.as_slice() {
                [Statement::ReturnStatement(statement)] => statement.argument.as_ref(),
                _ => None,
            }
        }
        Expression::FunctionExpression(factory)
            if !factory.r#async
                && !factory.generator
                && factory.params.items.is_empty()
                && factory.params.rest.is_none() =>
        {
            let body = factory.body.as_ref()?;
            match body.statements.as_slice() {
                [Statement::ReturnStatement(statement)] => statement.argument.as_ref(),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The simple identifier bound at `index`, without a default value.
pub(crate) fn parameter_symbol(
    function: &ArrowFunctionExpression<'_>,
    index: usize,
) -> Option<SymbolId> {
    let parameter = function.params.items.get(index)?;
    if parameter.initializer.is_some() {
        return None;
    }
    let BindingPattern::BindingIdentifier(binding) = &parameter.pattern else {
        return None;
    };
    binding.symbol_id.get()
}

/// Whether `expression` reads `import.meta.url`.
pub(crate) fn is_import_meta_url(expression: &Expression<'_>) -> bool {
    let Expression::StaticMemberExpression(member) = expression.without_parentheses() else {
        return false;
    };
    member.property.name == "url" && matches!(&member.object, Expression::ImportMeta(_))
}

/// Whether `expression` reads `import.meta.dirname`.
pub(crate) fn is_import_meta_dirname(expression: &Expression<'_>) -> bool {
    matches!(
        expression.without_parentheses(),
        Expression::StaticMemberExpression(member)
            if member.property.name == "dirname"
                && matches!(member.object.without_parentheses(), Expression::ImportMeta(_))
    )
}

/// Whether `assignment` writes an `exports`/`module.exports` property.
pub(crate) fn is_export_target(assignment: &AssignmentExpression<'_>) -> bool {
    let AssignmentTarget::StaticMemberExpression(member) = &assignment.left else {
        return false;
    };
    match &member.object {
        Expression::Identifier(object) => {
            (object.name == "module" && member.property.name == "exports")
                || object.name == "exports"
        }
        Expression::StaticMemberExpression(exports) => {
            exports.property.name == "exports"
                && matches!(
                    &exports.object,
                    Expression::Identifier(object) if object.name == "module"
                )
        }
        _ => false,
    }
}

/// Map each named ESM import binding symbol to `(source, imported_name)`.
pub(crate) fn named_imports<'a>(program: &Program<'a>) -> FxHashMap<SymbolId, (&'a str, &'a str)> {
    program
        .body
        .iter()
        .filter_map(|statement| {
            let Statement::ImportDeclaration(import) = statement else {
                return None;
            };
            Some((import.source.value.as_str()?, import.specifiers.as_ref()?))
        })
        .flat_map(|(source, specifiers)| {
            specifiers.iter().filter_map(move |specifier| {
                let ImportDeclarationSpecifier::ImportSpecifier(specifier) = specifier else {
                    return None;
                };
                Some((
                    specifier.local.symbol_id.get()?,
                    (source, specifier.imported.name().as_str()),
                ))
            })
        })
        .collect()
}
