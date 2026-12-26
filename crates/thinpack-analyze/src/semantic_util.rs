//! Semantic and local dataflow helpers shared across analyzer passes.

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, ArrowFunctionExpression, AssignmentOperator, AssignmentTarget, BinaryOperator,
    BindingPattern, Expression, FormalParameters, Function, IdentifierReference, ObjectExpression,
    ObjectPropertyKind, StaticMemberExpression, UnaryOperator,
};
use oxc_semantic::{IsGlobalReference, NodeId, Reference, ScopeId, Scoping, Semantic, SymbolId};
use oxc_span::GetSpan;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_util;

pub(crate) fn referenced_symbol(
    identifier: &IdentifierReference<'_>,
    scoping: &Scoping,
) -> Option<SymbolId> {
    scoping
        .get_reference(identifier.reference_id.get()?)
        .symbol_id()
}

/// The function declaration or function-expression initializer bound to `symbol`.
pub(crate) fn function_of<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
) -> Option<&'a Function<'a>> {
    match semantic.symbol_declaration(symbol).kind() {
        AstKind::Function(function) => Some(function),
        AstKind::VariableDeclarator(declaration) => {
            let Expression::FunctionExpression(function) =
                declaration.init.as_ref()?.without_parentheses()
            else {
                return None;
            };
            Some(function)
        }
        _ => None,
    }
}

/// Whether `expression` is the immutable named import `name` from one of
/// `modules`.
///
/// An ES module import binding cannot be reassigned, so every use resolves to the
/// imported export itself, whether that is a built-in's own value or another
/// module's export. A local binding, a destructure, or a namespace member is not
/// an import binding and proves nothing.
pub(crate) fn named_import(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    name: &str,
    modules: &[&str],
) -> bool {
    let Some(identifier) = expression.without_parentheses().get_identifier_reference() else {
        return false;
    };
    let Some(symbol) = referenced_symbol(identifier, semantic.scoping()) else {
        return false;
    };
    let declaration = semantic.symbol_declaration(symbol);
    let AstKind::ImportSpecifier(specifier) = declaration.kind() else {
        return false;
    };
    let AstKind::ImportDeclaration(import) = semantic.nodes().parent_kind(declaration.id()) else {
        return false;
    };
    specifier.imported.name() == name
        && import
            .source
            .value
            .as_str()
            .is_some_and(|module| modules.contains(&module))
}

/// Whether `name` is one of the built-in global object aliases.
pub(crate) fn is_global_object_name(name: &str) -> bool {
    matches!(name, "globalThis" | "global" | "self")
}

/// Whether `expression` refers to the unshadowed global object (`globalThis`,
/// `global`, or `self`), including chained reads such as `globalThis.global`.
pub(crate) fn is_global_object(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(object) => {
            is_global_object_name(object.name.as_str())
                && object.is_global_reference(semantic.scoping())
        }
        Expression::StaticMemberExpression(member) => {
            is_global_object_name(member.property.name.as_str())
                && is_global_object(&member.object, semantic)
        }
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression).is_some_and(is_global_object_name)
                && is_global_object(&member.object, semantic)
        }
        _ => false,
    }
}

/// Whether this module leaves global `name` (and optionally its member
/// `property`) untouched, both directly and through `globalThis`/`global`/`self`.
pub(crate) fn global_member_is_stable(
    name: &str,
    property: Option<&str>,
    semantic: &Semantic<'_>,
) -> bool {
    let scoping = semantic.scoping();
    let direct_is_read_only =
        scoping
            .root_unresolved_references()
            .get(name)
            .is_none_or(|references| {
                references.iter().all(|&id| {
                    let reference = scoping.get_reference(id);
                    if reference.is_write() {
                        return false;
                    }
                    let Some(property) = property else {
                        return true;
                    };
                    if !reference.flags().is_member_write_target() {
                        return true;
                    }
                    match semantic.nodes().parent_kind(reference.node_id()) {
                        AstKind::StaticMemberExpression(member) => member.property.name != property,
                        AstKind::ComputedMemberExpression(member) => {
                            ast_util::literal_string(&member.expression) != Some(property)
                        }
                        _ => true,
                    }
                })
            });
    direct_is_read_only && global_this_member_is_read_only(name, semantic)
}

