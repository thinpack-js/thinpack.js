use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, ArrayExpression, AssignmentOperator, BinaryOperator, BindingPattern, CallExpression,
    Expression, FormalParameters, IdentifierReference, LogicalOperator, ObjectExpression,
    ObjectPropertyKind, Program, PropertyKey, Statement, UnaryOperator,
};
use oxc_semantic::{IsGlobalReference, NodeId, Reference, Scoping, Semantic, SymbolId};
use oxc_span::{GetSpan, Span};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_util::{
    call_argument, factory_return, is_import_meta_url, plain_object_expression, property_key,
    string_literal,
};
use crate::semantic_util::{
    direct_call_arguments, initializer, is_direct_call_callee, is_direct_new_callee,
    is_export_assignment, is_exported, is_function_constructor, is_member_read, is_string_raw_tag,
    literal_source, named_import, referenced_symbol, static_string, uses_arguments,
};

/// Per-module require bindings, browserify wrapper maps, and parameter
/// specifier targets collected in a single `semantic.nodes()` pass.
pub(crate) struct LoadAnalysis<'a> {
    pub(crate) require_bindings: FxHashSet<SymbolId>,
    pub(crate) module_wrapper_requires: FxHashMap<SymbolId, &'a ObjectExpression<'a>>,
    pub(crate) parameter_specifiers: FxHashMap<SymbolId, ParameterArguments<'a>>,
}

pub(crate) fn analyze_loads<'a>(semantic: &Semantic<'a>) -> LoadAnalysis<'a> {
    let nodes = semantic.nodes();
    let scoping = semantic.scoping();
    let mut require_bindings = FxHashSet::default();
    let mut module_wrapper_requires = FxHashMap::default();
    let mut parameter_specifiers = FxHashMap::default();
    let mut method_calls = None;

    for node in nodes.iter() {
        match node.kind() {
            AstKind::ArrayExpression(entry) => {
                if let Some((symbol, dependencies)) =
                    module_wrapper_require(node.id(), entry, semantic)
                {
                    module_wrapper_requires.insert(symbol, dependencies);
                }
            }
            AstKind::CallExpression(call) => {
                collect_umd_require_bindings(call, semantic, &mut require_bindings);
            }
            AstKind::Function(function) => {
                collect_parameter_specifiers(
                    node.id(),
                    &function.params,
                    function.scope_id.get(),
                    semantic,
                    &mut method_calls,
                    &mut parameter_specifiers,
                );
            }
            AstKind::ArrowFunctionExpression(function) => {
                collect_parameter_specifiers(
                    node.id(),
                    &function.params,
                    function.scope_id.get(),
                    semantic,
                    &mut method_calls,
                    &mut parameter_specifiers,
                );
            }
            _ => {}
        }
    }

    require_bindings.extend(scoping.symbol_ids().filter(|&symbol| {
        initializer(symbol, semantic).is_some_and(|init| {
            is_runtime_require(init, semantic)
                || is_create_require_result(init, semantic)
                || is_esbuild_wrapper(init, semantic)
                || is_require_fallback(init)
        })
    }));

    // A stable local alias of a wrapper's `require` follows the same rules as
    // an alias of the runtime `require`.
    let aliases: Vec<_> = scoping
        .symbol_ids()
        .filter_map(|symbol| {
            let Expression::Identifier(identifier) = initializer(symbol, semantic)? else {
                return None;
            };
            let target = referenced_symbol(identifier, scoping)?;
            Some((symbol, *module_wrapper_requires.get(&target)?))
        })
        .collect();
    module_wrapper_requires.extend(aliases);

    LoadAnalysis {
        require_bindings,
        module_wrapper_requires,
        parameter_specifiers,
    }
}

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
fn module_wrapper_require<'a>(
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
        return is_external_dependency_value(&property.value, semantic);
    }
    false
}

