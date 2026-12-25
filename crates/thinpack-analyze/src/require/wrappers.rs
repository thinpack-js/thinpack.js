//! Detection of bundler, UMD, `createRequire`, `import-lazy`, and
//! `new Function("...", "return import(...)")` module-loading wrappers.

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, ArrayExpression, BinaryOperator, BindingPattern, CallExpression, Expression,
    FormalParameters, LogicalOperator, ObjectExpression, ObjectPropertyKind, Program, PropertyKey,
    Statement, UnaryOperator,
};
use oxc_semantic::{NodeId, Semantic, SymbolId};
use oxc_span::{GetSpan, Span};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{is_runtime_require, is_runtime_require_reference, module_source};
use crate::ast_util::{
    call_argument, factory_return, is_import_meta_url, plain_object_expression, property_key,
    string_literal,
};
use crate::semantic_util::{
    direct_call_arguments, initializer, is_direct_call_callee, is_exported,
    is_function_constructor, is_nullish, named_import, referenced_symbol,
};

fn wrapper_params<'a>(expression: &'a Expression<'a>) -> Option<&'a FormalParameters<'a>> {
    match expression.without_parentheses() {
        Expression::FunctionExpression(wrapper) if !wrapper.r#async && !wrapper.generator => {
            Some(&wrapper.params)
        }
        Expression::ArrowFunctionExpression(wrapper) if !wrapper.r#async => Some(&wrapper.params),
        _ => None,
    }
}

/// Dependency map entry of a browserify-style module wrapper:
/// `[function (require, module, exports) { ... }, { "./dep": 2, "fs": undefined }]`.
pub(super) fn module_wrapper_require<'a>(
    node_id: NodeId,
    entry: &'a ArrayExpression<'a>,
    semantic: &Semantic<'a>,
) -> Option<(SymbolId, &'a ObjectExpression<'a>)> {
    let nodes = semantic.nodes();
    let scoping = semantic.scoping();
    let AstKind::ObjectProperty(property) = nodes.parent_kind(node_id) else {
        return None;
    };
    if entry.elements.len() != 2 || !is_module_table_key(&property.key) {
        return None;
    }
    let first = entry.elements[0].as_expression()?;
    let second = entry.elements[1].as_expression()?;
    let params = wrapper_params(first)?;
    let parameter = params.items.first()?;
    if parameter.initializer.is_some() {
        return None;
    }
    let BindingPattern::BindingIdentifier(binding) = &parameter.pattern else {
        return None;
    };
    if binding.name != "require" {
        return None;
    }
    let symbol = binding.symbol_id.get()?;
    let Expression::ObjectExpression(dependencies) = second.without_parentheses() else {
        return None;
    };
    let dependencies = &**dependencies;
    if !plain_object_expression(dependencies)
        || scoping.symbol_is_mutated(symbol)
        || !scoping.symbol_redeclarations(symbol).is_empty()
    {
        return None;
    }
    Some((symbol, dependencies))
}

/// Browserify's module table keys are numeric module IDs.
fn is_module_table_key(key: &PropertyKey<'_>) -> bool {
    match key {
        PropertyKey::StaticNumericLiteral(_) => true,
        PropertyKey::StaticStringLiteral(literal) => literal.value.as_str().is_some_and(|value| {
            !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
        }),
        _ => false,
    }
}

/// Whether a literal specifier called through a browserify-style module wrapper
/// is forwarded to the host module's `require` rather than loaded from the
/// bundle's own module table.
pub(crate) fn module_wrapper_external_specifier(
    dependencies: &ObjectExpression<'_>,
    specifier: &str,
    semantic: &Semantic<'_>,
) -> bool {
    for entry in &dependencies.properties {
        let ObjectPropertyKind::ObjectProperty(property) = entry else {
            return false;
        };
        let Some(key) = property_key(&property.key) else {
            return false;
        };
        if key != specifier {
            continue;
        }
        return is_nullish(&property.value, semantic);
    }
    false
}

/// Bindings created by the `import-lazy` factory around the runtime `require`,
/// such as `const importLazy = require('import-lazy')(require)`. Calling such a
/// binding with a literal specifier is a deferred `require` of that module.
pub(crate) fn lazy_require_bindings(semantic: &Semantic<'_>) -> FxHashSet<SymbolId> {
    semantic
        .scoping()
        .symbol_ids()
        .filter(|&symbol| {
            initializer(symbol, semantic)
                .is_some_and(|init| is_lazy_require_factory(init, semantic))
        })
        .collect()
}