fn global_this_member_is_read_only(name: &str, semantic: &Semantic<'_>) -> bool {
    let scoping = semantic.scoping();
    ["globalThis", "global", "self"].into_iter().all(|alias| {
        scoping
            .root_unresolved_references()
            .get(alias)
            .is_none_or(|references| {
                references.iter().all(|&id| {
                    let reference = scoping.get_reference(id);
                    if !reference.flags().is_member_write_target() {
                        return true;
                    }
                    match semantic.nodes().parent_kind(reference.node_id()) {
                        AstKind::StaticMemberExpression(member) => member.property.name != name,
                        AstKind::ComputedMemberExpression(member) => {
                            ast_util::literal_string(&member.expression) != Some(name)
                        }
                        _ => true,
                    }
                })
            })
    })
}

/// Whether `expression` is a `URL` constructor the analyzer can trust.
///
/// The global `URL` is ordinary writable state, so a bare `URL` only proves the
/// constructor while this module never writes it. A named import from `url` is
/// immutable and stays valid even when the global is replaced.
pub(crate) fn is_url_constructor(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    if named_import(expression, semantic, "URL", &["url", "node:url"]) {
        return true;
    }
    let Some(identifier) = expression.without_parentheses().get_identifier_reference() else {
        return false;
    };
    identifier.name == "URL"
        && identifier.is_global_reference(semantic.scoping())
        && global_url_is_stable(semantic)
}

/// Whether this module leaves the global `URL` constructor untouched.
fn global_url_is_stable(semantic: &Semantic<'_>) -> bool {
    let scoping = semantic.scoping();
    let url_is_read_only =
        scoping
            .root_unresolved_references()
            .get("URL")
            .is_none_or(|references| {
                references.iter().all(|&id| {
                    let reference = scoping.get_reference(id);
                    !reference.is_write() || is_global_url_self_assignment(reference, semantic)
                })
            });
    url_is_read_only && global_this_member_is_read_only("URL", semantic)
}

/// Whether `reference` writes `URL` back from `globalThis.URL`, which leaves
/// the intrinsic constructor unchanged while `globalThis.URL` stays untouched.
fn is_global_url_self_assignment(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let AstKind::AssignmentExpression(assignment) =
        semantic.nodes().parent_kind(reference.node_id())
    else {
        return false;
    };
    if assignment.operator != AssignmentOperator::Assign {
        return false;
    }
    let AssignmentTarget::AssignmentTargetIdentifier(target) = &assignment.left else {
        return false;
    };
    if target.name != "URL" {
        return false;
    }
    let Expression::StaticMemberExpression(member) = assignment.right.without_parentheses() else {
        return false;
    };
    member.property.name == "URL" && is_global_object(&member.object, semantic)
}

/// Whether `expression` is `String.raw` with the untouched global `String`.
pub(crate) fn is_string_raw_tag(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::StaticMemberExpression(member) = expression.without_parentheses() else {
        return false;
    };
    if member.property.name != "raw" {
        return false;
    }
    let Expression::Identifier(object) = member.object.without_parentheses() else {
        return false;
    };
    object.name == "String"
        && object.is_global_reference(semantic.scoping())
        && global_member_is_stable("String", Some("raw"), semantic)
}

pub(crate) fn is_function_constructor(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(identifier) => {
            identifier.name == "Function" && identifier.is_global_reference(semantic.scoping())
        }
        Expression::StaticMemberExpression(member) => {
            member.property.name == "Function" && is_global_object(&member.object, semantic)
        }
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression) == Some("Function")
                && is_global_object(&member.object, semantic)
        }
        _ => false,
    }
}