/// A dependency-map value that makes browserify's generated local `require`
/// fall back to the outer `require` (`map[specifier] || specifier`).
fn is_external_dependency_value(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(identifier) => {
            identifier.name == "undefined" && identifier.is_global_reference(semantic.scoping())
        }
        Expression::UnaryExpression(unary) => unary.operator == UnaryOperator::Void,
        Expression::NullLiteral(_) => true,
        _ => false,
    }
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
fn is_require_fallback(expression: &Expression<'_>) -> bool {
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
fn collect_umd_require_bindings(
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
        && (is_absent_require_fallback(&branch.alternate, semantic)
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

fn is_absent_require_fallback(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::NullLiteral(_) => true,
        Expression::Identifier(identifier)
            if identifier.name == "undefined"
                && referenced_symbol(identifier, semantic.scoping()).is_none() =>
        {
            true
        }
        Expression::UnaryExpression(unary) => unary.operator == UnaryOperator::Void,
        _ => false,
    }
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

pub(crate) fn is_require_binding(
    identifier: &IdentifierReference<'_>,
    scoping: &Scoping,
    bindings: &FxHashSet<SymbolId>,
) -> bool {
    matches_require_binding(identifier, scoping, |symbol| bindings.contains(&symbol))
}

fn matches_require_binding(
    identifier: &IdentifierReference<'_>,
    scoping: &Scoping,
    matches_alias: impl FnOnce(SymbolId) -> bool,
) -> bool {
    let Some(reference) = identifier.reference_id.get() else {
        return false;
    };
    scoping
        .get_reference(reference)
        .symbol_id()
        .map_or_else(|| identifier.name == "require", matches_alias)
}

/// Whether `expression` is the immutable binding `name` from one of `modules`,
/// either an ES named import, a destructured `require(module)` binding, or a
/// destructured `process.getBuiltinModule(module)` binding.
pub(crate) fn named_binding(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    name: &str,
    modules: &[&str],
) -> bool {
    named_import(expression, semantic, name, modules)
        || destructured_module_binding(expression, semantic, name, modules)
}

fn destructured_module_binding(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    name: &str,
    modules: &[&str],
) -> bool {
    let scoping = semantic.scoping();
    if scoping.root_scope_flags().contains_direct_eval() {
        return false;
    }
    let Some(identifier) = expression.without_parentheses().get_identifier_reference() else {
        return false;
    };
    let Some(symbol) = referenced_symbol(identifier, scoping) else {
        return false;
    };
    if scoping.symbol_is_mutated(symbol) || !scoping.symbol_redeclarations(symbol).is_empty() {
        return false;
    }
    let declaration = semantic.symbol_declaration(symbol);
    let AstKind::VariableDeclarator(declarator) = declaration.kind() else {
        return false;
    };
    let BindingPattern::ObjectPattern(pattern) = &declarator.id else {
        return false;
    };
    let bound = pattern.properties.iter().any(|property| {
        matches!(
            &property.value,
            BindingPattern::BindingIdentifier(binding)
                if binding.symbol_id.get() == Some(symbol)
        ) && property_key(&property.key) == Some(name)
    });
    if !bound {
        return false;
    }
    let Some(init) = declarator.init.as_ref() else {
        return false;
    };
    let Expression::CallExpression(call) = init.without_parentheses() else {
        return false;
    };
    if !is_runtime_require(&call.callee, semantic) && !is_get_builtin_module_callee(&call.callee) {
        return false;
    }
    call.arguments
        .first()
        .and_then(Argument::as_expression)
        .and_then(|argument| static_string(argument, semantic))
        .is_some_and(|specifier| modules.contains(&specifier.as_str()))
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

enum PendingSpecifier<'a, 'e> {
    Expression(&'e Expression<'a>),
    Resolved(SymbolId),
}

pub(crate) fn specifiers<'a>(
    argument: &Expression<'a>,
    semantic: &Semantic<'a>,
    add: impl FnMut(String),
) -> bool {
    specifiers_with(argument, semantic, None, add)
}

/// [`specifiers`] with one static member read replaced by `value`, for a module
/// target kept in a constants object.
pub(crate) fn specifiers_with_member<'a>(
    argument: &Expression<'a>,
    semantic: &Semantic<'a>,
    property: &str,
    value: &str,
    add: impl FnMut(String),
) -> bool {
    specifiers_with(argument, semantic, Some((property, value)), add)
}

fn specifiers_with<'a>(
    argument: &Expression<'a>,
    semantic: &Semantic<'a>,
    member: Option<(&str, &str)>,
    mut add: impl FnMut(String),
) -> bool {
    let argument = argument.without_parentheses();
    let mut pending = vec![PendingSpecifier::Expression(argument)];
    let mut bindings = FxHashMap::default();
    let mut complete = true;
    while let Some(next) = pending.pop() {
        let expression = match next {
            PendingSpecifier::Expression(expression) => expression.without_parentheses(),
            PendingSpecifier::Resolved(symbol) => {
                bindings.insert(symbol, true);
                continue;
            }
        };
        match expression {
            Expression::StringLiteral(literal) => add(super::js_string(literal.value)),
            Expression::StaticMemberExpression(member_expression) => {
                if let Some(value) = static_string(expression, semantic) {
                    add(value);
                } else if member
                    .is_some_and(|(property, _)| member_expression.property.name == property)
                {
                    add(member.expect("the guard checked the member").1.to_owned());
                } else {
                    complete = false;
                }
            }
            Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
                let Some(value) = template.quasis.first().and_then(|quasi| quasi.value.cooked)
                else {
                    complete = false;
                    continue;
                };
                add(super::js_string(value));
            }
            Expression::TaggedTemplateExpression(_) => {
                if let Some(value) = static_string(expression, semantic) {
                    add(value);
                } else {
                    complete = false;
                }
            }
            Expression::ConditionalExpression(branch) => {
                pending.push(PendingSpecifier::Expression(&branch.alternate));
                pending.push(PendingSpecifier::Expression(&branch.consequent));
            }
            Expression::BinaryExpression(binary)
                if binary.operator == BinaryOperator::Addition
                    && let Some(value) = static_string(expression, semantic) =>
            {
                add(value);
            }
            Expression::Identifier(identifier) => {
                let Some(symbol) = referenced_symbol(identifier, semantic.scoping()) else {
                    complete = false;
                    continue;
                };
                match bindings.entry(symbol) {
                    // A binding already on this path makes the candidate set incomplete.
                    Entry::Occupied(entry) => complete &= *entry.get(),
                    Entry::Vacant(entry) => {
                        let Some(init) = initializer(symbol, semantic) else {
                            complete = false;
                            continue;
                        };
                        entry.insert(false);
                        pending.push(PendingSpecifier::Resolved(symbol));
                        pending.push(PendingSpecifier::Expression(init));
                    }
                }
            }
            _ => complete = false,
        }
    }
    complete
}