fn is_lazy_require_factory(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::CallExpression(call) = expression.without_parentheses() else {
        return false;
    };
    let Expression::CallExpression(factory) = call.callee.without_parentheses() else {
        return false;
    };
    let Expression::Identifier(require_identifier) = factory.callee.without_parentheses() else {
        return false;
    };
    if !is_runtime_require_reference(require_identifier, semantic) {
        return false;
    }
    let Some(Expression::StringLiteral(specifier)) = factory
        .arguments
        .first()
        .and_then(Argument::as_expression)
        .map(Expression::without_parentheses)
    else {
        return false;
    };
    if specifier.value.as_str() != Some("import-lazy") {
        return false;
    }
    call.arguments
        .first()
        .and_then(Argument::as_expression)
        .is_some_and(|argument| is_runtime_require(argument, semantic))
}

/// `var require = require || fallback` guards seen in old `CommonJS` bundles
/// (such as JSV's `jsv.js`): the initializer keeps the real wrapper `require`
/// when one is present, so its literal calls remain module dependencies.
pub(super) fn is_require_fallback(expression: &Expression<'_>) -> bool {
    let Expression::LogicalExpression(logical) = expression.without_parentheses() else {
        return false;
    };
    if logical.operator != LogicalOperator::Or {
        return false;
    }
    matches!(
        logical.left.without_parentheses(),
        Expression::Identifier(identifier) if identifier.name == "require"
    )
}

/// Parameters of an inline wrapper or factory function that receive the
/// `CommonJS` runtime `require`, covering both UMD IIFEs and TypeScript's
/// `factory(require, exports)` wrappers.
pub(super) fn collect_umd_require_bindings(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
    bindings: &mut FxHashSet<SymbolId>,
) {
    let Some(params) = wrapper_params(&call.callee) else {
        return;
    };
    for (index, parameter) in params.items.iter().enumerate() {
        if parameter.initializer.is_some() {
            continue;
        }
        let BindingPattern::BindingIdentifier(binding) = &parameter.pattern else {
            continue;
        };
        let Some(symbol) = binding.symbol_id.get() else {
            continue;
        };
        let Some(argument) = call_argument(call, index) else {
            continue;
        };
        // Direct UMD wrapper: `(function (require, ...) { ... })(typeof require === ... ? require : null)`
        if wrapper_require_parameter_is_stable(symbol, semantic)
            && (is_conditional_runtime_require(argument, semantic)
                || is_runtime_require(argument, semantic))
        {
            bindings.insert(symbol);
        }
        // Factory UMD wrapper: `(function (factory) { factory(require, exports); })(function (require, exports) { ... })`
        if semantic.scoping().symbol_is_mutated(symbol) {
            continue;
        }
        let Some(factory_params) = wrapper_params(argument) else {
            continue;
        };
        for (factory_index, factory_parameter) in factory_params.items.iter().enumerate() {
            if factory_parameter.initializer.is_some() {
                continue;
            }
            let BindingPattern::BindingIdentifier(binding) = &factory_parameter.pattern else {
                continue;
            };
            let Some(factory_parameter) = binding.symbol_id.get() else {
                continue;
            };
            if semantic.scoping().symbol_is_mutated(factory_parameter) {
                continue;
            }
            let arguments = direct_call_arguments(symbol, factory_index, semantic);
            if !arguments.is_empty()
                && arguments
                    .iter()
                    .all(|argument| is_runtime_require(argument, semantic))
            {
                bindings.insert(factory_parameter);
            }
        }
    }
}

/// The wrapper parameter may only be reassigned in a guarded `if (!require)`
/// fallback, as in minimatch 0.2: the real runtime `require` is truthy, so the
/// fallback branch cannot replace it.
fn wrapper_require_parameter_is_stable(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    if !semantic.scoping().symbol_redeclarations(symbol).is_empty() {
        return false;
    }
    let nodes = semantic.nodes();
    let mut has_guardable_write = false;
    for reference in semantic.symbol_references(symbol) {
        if !reference.is_write() {
            continue;
        }
        has_guardable_write = true;
        let span = nodes.get_node(reference.node_id()).kind().span();
        let guarded = nodes
            .ancestors(reference.node_id())
            .take_while(|node| {
                !matches!(
                    node.kind(),
                    AstKind::Function(_) | AstKind::ArrowFunctionExpression(_)
                )
            })
            .any(|node| match node.kind() {
                AstKind::IfStatement(statement) => {
                    is_negated_symbol_test(&statement.test, symbol, semantic)
                        && statement.consequent.span().contains_inclusive(span)
                }
                _ => false,
            });
        if !guarded {
            return false;
        }
    }
    !semantic.scoping().symbol_is_mutated(symbol) || has_guardable_write
}