/// A literal string an expression spells directly (including `String.raw`
/// tagged templates), borrowed from the AST.
pub(crate) fn literal_source<'a>(
    expression: &'a Expression<'a>,
    semantic: &Semantic<'a>,
) -> Option<&'a str> {
    if let Some(value) = ast_util::literal_string(expression) {
        return Some(value);
    }
    match expression.without_parentheses() {
        Expression::TaggedTemplateExpression(tagged)
            if is_string_raw_tag(&tagged.tag, semantic) && tagged.quasi.expressions.is_empty() =>
        {
            Some(tagged.quasi.quasis.first()?.value.raw.as_str())
        }
        _ => None,
    }
}

/// The argument expressions every direct call of a same-file function supplies
/// for its parameters. The function's binding is neither exported nor
/// reassigned, and each call keeps its own binding map so parameters supplied
/// with different expressions yield a separate evaluation instead of a guessed
/// union. A spread, a non-call reference, a mutated parameter, or a
/// redeclaration leaves the function unresolved; a parameter without an
/// expression argument stays absent from that call's map.
pub(crate) fn direct_call_bindings<'a>(
    symbol: SymbolId,
    parameters: &'a FormalParameters<'a>,
    scope: Option<ScopeId>,
    semantic: &Semantic<'a>,
) -> Option<Vec<(NodeId, FxHashMap<SymbolId, &'a Expression<'a>>)>> {
    let scoping = semantic.scoping();
    if parameters.rest.is_some()
        || scope.is_some_and(|scope| scoping.scope_flags(scope).contains_direct_eval())
        || is_exported(symbol, semantic)
        || scoping.symbol_is_mutated(symbol)
        || !scoping.symbol_redeclarations(symbol).is_empty()
    {
        return None;
    }
    let parameters = parameters
        .items
        .iter()
        .map(|parameter| {
            if parameter.initializer.is_some() {
                return None;
            }
            let BindingPattern::BindingIdentifier(binding) = &parameter.pattern else {
                return None;
            };
            let symbol = binding.symbol_id.get()?;
            (!scoping.symbol_is_mutated(symbol) && scoping.symbol_redeclarations(symbol).is_empty())
                .then_some(symbol)
        })
        .collect::<Option<Vec<_>>>()?;
    let mut calls = Vec::new();
    for reference in semantic.symbol_references(symbol) {
        if !is_direct_call_callee(reference, semantic) {
            return None;
        }
        let AstKind::CallExpression(call) = semantic.nodes().parent_kind(reference.node_id())
        else {
            return None;
        };
        if call
            .arguments
            .iter()
            .any(|argument| matches!(argument, Argument::SpreadElement(_)))
        {
            return None;
        }
        let bindings = parameters
            .iter()
            .enumerate()
            .filter_map(|(index, parameter)| {
                let argument = call
                    .arguments
                    .get(index)?
                    .as_expression()?
                    .without_parentheses();
                Some((*parameter, argument))
            })
            .collect();
        calls.push((call.node_id.get(), bindings));
    }
    (!calls.is_empty()).then_some(calls)
}

pub(crate) fn is_direct_call_callee(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let AstKind::CallExpression(call) = semantic.nodes().parent_kind(reference.node_id()) else {
        return false;
    };
    let AstKind::IdentifierReference(identifier) =
        semantic.nodes().get_node(reference.node_id()).kind()
    else {
        return false;
    };
    call.callee
        .get_identifier_reference()
        .is_some_and(|callee| std::ptr::eq(callee, identifier))
}

pub(crate) fn is_direct_new_callee(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let AstKind::NewExpression(expression) = nodes.parent_kind(reference.node_id()) else {
        return false;
    };
    let span = nodes.get_node(reference.node_id()).kind().span();
    expression.callee.span() == span
}

pub(crate) fn direct_call_arguments<'a>(
    symbol: SymbolId,
    index: usize,
    semantic: &Semantic<'a>,
) -> Vec<&'a Expression<'a>> {
    let nodes = semantic.nodes();
    semantic
        .symbol_references(symbol)
        .filter(|reference| is_direct_call_callee(reference, semantic))
        .filter_map(|reference| {
            let AstKind::CallExpression(call) = nodes.parent_kind(reference.node_id()) else {
                return None;
            };
            ast_util::call_argument(call, index)
        })
        .collect()
}

