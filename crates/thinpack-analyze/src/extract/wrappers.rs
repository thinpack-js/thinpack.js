//! Detection of bundler, UMD, `createRequire`, browserify, and
//! `new Function("...", "return import(...)")` module-loading wrappers.

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, ArrayExpression, AssignmentTarget, BinaryOperator, BindingPattern, CallExpression,
    Expression, FormalParameters, IdentifierReference, LogicalOperator, ObjectExpression,
    ObjectPropertyKind, Program, PropertyKey, Statement, UnaryOperator,
};
use oxc_semantic::{NodeId, Scoping, Semantic, SymbolId};
use oxc_span::{GetSpan, Span};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_util::{
    call_argument, factory_return, is_import_meta_url, literal_string, plain_object_expression,
    property_key, string_literal,
};
use crate::eval::semantic::{
    direct_call_arguments, initializer, is_direct_call_callee, is_exported,
    is_function_constructor, is_nullish, module_source_initializer, named_import,
    referenced_symbol,
};

/// A stable binding created by a `Function`-built import factory.
pub(crate) struct LateImport {
    /// The argument index the factory body imports.
    pub(crate) argument: usize,
    /// The constructor expression span, so its generic warning can be suppressed.
    pub(crate) span: Span,
}

/// Per-module wrapper bindings discovered in one semantic pass before
/// constructing [`crate::eval::Evaluator`].
pub(crate) struct WrapperInfo<'a> {
    pub(crate) require_bindings: FxHashSet<SymbolId>,
    pub(crate) module_wrapper_requires: FxHashMap<SymbolId, &'a ObjectExpression<'a>>,
    pub(crate) late_import_bindings: FxHashMap<SymbolId, LateImport>,
    pub(crate) late_import_factories: FxHashSet<Span>,
    pub(crate) require_addon_assigned: bool,
}

pub(crate) fn analyze_wrappers<'a>(semantic: &Semantic<'a>) -> WrapperInfo<'a> {
    let nodes = semantic.nodes();
    let scoping = semantic.scoping();
    let mut require_bindings = FxHashSet::default();
    let mut module_wrapper_requires = FxHashMap::default();
    let mut require_addon_assigned = false;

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
            AstKind::AssignmentExpression(assignment) if !require_addon_assigned => {
                if let AssignmentTarget::StaticMemberExpression(member) = &assignment.left
                    && member.property.name == "addon"
                    && is_runtime_require(&member.object, semantic)
                    && static_require_source(&assignment.right, semantic) == Some("require-addon")
                {
                    require_addon_assigned = true;
                }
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

    // Stable local aliases of a browserify wrapper's `require`.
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

    let late_import_bindings = late_import_bindings(semantic);
    let late_import_factories = late_import_bindings
        .values()
        .map(|entry| entry.span)
        .collect();

    WrapperInfo {
        require_bindings,
        module_wrapper_requires,
        late_import_bindings,
        late_import_factories,
        require_addon_assigned,
    }
}

pub(crate) fn is_require_binding(
    identifier: &IdentifierReference<'_>,
    scoping: &Scoping,
    bindings: &FxHashSet<SymbolId>,
) -> bool {
    let Some(reference) = identifier.reference_id.get() else {
        return false;
    };
    scoping.get_reference(reference).symbol_id().map_or_else(
        || identifier.name == "require",
        |sym| bindings.contains(&sym),
    )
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
    if identifier.name != "require" {
        return false;
    }
    let Some(reference) = identifier.reference_id.get() else {
        return false;
    };
    semantic
        .scoping()
        .get_reference(reference)
        .symbol_id()
        .is_none_or(|symbol| {
            initializer(symbol, semantic)
                .is_some_and(|init| is_create_require_result(init, semantic))
        })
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

/// `var require = require || fallback` guards seen in legacy `CommonJS` bundles.
fn is_require_fallback(expression: &Expression<'_>) -> bool {
    let Expression::LogicalExpression(logical) = expression.without_parentheses() else {
        return false;
    };
    logical.operator == LogicalOperator::Or
        && matches!(
            logical.left.without_parentheses(),
            Expression::Identifier(identifier) if identifier.name == "require"
        )
}

/// Parameters of an inline wrapper or factory function that receive the
/// `CommonJS` runtime `require` (UMD IIFEs and TypeScript `factory(require, exports)`).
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
        if wrapper_require_parameter_is_stable(symbol, semantic)
            && (is_conditional_runtime_require(argument, semantic)
                || is_runtime_require(argument, semantic))
        {
            bindings.insert(symbol);
        }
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
            let Some(factory_symbol) = binding.symbol_id.get() else {
                continue;
            };
            if semantic.scoping().symbol_is_mutated(factory_symbol) {
                continue;
            }
            let arguments = direct_call_arguments(symbol, factory_index, semantic);
            if !arguments.is_empty()
                && arguments
                    .iter()
                    .all(|arg| is_runtime_require(arg, semantic))
            {
                bindings.insert(factory_symbol);
            }
        }
    }
}

/// The wrapper parameter may only be reassigned in a guarded `if (!require)`
/// fallback; the real runtime `require` is truthy so the fallback cannot
/// replace it.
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

/// Export names of `createRequire` / esbuild `__require` wrappers exported by
/// this module (used by split bundles importing a shared builtin wrapper).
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
        static_require_source(&member.object, semantic),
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

/// Direct `createRequire(import.meta.url)` call.
pub(crate) fn is_importer_require_call(call: &CallExpression<'_>, semantic: &Semantic<'_>) -> bool {
    is_create_require(&call.callee, semantic)
        && call
            .arguments
            .first()
            .and_then(Argument::as_expression)
            .is_some_and(is_import_meta_url)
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
    left.operator.is_typeof()
        && matches!(
            (test.operator, right.value.as_str()),
            (BinaryOperator::StrictInequality, Some("undefined"))
                | (BinaryOperator::LessThan, Some("u"))
        )
        && is_runtime_require(&left.argument, semantic)
        && is_runtime_require(&branch.consequent, semantic)
}

/// The argument index a `Function`-built import factory reads its specifier from
/// (e.g. `new Function("m", "return import(m)")`).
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

fn late_import_bindings(semantic: &Semantic<'_>) -> FxHashMap<SymbolId, LateImport> {
    semantic
        .scoping()
        .symbol_ids()
        .filter_map(|symbol| {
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

/// Minimal pre-evaluator module-source check for `require('...')` / ESM imports
/// used during wrapper discovery.
fn static_require_source<'a>(
    expression: &'a Expression<'a>,
    semantic: &Semantic<'a>,
) -> Option<&'a str> {
    static_require_source_with(expression, semantic, &mut FxHashSet::default())
}

fn static_require_source_with<'a>(
    expression: &'a Expression<'a>,
    semantic: &Semantic<'a>,
    visiting: &mut FxHashSet<SymbolId>,
) -> Option<&'a str> {
    match expression.without_parentheses() {
        Expression::CallExpression(call) => {
            if is_runtime_require(&call.callee, semantic) {
                return literal_string(call.arguments.first()?.as_expression()?);
            }
            if crate::eval::semantic::is_interop_helper(&call.callee) {
                return static_require_source_with(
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
                    .and_then(|init| static_require_source_with(init, semantic, visiting)),
            };
            visiting.remove(&symbol);
            source
        }
        Expression::StaticMemberExpression(member) if member.property.name == "default" => {
            static_require_source_with(&member.object, semantic, visiting)
        }
        _ => None,
    }
}