fn is_negated_symbol_test(
    expression: &Expression<'_>,
    symbol: SymbolId,
    semantic: &Semantic<'_>,
) -> bool {
    let Expression::UnaryExpression(unary) = expression.without_parentheses() else {
        return false;
    };
    unary.operator == UnaryOperator::LogicalNot
        && unary
            .argument
            .without_parentheses()
            .get_identifier_reference()
            .and_then(|identifier| referenced_symbol(identifier, semantic.scoping()))
            == Some(symbol)
}

/// `typeof require === "function" ? require : null` (and the equivalent
/// `typeof require !== "undefined"` / minified `typeof require < "u"` guards)
/// receives the module wrapper's real `require` in `CommonJS` contexts.
fn is_conditional_runtime_require(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::ConditionalExpression(branch) = expression.without_parentheses() else {
        return false;
    };
    let Expression::BinaryExpression(test) = branch.test.without_parentheses() else {
        return false;
    };
    let Expression::UnaryExpression(typeof_require) = test.left.without_parentheses() else {
        return false;
    };
    let Expression::StringLiteral(right) = test.right.without_parentheses() else {
        return false;
    };
    typeof_require.operator.is_typeof()
        && is_runtime_require(&typeof_require.argument, semantic)
        && is_runtime_require(&branch.consequent, semantic)
        && (is_nullish(&branch.alternate, semantic)
            || is_runtime_require(&branch.alternate, semantic))
        && matches!(
            (test.operator, right.value.as_str()),
            (
                BinaryOperator::StrictEquality | BinaryOperator::Equality,
                Some("function")
            ) | (
                BinaryOperator::StrictInequality | BinaryOperator::Inequality,
                Some("undefined")
            ) | (BinaryOperator::LessThan, Some("u"))
        )
}