/// The string an expression always produces, for the manifest and bin names a
/// launcher reads out of a plain data object.
///
/// Only a literal, a template of static parts, and a property of a plain object
/// literal are accepted. A property read is sound only while no alias or call can
/// mutate or replace the object, so the object binding is limited to `const`
/// initialized by an unambiguous literal whose references are member reads or
/// known direct calls.
pub(crate) fn static_string(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> Option<String> {
    if semantic.scoping().root_scope_flags().contains_direct_eval() {
        return None;
    }
    static_string_with(expression, semantic, &mut FxHashSet::default())
}

fn static_string_with(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    visiting: &mut FxHashSet<SymbolId>,
) -> Option<String> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => Some(super::js_string(literal.value)),
        Expression::TemplateLiteral(template) => {
            let mut value = String::new();
            for (index, quasi) in template.quasis.iter().enumerate() {
                value.push_str(quasi.value.cooked?.as_str()?);
                if let Some(expression) = template.expressions.get(index) {
                    value.push_str(&static_string_with(expression, semantic, visiting)?);
                }
            }
            Some(value)
        }
        Expression::TaggedTemplateExpression(tagged) => {
            if !is_string_raw_tag(&tagged.tag, semantic) {
                return None;
            }
            let mut value = String::new();
            for (index, quasi) in tagged.quasi.quasis.iter().enumerate() {
                value.push_str(quasi.value.raw.as_str());
                if let Some(expression) = tagged.quasi.expressions.get(index) {
                    value.push_str(&static_string_with(expression, semantic, visiting)?);
                }
            }
            Some(value)
        }
        Expression::StaticMemberExpression(member) => member_value(member, semantic, visiting),
        Expression::Identifier(identifier) => {
            let symbol = referenced_symbol(identifier, semantic.scoping())?;
            if !visiting.insert(symbol) {
                return None;
            }
            let value = initializer(symbol, semantic)
                .and_then(|init| static_string_with(init, semantic, visiting));
            visiting.remove(&symbol);
            value
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            let left = static_string_with(&binary.left, semantic, visiting)?;
            let right = static_string_with(&binary.right, semantic, visiting)?;
            Some(left + &right)
        }
        _ => None,
    }
}

/// A property of a plain object literal or of a parameter that every direct call
/// passes such a literal (or a binding frozen by the same rules).
fn member_value(
    member: &StaticMemberExpression<'_>,
    semantic: &Semantic<'_>,
    visiting: &mut FxHashSet<SymbolId>,
) -> Option<String> {
    let property = member.property.name.as_str();
    let Expression::Identifier(object) = member.object.without_parentheses() else {
        return None;
    };
    let symbol = referenced_symbol(object, semantic.scoping())?;
    if !visiting.insert(symbol) {
        return None;
    }
    let value = if initializer(symbol, semantic).is_some() {
        object_binding(symbol, semantic)
            .and_then(|object| object_value(object, property, semantic, visiting))
    } else {
        parameter_value(symbol, semantic, |argument| {
            object_argument_value(argument, property, semantic, visiting)
        })
    };
    visiting.remove(&symbol);
    value
}

fn object_value<'a>(
    object: &'a ObjectExpression<'a>,
    property_name: &str,
    semantic: &Semantic<'a>,
    visiting: &mut FxHashSet<SymbolId>,
) -> Option<String> {
    let property = object.properties.iter().find_map(|entry| {
        let ObjectPropertyKind::ObjectProperty(property) = entry else {
            return None;
        };
        (ast_util::property_key(&property.key)? == property_name).then_some(property)
    })?;
    static_string_with(&property.value, semantic, visiting)
}

/// A `const` object that no visible reference can mutate, alias, or export.
fn object_binding<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
) -> Option<&'a ObjectExpression<'a>> {
    stable_object_with(symbol, semantic, false)
}

/// A stable plain object whose references only read members or publish the
/// value through `exports`. Unlike [`object_binding`], a direct export is
/// allowed; a later assignment, including one through an external caller of the
/// exported object, is still invisible.
pub(crate) fn stable_object<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
) -> Option<&'a ObjectExpression<'a>> {
    stable_object_with(symbol, semantic, true)
}

