//! Recognition of runtime directory-discovery APIs used by package entry points.
//!
//! These helpers prove that a call is the named loader before the collector
//! treats its arguments as payload directories, so an unrelated object method
//! with the same name does not pull files into the payload.

use oxc_ast::AstKind;
use oxc_ast::ast::{AssignmentTarget, CallExpression, Expression};
use oxc_semantic::{Semantic, SymbolId};
use rustc_hash::FxHashSet;

use crate::{require, semantic_util};

/// Whether `call` is `yargs.commandDir(...)` on a value loaded from `yargs`.
pub(crate) fn is_yargs_command_dir(call: &CallExpression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::StaticMemberExpression(member) = call.callee.without_parentheses() else {
        return false;
    };
    member.property.name == "commandDir"
        && is_yargs_value(&member.object, semantic, &mut FxHashSet::default())
}

fn is_yargs_value(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    visiting: &mut FxHashSet<SymbolId>,
) -> bool {
    if is_yargs_package(require::module_source(expression, semantic)) {
        return true;
    }
    match expression.without_parentheses() {
        Expression::Identifier(identifier) => {
            let Some(symbol) = semantic_util::referenced_symbol(identifier, semantic.scoping())
            else {
                return false;
            };
            if !visiting.insert(symbol) {
                return false;
            }
            let value = semantic_util::initializer(symbol, semantic).map_or_else(
                || {
                    // yargs command modules receive their parser as the
                    // `builder(yargs)` parameter; nested `.commandDir(...)`
                    // calls use that parameter directly.
                    identifier.name == "yargs"
                        && semantic
                            .symbol_declaration(symbol)
                            .kind()
                            .as_formal_parameter()
                            .is_some()
                },
                |initializer| is_yargs_value(initializer, semantic, visiting),
            );
            visiting.remove(&symbol);
            value
        }
        Expression::CallExpression(call) => {
            if is_yargs_package(require::module_source(&call.callee, semantic)) {
                return true;
            }
            // yargs methods are fluent, so a call on a yargs value returns the
            // same value for a subsequent `.commandDir(...)`.
            matches!(
                call.callee.without_parentheses(),
                Expression::StaticMemberExpression(member)
                    if is_yargs_value(&member.object, semantic, visiting)
            )
        }
        Expression::SequenceExpression(sequence) => sequence
            .expressions
            .last()
            .is_some_and(|expression| is_yargs_value(expression, semantic, visiting)),
        _ => false,
    }
}

fn is_yargs_package(source: Option<&str>) -> bool {
    matches!(source, Some("yargs" | "yargs/yargs"))
}

/// Whether `call` invokes the `require-directory` loader function.
pub(crate) fn is_require_directory_call(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    require::module_source(&call.callee, semantic) == Some("require-directory")
}

/// Whether `call` invokes the `node-gyp-build` loader function or its `.path`
/// and `.resolve` aliases.
pub(crate) fn is_node_gyp_build_call(call: &CallExpression<'_>, semantic: &Semantic<'_>) -> bool {
    let callee = match call.callee.without_parentheses() {
        Expression::SequenceExpression(sequence) => {
            let Some(last) = sequence.expressions.last() else {
                return false;
            };
            last.without_parentheses()
        }
        expression => expression,
    };
    if is_node_gyp_build_package(require::module_source(callee, semantic)) {
        return true;
    }
    matches!(
        callee,
        Expression::StaticMemberExpression(member)
            if matches!(member.property.name.as_str(), "default" | "path" | "resolve")
                && is_node_gyp_build_package(require::module_source(&member.object, semantic))
    )
}

fn is_node_gyp_build_package(source: Option<&str>) -> bool {
    matches!(source, Some("node-gyp-build" | "@aminya/node-gyp-build"))
}

/// Whether `call` invokes `node-pre-gyp`'s `find(...)` method, either as
/// `binary.find(...)` or a destructured/named `find` import.
pub(crate) fn is_node_pre_gyp_find_call(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    const PACKAGES: &[&str] = &["node-pre-gyp", "@mapbox/node-pre-gyp"];
    let callee = call.callee.without_parentheses();
    if require::named_binding(callee, semantic, "find", PACKAGES) {
        return true;
    }
    matches!(
        callee,
        Expression::StaticMemberExpression(member)
            if member.property.name == "find"
                && PACKAGES.contains(&require::module_source(&member.object, semantic).unwrap_or(""))
    )
}

/// Whether `call` invokes the `bindings` native-addon loader.
pub(crate) fn is_bindings_call(call: &CallExpression<'_>, semantic: &Semantic<'_>) -> bool {
    require::module_source(&call.callee, semantic) == Some("bindings")
}

/// Whether the module defines the `require.addon = require('require-addon')`
/// loader property used by `require-addon`.
pub(crate) fn assigns_require_addon(semantic: &Semantic<'_>) -> bool {
    semantic.nodes().iter().any(|node| {
        let AstKind::AssignmentExpression(assignment) = node.kind() else {
            return false;
        };
        let AssignmentTarget::StaticMemberExpression(member) = &assignment.left else {
            return false;
        };
        member.property.name == "addon"
            && require::is_runtime_require(&member.object, semantic)
            && require::module_source(&assignment.right, semantic) == Some("require-addon")
    })
}

/// Whether `call` invokes the `require-addon` loader function or the
/// `require.addon` property it installs.
pub(crate) fn is_require_addon_call(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
    require_addon_assigned: bool,
) -> bool {
    let callee = call.callee.without_parentheses();
    if require::module_source(callee, semantic) == Some("require-addon") {
        return true;
    }
    require_addon_assigned
        && matches!(
            callee,
            Expression::StaticMemberExpression(member)
                if member.property.name == "addon"
                    && require::is_runtime_require(&member.object, semantic)
        )
}