/// Whether a dynamic module specifier can name a file in the module's own
/// package: a relative path literal, or a path rooted at the module location.
/// A bare identifier or runtime expression can just as well name an external
/// package, so it does not justify scanning the whole dependency package.
pub(crate) fn is_package_local_target(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    local_target(expression, semantic, &mut FxHashSet::default())
}

fn local_target(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    visiting: &mut FxHashSet<SymbolId>,
) -> bool {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => {
            literal.value.as_str().is_some_and(is_relative_prefix)
        }
        Expression::TemplateLiteral(template) => {
            template
                .quasis
                .first()
                .and_then(|quasi| quasi.value.cooked)
                .and_then(oxc_str::JSStr::as_str)
                .is_some_and(is_relative_prefix)
                || template
                    .expressions
                    .iter()
                    .any(|expression| local_target(expression, semantic, visiting))
        }
        Expression::Identifier(identifier) => {
            if matches!(identifier.name.as_str(), "__dirname" | "__filename") {
                return true;
            }
            let Some(symbol) = referenced_symbol(identifier, semantic.scoping()) else {
                return false;
            };
            if !visiting.insert(symbol) {
                return false;
            }
            let local = crate::semantic_util::assigned_values(symbol, semantic)
                .into_iter()
                .any(|value| local_target(value, semantic, visiting));
            visiting.remove(&symbol);
            local
        }
        Expression::StaticMemberExpression(member) => {
            matches!(
                member.object.without_parentheses(),
                Expression::ImportMeta(_)
            ) && matches!(member.property.name.as_str(), "url" | "dirname")
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            local_target(&binary.left, semantic, visiting)
                || local_target(&binary.right, semantic, visiting)
        }
        Expression::CallExpression(call) => {
            let receiver_local = matches!(
                call.callee.without_parentheses(),
                Expression::StaticMemberExpression(member)
                    if local_target(&member.object, semantic, visiting)
            );
            receiver_local
                || call.arguments.iter().any(|argument| {
                    argument
                        .as_expression()
                        .is_some_and(|argument| local_target(argument, semantic, visiting))
                })
        }
        Expression::NewExpression(expression) => expression.arguments.iter().any(|argument| {
            argument
                .as_expression()
                .is_some_and(|argument| local_target(argument, semantic, visiting))
        }),
        Expression::TaggedTemplateExpression(tagged)
            if is_string_raw_tag(&tagged.tag, semantic) =>
        {
            tagged
                .quasi
                .quasis
                .first()
                .is_some_and(|quasi| is_relative_prefix(quasi.value.raw.as_str()))
                || tagged
                    .quasi
                    .expressions
                    .iter()
                    .any(|expression| local_target(expression, semantic, visiting))
        }
        Expression::ConditionalExpression(branch) => {
            local_target(&branch.consequent, semantic, visiting)
                || local_target(&branch.alternate, semantic, visiting)
        }
        Expression::LogicalExpression(logical) => {
            local_target(&logical.left, semantic, visiting)
                || local_target(&logical.right, semantic, visiting)
        }
        Expression::ArrayExpression(array) => array.elements.iter().any(|element| {
            element
                .as_expression()
                .is_some_and(|element| local_target(element, semantic, visiting))
        }),
        _ => false,
    }
}