fn stable_object_with<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
    allow_export: bool,
) -> Option<&'a ObjectExpression<'a>> {
    let object = ast_util::plain_object(initializer(symbol, semantic)?)?;
    if is_exported(symbol, semantic) {
        return None;
    }
    semantic
        .symbol_references(symbol)
        .all(|reference| {
            !reference.flags().is_member_write_target()
                && (is_member_read(reference, semantic)
                    || is_safe_call_argument(reference, semantic)
                    || (allow_export && is_export_assignment(reference, semantic)))
        })
        .then_some(object)
}

fn object_argument_value(
    argument: &Expression<'_>,
    property: &str,
    semantic: &Semantic<'_>,
    visiting: &mut FxHashSet<SymbolId>,
) -> Option<String> {
    match argument.without_parentheses() {
        Expression::ObjectExpression(_) => object_value(
            ast_util::plain_object(argument)?,
            property,
            semantic,
            visiting,
        ),
        Expression::Identifier(identifier) => {
            let symbol = referenced_symbol(identifier, semantic.scoping())?;
            if !visiting.insert(symbol) {
                return None;
            }
            let value = object_binding(symbol, semantic)
                .and_then(|object| object_value(object, property, semantic, visiting));
            visiting.remove(&symbol);
            value
        }
        _ => None,
    }
}

/// The object a parameter receives, when every direct call passes the same plain
/// object and the parameter only reads properties.
fn parameter_value<T: PartialEq>(
    symbol: SymbolId,
    semantic: &Semantic<'_>,
    mut evaluate: impl FnMut(&Expression<'_>) -> Option<T>,
) -> Option<T> {
    let declaration = semantic.symbol_declaration(symbol);
    let parameter = declaration.kind().as_formal_parameter()?;
    if parameter.initializer.is_some()
        || !matches!(&parameter.pattern, BindingPattern::BindingIdentifier(_))
        || !is_constant(symbol, semantic)
        || !references_only_member_reads(symbol, semantic)
    {
        return None;
    }
    let nodes = semantic.nodes();
    let (index, parameters) = nodes.ancestors(declaration.id()).find_map(|node| {
        let parameters = node.kind().as_formal_parameters()?;
        let index = parameters
            .items
            .iter()
            .position(|item| item.node_id.get() == declaration.id())?;
        Some((index, node))
    })?;
    let AstKind::ArrowFunctionExpression(function) = nodes.parent_node(parameters.id()).kind()
    else {
        return None;
    };
    let AstKind::VariableDeclarator(binding) = nodes.parent_node(function.node_id.get()).kind()
    else {
        return None;
    };
    let function_symbol = binding.id.get_binding_identifier()?.symbol_id.get()?;
    if arrow_function(function_symbol, semantic).is_none_or(|bound| bound.span != function.span) {
        return None;
    }

    let mut value = None;
    for reference in semantic.symbol_references(function_symbol) {
        let node = nodes.get_node(reference.node_id());
        let AstKind::CallExpression(call) = nodes.parent_node(node.id()).kind() else {
            return None;
        };
        let argument = ast_util::call_argument(call, index)?;
        let candidate = evaluate(argument)?;
        if value.as_ref().is_some_and(|value| value != &candidate) {
            return None;
        }
        value = Some(candidate);
    }
    value
}

pub(crate) fn is_member_read(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let AstKind::StaticMemberExpression(member) = nodes.parent_kind(reference.node_id()) else {
        return false;
    };
    !reference.is_write()
        && !reference.flags().is_member_write_target()
        && member
            .object
            .get_identifier_reference()
            .is_some_and(|object| {
                object.span() == nodes.get_node(reference.node_id()).kind().span()
            })
}

/// A read passed straight to a local arrow whose parameter only reads properties.
fn is_safe_call_argument(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    if reference.is_write() {
        return false;
    }
    let nodes = semantic.nodes();
    let AstKind::CallExpression(call) = nodes.parent_kind(reference.node_id()) else {
        return false;
    };
    if call
        .arguments
        .iter()
        .any(|argument| matches!(argument, Argument::SpreadElement(_)))
    {
        return false;
    }
    let span = nodes.get_node(reference.node_id()).kind().span();
    let Some(index) = call.arguments.iter().position(|argument| {
        argument.as_expression().is_some_and(|expression| {
            expression
                .without_parentheses()
                .get_identifier_reference()
                .is_some_and(|identifier| identifier.span() == span)
        })
    }) else {
        return false;
    };
    let Expression::Identifier(callee) = call.callee.without_parentheses() else {
        return false;
    };
    let Some(function_symbol) = referenced_symbol(callee, semantic.scoping()) else {
        return false;
    };
    let Some(function) = arrow_function(function_symbol, semantic) else {
        return false;
    };
    let Some(parameter) = ast_util::parameter_symbol(function, index) else {
        return false;
    };
    references_only_member_reads(parameter, semantic)
}

/// A local `const` arrow whose references are direct calls only.
fn arrow_function<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
) -> Option<&'a ArrowFunctionExpression<'a>> {
    let Expression::ArrowFunctionExpression(function) = initializer(symbol, semantic)? else {
        return None;
    };
    if is_exported(symbol, semantic)
        || !semantic
            .symbol_references(symbol)
            .all(|reference| is_direct_call_callee(reference, semantic))
        || function
            .scope_id
            .get()
            .is_some_and(|scope| semantic.scoping().scope_flags(scope).contains_direct_eval())
    {
        return None;
    }
    Some(function)
}