pub(crate) fn exported_require_wrappers(
    program: &Program<'_>,
    semantic: &Semantic<'_>,
) -> FxHashSet<String> {
    let scoping = semantic.scoping();
    if scoping.root_scope_flags().contains_direct_eval() {
        return FxHashSet::default();
    }
    let is_wrapper = |symbol| {
        initializer(symbol, semantic).is_some_and(|init| {
            is_create_require_result(init, semantic) || is_esbuild_wrapper(init, semantic)
        })
    };
    let mut names = FxHashSet::default();
    for statement in &program.body {
        match statement {
            Statement::ExportNamedDeclaration(export) => {
                for specifier in &export.specifiers {
                    if scoping
                        .get_root_binding(specifier.local.name().into())
                        .is_some_and(is_wrapper)
                    {
                        names.insert(specifier.exported.name().to_string());
                    }
                }
            }
            Statement::ExportDeclaration(export) => {
                if let oxc_ast::ast::Declaration::VariableDeclaration(declaration) =
                    &export.declaration
                {
                    for item in &declaration.declarations {
                        if let Some(binding) = item.id.get_binding_identifier()
                            && binding.symbol_id.get().is_some_and(is_wrapper)
                        {
                            names.insert(binding.name.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    names
}

fn is_create_require_call(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::CallExpression(call) = expression else {
        return false;
    };
    is_create_require(&call.callee, semantic)
}

/// Whether `expression` evaluates to a `createRequire` function for this
/// module: a direct `createRequire(<base>)` call, or a zero-argument factory
/// that returns one, as esbuild emits
/// `(() => createRequire(import.meta.url))()`.
pub(super) fn is_create_require_result(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    if is_create_require_call(expression, semantic) {
        return true;
    }
    let Expression::CallExpression(call) = expression.without_parentheses() else {
        return false;
    };
    if !call.arguments.is_empty() {
        return false;
    }
    let Some(returned) = factory_return(call.callee.without_parentheses()) else {
        return false;
    };
    is_create_require_call(returned.without_parentheses(), semantic)
}

/// Whether `callee` is `createRequire` from `node:module`, either imported as
/// a named binding or read from an awaited dynamic import:
/// `(await import('node:module')).createRequire`.
fn is_create_require(callee: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    if named_import(
        callee,
        semantic,
        "createRequire",
        &["node:module", "module"],
    ) {
        return true;
    }
    let Expression::StaticMemberExpression(member) = callee.without_parentheses() else {
        return false;
    };
    if member.property.name != "createRequire" {
        return false;
    }
    if matches!(
        module_source(&member.object, semantic),
        Some("node:module" | "module")
    ) {
        return true;
    }
    let Expression::AwaitExpression(awaited) = member.object.without_parentheses() else {
        return false;
    };
    let Expression::ImportExpression(import) = awaited.argument.without_parentheses() else {
        return false;
    };
    matches!(
        import.source.without_parentheses(),
        Expression::StringLiteral(literal)
            if matches!(literal.value.as_str(), Some("node:module" | "module"))
    )
}

/// Whether `call` is a direct call of the named `createRequire` import with the
/// importing module's own URL as its base:
/// `createRequire(import.meta.url)(<specifier>)`.
///
/// A relative specifier resolves against the file `createRequire` names, so the
/// call is a dependency edge of this module only when the base is this module's
/// `import.meta.url`. Another base, or a same-name helper, is never a direct
/// require; `importer_url_is_stable` decides whether that URL is provably
/// unchanged.
pub(crate) fn is_importer_require_call(call: &CallExpression<'_>, semantic: &Semantic<'_>) -> bool {
    if !is_create_require(&call.callee, semantic) {
        return false;
    }
    let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
        return false;
    };
    is_import_meta_url(argument)
}

pub(super) fn is_esbuild_wrapper(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::CallExpression(call) = expression else {
        return false;
    };
    let result = match call.callee.without_parentheses() {
        Expression::ArrowFunctionExpression(factory) if !factory.r#async => {
            factory.get_expression()
        }
        Expression::FunctionExpression(factory) if !factory.r#async && !factory.generator => {
            match factory.body.as_ref().map(|body| body.statements.as_slice()) {
                Some([Statement::ReturnStatement(statement)]) => statement.argument.as_ref(),
                _ => None,
            }
        }
        _ => None,
    };
    let Some(result) = result else {
        return false;
    };
    let Expression::ConditionalExpression(branch) = result.without_parentheses() else {
        return false;
    };
    let Expression::BinaryExpression(test) = branch.test.without_parentheses() else {
        return false;
    };
    let Expression::UnaryExpression(left) = test.left.without_parentheses() else {
        return false;
    };
    let Expression::StringLiteral(right) = test.right.without_parentheses() else {
        return false;
    };
    // esbuild minifies `typeof require !== "undefined"` to `typeof require < "u"`.
    left.operator.is_typeof()
        && matches!(
            (test.operator, right.value.as_str()),
            (BinaryOperator::StrictInequality, Some("undefined"))
                | (BinaryOperator::LessThan, Some("u"))
        )
        && is_runtime_require(&left.argument, semantic)
        && is_runtime_require(&branch.consequent, semantic)
}

/// The argument index a `Function`-built import factory reads its specifier from.
///
/// `new Function("module", "return import(module)")` creates a function that imports
/// its argument in the module that created it, so a literal call names a module the
/// analyzer can follow. Only the literal body `return import(<parameter>)` is
/// recognized; nothing in it is evaluated.
pub(crate) fn late_import(
    callee: &Expression<'_>,
    arguments: &[Argument<'_>],
    semantic: &Semantic<'_>,
) -> Option<usize> {
    if !is_function_constructor(callee, semantic) {
        return None;
    }
    let (body, parameters) = arguments.split_last()?;
    let body = string_literal(body.as_expression()?)?;
    let body = body.trim();
    let body = body.strip_suffix(';').unwrap_or(body);
    let target = body.strip_prefix("return import(")?.strip_suffix(')')?;
    let mut index = 0;
    let mut matched = None;
    for argument in parameters {
        let parameter = string_literal(argument.as_expression()?)?;
        for name in parameter.split(',').map(str::trim) {
            if matched.is_none() && name == target {
                matched = Some(index);
            }
            index += 1;
        }
    }
    matched
}

/// A stable binding created by a `Function`-built import factory.
pub(crate) struct LateImport {
    /// The argument index the factory body imports.
    pub(crate) argument: usize,
    /// The constructor expression, so its generic warning can be suppressed.
    pub(crate) span: Span,
}

/// The stable bindings (`const load = new Function(...)`) that late-import their
/// argument, with the argument index the body reads.
pub(crate) fn late_import_bindings(semantic: &Semantic<'_>) -> FxHashMap<SymbolId, LateImport> {
    semantic
        .scoping()
        .symbol_ids()
        .filter_map(|symbol| {
            // An exported binding can be called from a module this walk cannot see,
            // so keep its construction warning instead of treating it as handled. Only
            // a directly exported declaration qualifies; a factory inside an exported
            // function stays local to its own call graph.
            if is_exported(symbol, semantic) {
                return None;
            }
            let (argument, span) = match initializer(symbol, semantic)? {
                Expression::NewExpression(expression) => (
                    late_import(&expression.callee, &expression.arguments, semantic)?,
                    expression.span,
                ),
                Expression::CallExpression(call) => (
                    late_import(&call.callee, &call.arguments, semantic)?,
                    call.span,
                ),
                _ => return None,
            };
            if !semantic
                .symbol_references(symbol)
                .all(|reference| is_direct_call_callee(reference, semantic))
            {
                return None;
            }
            Some((symbol, LateImport { argument, span }))
        })
        .collect()
}