fn is_relative_prefix(value: &str) -> bool {
    value.starts_with("./") || value.starts_with("../")
}

/// The package a value expression was loaded from.
///
/// Recognizes a direct `require("<package>")`, a stable binding or TypeScript /
/// Babel default-interop wrapper around one, `.default` of that interop
/// namespace, a sequence expression's result, and default, named, or namespace
/// ESM imports. Call results other than `require` and interop wrappers are not
/// module values.
pub(crate) fn module_source<'a>(
    expression: &'a Expression<'a>,
    semantic: &Semantic<'a>,
) -> Option<&'a str> {
    module_source_with(expression, semantic, &mut FxHashSet::default())
}

fn module_source_with<'a>(
    expression: &'a Expression<'a>,
    semantic: &Semantic<'a>,
    visiting: &mut FxHashSet<SymbolId>,
) -> Option<&'a str> {
    match expression.without_parentheses() {
        Expression::CallExpression(call) => {
            if is_runtime_require(&call.callee, semantic) {
                let argument = call.arguments.first()?.as_expression()?;
                return literal_source(argument, semantic);
            }
            if is_get_builtin_module_callee(&call.callee) {
                let argument = call.arguments.first()?.as_expression()?;
                return literal_source(argument, semantic);
            }
            if is_interop_helper(&call.callee) && !call.arguments.is_empty() {
                return module_source_with(
                    call.arguments.first()?.as_expression()?,
                    semantic,
                    visiting,
                );
            }
            None
        }
        Expression::Identifier(identifier) => {
            let symbol = referenced_symbol(identifier, semantic.scoping())?;
            if !visiting.insert(symbol) {
                return None;
            }
            let declaration = semantic.symbol_declaration(symbol);
            let source = match declaration.kind() {
                AstKind::ImportSpecifier(_)
                | AstKind::ImportDefaultSpecifier(_)
                | AstKind::ImportNamespaceSpecifier(_) => {
                    match semantic.nodes().parent_kind(declaration.id()) {
                        AstKind::ImportDeclaration(import) => import.source.value.as_str(),
                        _ => None,
                    }
                }
                _ => module_source_initializer(symbol, semantic)
                    .and_then(|init| module_source_with(init, semantic, visiting)),
            };
            visiting.remove(&symbol);
            source
        }
        Expression::StaticMemberExpression(member) if member.property.name == "default" => {
            module_source_with(&member.object, semantic, visiting)
        }
        Expression::SequenceExpression(sequence) => {
            module_source_with(sequence.expressions.last()?, semantic, visiting)
        }
        _ => None,
    }
}

fn is_get_builtin_module_callee(callee: &Expression<'_>) -> bool {
    matches!(
        callee.without_parentheses(),
        Expression::StaticMemberExpression(member)
            if member.property.name == "getBuiltinModule"
                && matches!(
                    member.object.without_parentheses(),
                    Expression::Identifier(object) if object.name == "process"
                )
    )
}