fn references_only_member_reads(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    semantic
        .symbol_references(symbol)
        .all(|reference| is_member_read(reference, semantic))
}

pub(crate) fn is_exported(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let declaration = semantic.symbol_declaration(symbol);
    let direct = match declaration.kind() {
        AstKind::VariableDeclarator(_) => {
            let variable = nodes.parent_id(declaration.id());
            matches!(nodes.kind(variable), AstKind::VariableDeclaration(_))
                && matches!(nodes.parent_kind(variable), AstKind::ExportDeclaration(_))
        }
        AstKind::Function(_) => matches!(
            nodes.parent_kind(declaration.id()),
            AstKind::ExportDeclaration(_) | AstKind::ExportDefaultDeclaration(_)
        ),
        _ => false,
    };
    direct
        || semantic.symbol_references(symbol).any(|reference| {
            if !reference.is_read() {
                return false;
            }
            let parent = nodes.parent_id(reference.node_id());
            match nodes.kind(parent) {
                AstKind::ExportDefaultDeclaration(_) => true,
                AstKind::ExportSpecifier(_) => {
                    matches!(
                        nodes.parent_kind(parent),
                        AstKind::ExportNamedDeclaration(_)
                    )
                }
                _ => false,
            }
        })
}

/// Every expression assigned to a binding: its initializer and each assignment.
/// A computed module path often has no initializer and several assignments, so
/// the literal prefix cannot be read from the declaration alone.
pub(crate) fn assigned_values<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
) -> Vec<&'a Expression<'a>> {
    let mut values = Vec::new();
    if let AstKind::VariableDeclarator(declaration) = semantic.symbol_declaration(symbol).kind()
        && let Some(init) = &declaration.init
    {
        values.push(init.without_parentheses());
    }
    for reference in semantic.symbol_references(symbol) {
        if reference.is_write()
            && let AstKind::AssignmentExpression(assignment) =
                semantic.nodes().parent_kind(reference.node_id())
        {
            values.push(assignment.right.without_parentheses());
        }
    }
    values
}

pub(crate) fn initializer<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
) -> Option<&'a Expression<'a>> {
    let AstKind::VariableDeclarator(declaration) = semantic.symbol_declaration(symbol).kind()
    else {
        return None;
    };
    let init = declaration.init.as_ref()?;
    let scoping = semantic.scoping();
    (declaration.id.get_binding_identifier().is_some()
        && scoping.symbol_redeclarations(symbol).is_empty()
        && !scoping.symbol_is_mutated(symbol))
    .then(|| init.without_parentheses())
}

