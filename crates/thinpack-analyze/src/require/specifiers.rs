//! Static specifier extraction, package-local target classification, and
//! manifest `bin` selection analysis.

use std::collections::BTreeSet;
use std::collections::hash_map::Entry;

use oxc_ast::ast::{BinaryOperator, Expression};
use oxc_semantic::{Semantic, SymbolId};
use rustc_hash::{FxHashMap, FxHashSet};

use super::is_runtime_require;
use crate::semantic_util::{
    assigned_values, initializer, is_string_raw_tag, referenced_symbol, static_string,
};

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
            Expression::StringLiteral(literal) => add(crate::js_string(literal.value)),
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
                add(crate::js_string(value));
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
        Expression::StringLiteral(literal) => literal
            .value
            .as_str()
            .is_some_and(thinpack_resolve::is_relative_specifier),
        Expression::TemplateLiteral(template) => {
            template
                .quasis
                .first()
                .and_then(|quasi| quasi.value.cooked)
                .and_then(oxc_str::JSStr::as_str)
                .is_some_and(|prefix| {
                    is_relative_template_prefix(prefix, template.expressions.is_empty())
                })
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
            let local = assigned_values(symbol, semantic)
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
            tagged.quasi.quasis.first().is_some_and(|quasi| {
                is_relative_template_prefix(
                    quasi.value.raw.as_str(),
                    tagged.quasi.expressions.is_empty(),
                )
            }) || tagged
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

/// Leading quasi of a template literal: exact `"."` / `".."` only count when
/// there are no interpolated expressions (so `` `.${ext}` `` does not look like
/// a relative path prefix).
fn is_relative_template_prefix(prefix: &str, exact: bool) -> bool {
    if exact {
        thinpack_resolve::is_relative_specifier(prefix)
    } else {
        !matches!(prefix, "." | "..") && thinpack_resolve::is_relative_specifier(prefix)
    }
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