fn is_interop_helper(callee: &Expression<'_>) -> bool {
    let name = match callee.without_parentheses() {
        Expression::Identifier(identifier) => identifier.name.as_str(),
        Expression::StaticMemberExpression(member) => member.property.name.as_str(),
        _ => return false,
    };
    matches!(
        name,
        "__importDefault"
            | "__importStar"
            | "__toESM"
            | "_interopRequireDefault"
            | "_interopRequireWildcard"
            | "_interop_require_default"
            | "_interop_require_wildcard"
    )
}

/// The initializer of a module-namespace binding, including the common
/// `let path = require("path"); path = __toESM(path, 1);` shape emitted by
/// bundlers, where every write wraps the binding itself in an interop helper
/// instead of replacing the module value.
fn module_source_initializer<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
) -> Option<&'a Expression<'a>> {
    if let Some(init) = initializer(symbol, semantic) {
        return Some(init);
    }
    let AstKind::VariableDeclarator(declaration) = semantic.symbol_declaration(symbol).kind()
    else {
        return None;
    };
    let scoping = semantic.scoping();
    if declaration
        .id
        .get_binding_identifier()
        .and_then(|identifier| identifier.symbol_id.get())
        != Some(symbol)
        || !scoping.symbol_redeclarations(symbol).is_empty()
    {
        return None;
    }
    let init = declaration.init.as_ref()?.without_parentheses();
    let writes_preserve = semantic.symbol_references(symbol).all(|reference| {
        if !reference.is_write() {
            return true;
        }
        let AstKind::AssignmentExpression(assignment) =
            semantic.nodes().parent_kind(reference.node_id())
        else {
            return false;
        };
        assignment.operator == AssignmentOperator::Assign
            && is_interop_helper_wrapping(symbol, &assignment.right, semantic)
    });
    writes_preserve.then_some(init)
}

fn is_interop_helper_wrapping(
    symbol: SymbolId,
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    let Expression::CallExpression(call) = expression.without_parentheses() else {
        return false;
    };
    if !is_interop_helper(&call.callee) {
        return false;
    }
    call.arguments
        .first()
        .and_then(Argument::as_expression)
        .and_then(|argument| argument.without_parentheses().get_identifier_reference())
        .and_then(|identifier| referenced_symbol(identifier, semantic.scoping()))
        == Some(symbol)
}

/// The package-manifest specifiers whose loaded object is used to select a bin.
///
/// The selection is only a member access such as `pkg.bin[binName]` inside a
/// computed `require`/`import` target; reading the manifest for its version alone
/// selects nothing.
pub(crate) fn selected_bins(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    manifests: &FxHashMap<SymbolId, FxHashSet<String>>,
) -> Vec<(String, String)> {
    let mut selected = BTreeSet::new();
    collect_bin_selections(expression, semantic, manifests, &mut selected);
    selected.into_iter().collect()
}

/// The package-manifest specifiers and bin names a single `manifest.bin[name]`
/// or `manifest.bin.name` read selects.
pub(crate) fn selected_bin(
    object: &Expression<'_>,
    name: &str,
    semantic: &Semantic<'_>,
    manifests: &FxHashMap<SymbolId, FxHashSet<String>>,
) -> Vec<(String, String)> {
    let mut selected = BTreeSet::new();
    add_bin_selection(object, name, semantic, manifests, &mut selected);
    selected.into_iter().collect()
}