/// Whether every reference only reads the binding. A property assignment mutates
/// the object without writing the binding itself, so the member target flag matters.
fn is_constant(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    !semantic.scoping().symbol_is_mutated(symbol)
        && semantic
            .symbol_references(symbol)
            .all(|reference| !reference.flags().is_member_write_target())
}

/// Whether the reference is the right-hand side of `exports.x = value` or
/// `module.exports = value`.
pub(crate) fn is_export_assignment(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let AstKind::AssignmentExpression(assignment) = nodes.parent_kind(reference.node_id()) else {
        return false;
    };
    let span = nodes.get_node(reference.node_id()).kind().span();
    assignment.right.span() == span && ast_util::is_export_target(assignment)
}

/// Whether the function at `node_id` reads an implicit `arguments` object. A
/// sloppy function's `arguments` aliases its parameters, so a write such as
/// `arguments[0] = "other.js"` changes what a call's literal argument means.
pub(crate) fn uses_arguments(node_id: NodeId, semantic: &Semantic<'_>) -> bool {
    let scoping = semantic.scoping();
    let Some(references) = scoping.root_unresolved_references().get("arguments") else {
        return false;
    };
    let nodes = semantic.nodes();
    references.iter().any(|&id| {
        nodes
            .ancestor_ids(scoping.get_reference(id).node_id())
            .any(|ancestor| ancestor == node_id)
    })
}

/// Whether every `import.meta` path property the module reads stays its own.
///
/// `import.meta.url`, `dirname`, and `filename` are ordinary writable
/// properties. A direct write, update, or delete on one of them makes every
/// read unproven, as does a write through a binding that aliases `import.meta`.
/// Using `import.meta` as a value, such as `typeof import.meta` or passing it
/// to a function, is allowed: it copies the object reference but does not by
/// itself change these properties.
pub(crate) fn importer_url_is_stable(semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let mut has_import_meta = false;
    for node in nodes.iter() {
        if matches!(node.kind(), AstKind::ImportMeta(_)) {
            has_import_meta = true;
            if path_property_mutation(node.id(), semantic) {
                return false;
            }
        }
    }
    if !has_import_meta {
        return true;
    }
    import_meta_aliases(semantic).iter().all(|&symbol| {
        semantic
            .symbol_references(symbol)
            .all(|reference| !path_property_mutation(reference.node_id(), semantic))
    })
}

