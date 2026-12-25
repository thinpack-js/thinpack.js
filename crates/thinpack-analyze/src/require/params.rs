//! Same-file function and class-method wrapper parameter inference for
//! specifier arguments passed to module-load calls.

use std::collections::BTreeMap;

use oxc_ast::AstKind;
use oxc_ast::ast::{BindingPattern, CallExpression, Expression, FormalParameters};
use oxc_semantic::{NodeId, Reference, Semantic, SymbolId};
use oxc_span::GetSpan;
use rustc_hash::FxHashMap;

use super::{is_runtime_require_reference, module_load_callee};
use crate::ast_util::{call_argument, property_key};
use crate::semantic_util::{
    direct_call_arguments, is_direct_call_callee, is_direct_new_callee, is_export_assignment,
    is_exported, is_member_read, uses_arguments,
};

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

pub(super) fn collect_parameter_specifiers<'a>(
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

pub(super) type MethodCalls<'a> = BTreeMap<(&'a str, u32), &'a CallExpression<'a>>;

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