fn collect_bin_selections(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    manifests: &FxHashMap<SymbolId, FxHashSet<String>>,
    selected: &mut BTreeSet<(String, String)>,
) {
    match expression.without_parentheses() {
        Expression::CallExpression(call) => {
            for argument in &call.arguments {
                if let Some(argument) = argument.as_expression() {
                    collect_bin_selections(argument, semantic, manifests, selected);
                }
            }
        }
        Expression::BinaryExpression(binary) => {
            collect_bin_selections(&binary.left, semantic, manifests, selected);
            collect_bin_selections(&binary.right, semantic, manifests, selected);
        }
        Expression::TemplateLiteral(template) => {
            for expression in &template.expressions {
                collect_bin_selections(expression, semantic, manifests, selected);
            }
        }
        Expression::ConditionalExpression(branch) => {
            collect_bin_selections(&branch.consequent, semantic, manifests, selected);
            collect_bin_selections(&branch.alternate, semantic, manifests, selected);
        }
        Expression::LogicalExpression(logical) => {
            collect_bin_selections(&logical.left, semantic, manifests, selected);
            collect_bin_selections(&logical.right, semantic, manifests, selected);
        }
        Expression::ComputedMemberExpression(member) => {
            if let Expression::StaticMemberExpression(bin) = member.object.without_parentheses()
                && bin.property.name == "bin"
                && let Some(name) = static_string(&member.expression, semantic)
            {
                add_bin_selection(&bin.object, &name, semantic, manifests, selected);
            }
        }
        Expression::StaticMemberExpression(member) => {
            if let Expression::StaticMemberExpression(bin) = member.object.without_parentheses()
                && bin.property.name == "bin"
            {
                add_bin_selection(
                    &bin.object,
                    member.property.name.as_str(),
                    semantic,
                    manifests,
                    selected,
                );
            }
        }
        _ => {}
    }
}

fn add_bin_selection(
    object: &Expression<'_>,
    name: &str,
    semantic: &Semantic<'_>,
    manifests: &FxHashMap<SymbolId, FxHashSet<String>>,
    selected: &mut BTreeSet<(String, String)>,
) {
    let Expression::Identifier(identifier) = object.without_parentheses() else {
        return;
    };
    let Some(symbol) = referenced_symbol(identifier, semantic.scoping()) else {
        return;
    };
    let Some(specifiers) = manifest_specifiers(symbol, semantic, manifests) else {
        return;
    };
    for specifier in specifiers {
        selected.insert((specifier.clone(), name.to_owned()));
    }
}

/// The manifest a binding was loaded from, either directly or through
/// `const pkg = require(pkgPath)`.
fn manifest_specifiers<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'_>,
    manifests: &'a FxHashMap<SymbolId, FxHashSet<String>>,
) -> Option<&'a FxHashSet<String>> {
    if let Some(specifiers) = manifests.get(&symbol) {
        return Some(specifiers);
    }
    let Expression::CallExpression(call) = initializer(symbol, semantic)? else {
        return None;
    };
    if !is_runtime_require(&call.callee, semantic) {
        return None;
    }
    let Expression::Identifier(identifier) = call
        .arguments
        .first()?
        .as_expression()?
        .without_parentheses()
    else {
        return None;
    };
    let manifest = referenced_symbol(identifier, semantic.scoping())?;
    manifests.get(&manifest)
}

pub(crate) fn is_runtime_require(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    expression
        .without_parentheses()
        .get_identifier_reference()
        .is_some_and(|identifier| is_runtime_require_reference(identifier, semantic))
}