/// Bindings whose value is `import.meta`, directly or through another alias.
fn import_meta_aliases(semantic: &Semantic<'_>) -> FxHashSet<SymbolId> {
    let nodes = semantic.nodes();
    let mut aliases = FxHashSet::default();
    loop {
        let mut changed = false;
        for node in nodes.iter() {
            let (symbol, value) = match node.kind() {
                AstKind::VariableDeclarator(declaration) => {
                    let Some(symbol) = declaration
                        .id
                        .get_binding_identifier()
                        .and_then(|identifier| identifier.symbol_id.get())
                    else {
                        continue;
                    };
                    let Some(value) = declaration.init.as_ref() else {
                        continue;
                    };
                    (symbol, value)
                }
                AstKind::AssignmentExpression(assignment)
                    if assignment.operator == AssignmentOperator::Assign =>
                {
                    let AssignmentTarget::AssignmentTargetIdentifier(identifier) = &assignment.left
                    else {
                        continue;
                    };
                    let Some(symbol) = referenced_symbol(identifier, semantic.scoping()) else {
                        continue;
                    };
                    (symbol, &assignment.right)
                }
                _ => continue,
            };
            if !aliases.contains(&symbol) && is_import_meta_value(value, semantic, &aliases) {
                aliases.insert(symbol);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    aliases
}

fn is_import_meta_value(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    aliases: &FxHashSet<SymbolId>,
) -> bool {
    match expression.without_parentheses() {
        Expression::ImportMeta(_) => true,
        Expression::Identifier(identifier) => referenced_symbol(identifier, semantic.scoping())
            .is_some_and(|symbol| aliases.contains(&symbol)),
        _ => false,
    }
}

/// Whether `node_id` is the object of a member expression that writes one of
/// `import.meta`'s path properties.
fn path_property_mutation(node_id: NodeId, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let mut current = node_id;
    loop {
        let parent_id = nodes.parent_id(current);
        if parent_id == current {
            return false;
        }
        match nodes.kind(parent_id) {
            AstKind::ParenthesizedExpression(_) => current = parent_id,
            AstKind::StaticMemberExpression(member) => {
                if member.object.span() != nodes.kind(current).span()
                    || !is_import_meta_path_property(member.property.name.as_str())
                {
                    return false;
                }
                return member_is_write_target(parent_id, semantic);
            }
            AstKind::ComputedMemberExpression(member) => {
                if member.object.span() != nodes.kind(current).span() {
                    return false;
                }
                let property = static_string(&member.expression, semantic);
                if property
                    .as_deref()
                    .is_some_and(|name| !is_import_meta_path_property(name))
                {
                    return false;
                }
                return member_is_write_target(parent_id, semantic);
            }
            _ => return false,
        }
    }
}

fn is_import_meta_path_property(name: &str) -> bool {
    matches!(name, "url" | "dirname" | "filename")
}

fn member_is_write_target(member_id: NodeId, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let span = nodes.kind(member_id).span();
    match nodes.parent_kind(member_id) {
        AstKind::AssignmentExpression(assignment) => {
            assignment.left.span().contains_inclusive(span)
        }
        AstKind::UpdateExpression(update) => update.argument.span().contains_inclusive(span),
        AstKind::UnaryExpression(unary) => {
            unary.operator == UnaryOperator::Delete
                && unary.argument.span().contains_inclusive(span)
        }
        _ => false,
    }
}

/// Whether `expression` evaluates to `undefined` (global `undefined` or `void ...`).
pub(crate) fn is_undefined(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(identifier) => {
            identifier.name == "undefined" && identifier.is_global_reference(semantic.scoping())
        }
        Expression::UnaryExpression(unary) => unary.operator == UnaryOperator::Void,
        _ => false,
    }
}

/// Whether `expression` evaluates to `null` or `undefined`.
pub(crate) fn is_nullish(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    matches!(expression.without_parentheses(), Expression::NullLiteral(_))
        || is_undefined(expression, semantic)
}

/// Statically known truthiness for simple literals and absent properties of
/// plain object literals, used to pick provable conditional branches.
pub(crate) fn static_truthiness(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> Option<bool> {
    match expression.without_parentheses() {
        Expression::BooleanLiteral(literal) => Some(literal.value),
        Expression::NullLiteral(_) => Some(false),
        Expression::NumericLiteral(literal) => {
            Some(literal.value != 0.0 && !literal.value.is_nan())
        }
        Expression::StringLiteral(literal) => Some(
            literal
                .value
                .as_str()
                .is_some_and(|value| !value.is_empty()),
        ),
        Expression::ObjectExpression(_)
        | Expression::ArrayExpression(_)
        | Expression::FunctionExpression(_)
        | Expression::ArrowFunctionExpression(_) => Some(true),
        Expression::Identifier(identifier)
            if identifier.name == "undefined"
                && referenced_symbol(identifier, semantic.scoping()).is_none() =>
        {
            Some(false)
        }
        Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => {
            static_truthiness(&unary.argument, semantic).map(|value| !value)
        }
        Expression::StaticMemberExpression(member) => {
            let Expression::ObjectExpression(object) = member.object.without_parentheses() else {
                return None;
            };
            if !ast_util::plain_object_expression(object) {
                return None;
            }
            let property = object.properties.iter().find_map(|entry| {
                let ObjectPropertyKind::ObjectProperty(property) = entry else {
                    return None;
                };
                (ast_util::property_key(&property.key)? == member.property.name.as_str())
                    .then_some(&property.value)
            });
            property.map_or(Some(false), |value| static_truthiness(value, semantic))
        }
        _ => None,
    }
}