fn is_runtime_require_reference(
    identifier: &IdentifierReference<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    identifier.name == "require"
        && matches_require_binding(identifier, semantic.scoping(), |symbol| {
            initializer(symbol, semantic)
                .is_some_and(|init| is_create_require_result(init, semantic))
        })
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
fn is_create_require_result(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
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

fn is_esbuild_wrapper(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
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

/// The call-site expressions a same-file function or class method passes for a
/// parameter that it uses as a module specifier.
///
/// A wrapper such as `load(module) { return require(module) }` hides its target
/// from the analyzer, but each direct call in this module still names one. Only
/// the parameter's own references are inspected: the parameter has to be passed
/// unchanged (no default, destructuring, write, or alias) to a module-load
/// argument, and every collected expression comes from a direct call of the
/// function. `confined` says whether the wrapper itself can only be called from
/// this module; an escaping wrapper keeps the dynamic diagnostic even though its
/// internal calls still contribute candidates.
#[derive(Clone)]
pub(crate) struct ParameterArguments<'a> {
    pub(crate) arguments: Vec<&'a Expression<'a>>,
    pub(crate) confined: bool,
}

fn collect_parameter_specifiers<'a>(
    node_id: NodeId,
    formal: &'a FormalParameters<'a>,
    scope: Option<oxc_semantic::ScopeId>,
    semantic: &Semantic<'a>,
    method_calls: &mut Option<MethodCalls<'a>>,
    targets: &mut FxHashMap<SymbolId, ParameterArguments<'a>>,
) {
    if scope.is_some_and(|scope| semantic.scoping().scope_flags(scope).contains_direct_eval()) {
        return;
    }
    let mut confined_scope = None;
    for (index, parameter) in formal.items.iter().enumerate() {
        if parameter.initializer.is_some() {
            continue;
        }
        let BindingPattern::BindingIdentifier(binding) = &parameter.pattern else {
            continue;
        };
        let Some(symbol) = binding.symbol_id.get() else {
            continue;
        };
        if semantic.scoping().symbol_is_mutated(symbol)
            || !semantic
                .symbol_references(symbol)
                .any(|reference| is_module_load_reference(reference, semantic))
        {
            continue;
        }
        let confined_scope =
            *confined_scope.get_or_insert_with(|| !uses_arguments(node_id, semantic));
        let (arguments, confined) =
            function_arguments(node_id, index, semantic, confined_scope, method_calls);
        if !arguments.is_empty() {
            targets.insert(
                symbol,
                ParameterArguments {
                    arguments,
                    confined,
                },
            );
        }
    }
}

fn is_module_load_reference(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let span = nodes.get_node(reference.node_id()).kind().span();
    match nodes.parent_kind(reference.node_id()) {
        AstKind::CallExpression(call) => {
            call.arguments.first().is_some_and(|argument| {
                argument
                    .as_expression()
                    .is_some_and(|argument| argument.without_parentheses().span() == span)
            }) && module_load_callee(&call.callee, semantic, |identifier| {
                is_runtime_require_reference(identifier, semantic)
            })
            .is_some()
        }
        AstKind::ImportExpression(expression) => {
            expression.source.without_parentheses().span() == span
        }
        _ => false,
    }
}

#[derive(Debug)]
pub(crate) enum ModuleLoadCallee<'a> {
    Require(&'a str),
    RequireResolve(&'a str),
    CreateRequire,
    CreateRequireResolve,
    ImportMetaResolve,
    ModuleRequire,
    GetBuiltinModule,
}

pub(crate) fn module_load_callee<'a>(
    callee: &Expression<'a>,
    semantic: &Semantic<'_>,
    is_require: impl Fn(&IdentifierReference<'_>) -> bool,
) -> Option<ModuleLoadCallee<'a>> {
    match callee.without_parentheses() {
        Expression::Identifier(identifier) if is_require(identifier) => {
            Some(ModuleLoadCallee::Require(identifier.name.as_str()))
        }
        Expression::CallExpression(call) if is_importer_require_call(call, semantic) => {
            Some(ModuleLoadCallee::CreateRequire)
        }
        Expression::StaticMemberExpression(member) => match &member.object {
            Expression::ImportMeta(_) if member.property.name == "resolve" => {
                Some(ModuleLoadCallee::ImportMetaResolve)
            }
            Expression::CallExpression(call)
                if member.property.name == "resolve"
                    && is_importer_require_call(call, semantic) =>
            {
                Some(ModuleLoadCallee::CreateRequireResolve)
            }
            Expression::Identifier(object) => {
                match (object.name.as_str(), member.property.name.as_str()) {
                    (name, "resolve") if is_require(object) => {
                        Some(ModuleLoadCallee::RequireResolve(name))
                    }
                    ("module", "require") => Some(ModuleLoadCallee::ModuleRequire),
                    ("process", "getBuiltinModule") => Some(ModuleLoadCallee::GetBuiltinModule),
                    _ => None,
                }
            }
            _ => None,
        },
        _ => None,
    }
}

/// The argument expressions every direct call of the function at `node_id`
/// supplies at `index`, and whether the wrapper is confined to those calls.
fn function_arguments<'a>(
    node_id: NodeId,
    index: usize,
    semantic: &Semantic<'a>,
    confined_scope: bool,
    method_calls: &mut Option<MethodCalls<'a>>,
) -> (Vec<&'a Expression<'a>>, bool) {
    let nodes = semantic.nodes();
    let function = nodes.get_node(node_id);
    if let AstKind::MethodDefinition(method) = nodes.parent_kind(node_id) {
        let class_body = nodes.parent_node(method.node_id.get());
        let (Some(name), AstKind::ClassBody(body)) = (property_key(&method.key), class_body.kind())
        else {
            return (Vec::new(), false);
        };
        let calls = method_calls.get_or_insert_with(|| index_method_calls(semantic));
        let arguments = calls
            .range((name, body.span.start)..=(name, body.span.end))
            .filter(|(_, call)| call.span.end <= body.span.end)
            .filter_map(|(_, call)| call_argument(call, index))
            .collect();
        return (
            arguments,
            confined_scope && method_confined(nodes.parent_id(class_body.id()), semantic),
        );
    }
    let symbol = match function.kind() {
        AstKind::Function(function) => {
            let binding = match nodes.parent_kind(node_id) {
                AstKind::VariableDeclarator(declaration) => declaration
                    .id
                    .get_binding_identifier()
                    .and_then(|identifier| identifier.symbol_id.get()),
                _ => function.id.as_ref().and_then(|id| id.symbol_id.get()),
            };
            let Some(symbol) = binding else {
                return (Vec::new(), false);
            };
            symbol
        }
        AstKind::ArrowFunctionExpression(_) => {
            let AstKind::VariableDeclarator(declaration) = nodes.parent_kind(node_id) else {
                return (Vec::new(), false);
            };
            let Some(symbol) = declaration
                .id
                .get_binding_identifier()
                .and_then(|identifier| identifier.symbol_id.get())
            else {
                return (Vec::new(), false);
            };
            symbol
        }
        _ => return (Vec::new(), false),
    };
    (
        direct_call_arguments(symbol, index, semantic),
        confined_scope && function_confined(symbol, semantic),
    )
}

fn function_confined(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    let scoping = semantic.scoping();
    !is_exported(symbol, semantic)
        && !scoping.symbol_is_mutated(symbol)
        && scoping.symbol_redeclarations(symbol).is_empty()
        && semantic
            .symbol_references(symbol)
            .all(|reference| is_direct_call_callee(reference, semantic))
}

/// Whether a class method can only be called through `this.<name>` in this
/// module. An exported class, a subclass, a reassigned binding, or a class
/// passed as a value can dispatch the method to another implementation.
fn method_confined(class_id: NodeId, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    if matches!(
        nodes.parent_kind(class_id),
        AstKind::ExportDeclaration(_) | AstKind::ExportDefaultDeclaration(_)
    ) {
        return false;
    }
    let AstKind::Class(class) = nodes.kind(class_id) else {
        return false;
    };
    let symbol = class
        .id
        .as_ref()
        .and_then(|id| id.symbol_id.get())
        .or_else(|| {
            let AstKind::VariableDeclarator(declaration) = nodes.parent_kind(class_id) else {
                return None;
            };
            declaration
                .id
                .get_binding_identifier()
                .and_then(|identifier| identifier.symbol_id.get())
        });
    let Some(symbol) = symbol else {
        return false;
    };
    let scoping = semantic.scoping();
    if scoping.symbol_is_mutated(symbol) || !scoping.symbol_redeclarations(symbol).is_empty() {
        return false;
    }
    semantic.symbol_references(symbol).all(|reference| {
        !is_export_assignment(reference, semantic)
            && (is_direct_new_callee(reference, semantic) || is_member_read(reference, semantic))
    })
}

type MethodCalls<'a> = BTreeMap<(&'a str, u32), &'a CallExpression<'a>>;

/// Index `this.<method>(...)` calls by name and position so a class body can
/// retrieve its calls with a range lookup.
fn index_method_calls<'a>(semantic: &Semantic<'a>) -> MethodCalls<'a> {
    semantic
        .nodes()
        .iter()
        .filter_map(|node| {
            let AstKind::CallExpression(call) = node.kind() else {
                return None;
            };
            let Expression::StaticMemberExpression(member) = call.callee.without_parentheses()
            else {
                return None;
            };
            matches!(
                member.object.without_parentheses(),
                Expression::ThisExpression(_)
            )
            .then_some(((member.property.name.as_str(), call.span.start), call))
        })
        .collect()
}
