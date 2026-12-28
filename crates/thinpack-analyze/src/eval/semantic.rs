//! Minimal OXC semantic helpers shared by the unified evaluator and
//! extractors.

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, AssignmentOperator, AssignmentTarget, BindingPattern, CallExpression, Expression,
    Function, IdentifierReference, MethodDefinition, ObjectExpression, ObjectPropertyKind,
    PropertyKey, UnaryOperator,
};
use oxc_semantic::{IsGlobalReference, NodeId, Reference, Scoping, Semantic, SymbolId};
use oxc_span::GetSpan;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_util;

fn non_paren_parent(node_id: NodeId, semantic: &Semantic<'_>) -> NodeId {
    let nodes = semantic.nodes();
    let mut current = node_id;
    loop {
        let parent_id = nodes.parent_id(current);
        if parent_id == current {
            return current;
        }
        if matches!(nodes.kind(parent_id), AstKind::ParenthesizedExpression(_)) {
            current = parent_id;
        } else {
            return parent_id;
        }
    }
}

pub(crate) fn referenced_symbol(
    identifier: &IdentifierReference<'_>,
    scoping: &Scoping,
) -> Option<SymbolId> {
    scoping
        .get_reference(identifier.reference_id.get()?)
        .symbol_id()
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

/// Every expression assigned to a binding: its initializer and each assignment.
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

/// The initializer of a module-namespace binding, including the bundler pattern
/// `let path = require("path"); path = __toESM(path, 1);` where every write
/// only wraps the binding itself in an interop helper.
pub(crate) fn module_source_initializer<'a>(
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

pub(crate) fn is_interop_helper(callee: &Expression<'_>) -> bool {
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

/// Whether `expression` is the immutable ES named import `name` from one of
/// `modules`.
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

pub(crate) fn is_global_object_name(name: &str) -> bool {
    matches!(name, "globalThis" | "global" | "self")
}

/// Whether `expression` directly names the unshadowed global object
/// (`globalThis`, `global`, or `self`), including chained accesses like
/// `globalThis.global`.
pub(crate) fn is_global_object_direct(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(object) => {
            is_global_object_name(object.name.as_str())
                && object.is_global_reference(semantic.scoping())
        }
        Expression::StaticMemberExpression(member) => {
            is_global_object_name(member.property.name.as_str())
                && is_global_object_direct(&member.object, semantic)
        }
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression).is_some_and(is_global_object_name)
                && is_global_object_direct(&member.object, semantic)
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
                    property.is_none_or(|prop| {
                        !member_mutates_property(reference.node_id(), prop, semantic)
                    })
                })
            });
    direct_is_read_only && global_this_member_is_read_only(name, property, semantic)
}

fn member_mutates_property(node_id: NodeId, property: &str, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let span = nodes.kind(node_id).span();
    let parent_id = non_paren_parent(node_id, semantic);
    match nodes.kind(parent_id) {
        AstKind::StaticMemberExpression(member) => {
            member.object.without_parentheses().span() == span
                && member.property.name == property
                && member_is_write_target(parent_id, semantic)
        }
        AstKind::ComputedMemberExpression(member) => {
            member.object.without_parentheses().span() == span
                && ast_util::literal_string(&member.expression).is_none_or(|key| key == property)
                && member_is_write_target(parent_id, semantic)
        }
        _ => false,
    }
}

fn global_this_member_is_read_only(
    name: &str,
    property: Option<&str>,
    semantic: &Semantic<'_>,
) -> bool {
    let scoping = semantic.scoping();
    let nodes = semantic.nodes();
    ["globalThis", "global", "self"].into_iter().all(|alias| {
        scoping
            .root_unresolved_references()
            .get(alias)
            .is_none_or(|references| {
                references.iter().all(|&id| {
                    let mut current = scoping.get_reference(id).node_id();
                    loop {
                        let span = nodes.kind(current).span();
                        let parent_id = non_paren_parent(current, semantic);
                        if parent_id == current {
                            return true;
                        }
                        match nodes.kind(parent_id) {
                            AstKind::StaticMemberExpression(member)
                                if member.object.without_parentheses().span() == span =>
                            {
                                let prop = member.property.name.as_str();
                                if is_global_object_name(prop) {
                                    current = parent_id;
                                    continue;
                                }
                                if prop != name {
                                    return true;
                                }
                                return !member_is_write_target(parent_id, semantic)
                                    && property.is_none_or(|target| {
                                        !member_mutates_property(parent_id, target, semantic)
                                    });
                            }
                            AstKind::ComputedMemberExpression(member)
                                if member.object.without_parentheses().span() == span =>
                            {
                                let key = ast_util::literal_string(&member.expression);
                                if key.is_some_and(is_global_object_name) {
                                    current = parent_id;
                                    continue;
                                }
                                if key.is_some_and(|k| k != name) {
                                    return true;
                                }
                                return !member_is_write_target(parent_id, semantic)
                                    && property.is_none_or(|target| {
                                        !member_mutates_property(parent_id, target, semantic)
                                    });
                            }
                            _ => return true,
                        }
                    }
                })
            })
    })
}

/// Whether `process.<property>` may be mutated anywhere in this module,
/// directly, through `globalThis`/`global`/`self`, or through an imported,
/// required, or aliased `process` binding.
pub(crate) fn process_property_mutated(property: &str, semantic: &Semantic<'_>) -> bool {
    if !global_member_is_stable("process", Some(property), semantic) {
        return true;
    }
    semantic.scoping().symbol_ids().any(|symbol| {
        is_process_binding(symbol, semantic)
            && semantic
                .symbol_references(symbol)
                .any(|reference| member_mutates_property(reference.node_id(), property, semantic))
    })
}

fn is_process_binding(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    let declaration = semantic.symbol_declaration(symbol);
    match declaration.kind() {
        AstKind::ImportDefaultSpecifier(_) | AstKind::ImportNamespaceSpecifier(_) => {
            let AstKind::ImportDeclaration(import) = semantic.nodes().parent_kind(declaration.id())
            else {
                return false;
            };
            matches!(
                import.source.value.as_str(),
                Some("process" | "node:process")
            )
        }
        AstKind::VariableDeclarator(_) => module_source_initializer(symbol, semantic)
            .is_some_and(|init| is_process_initializer(init, semantic)),
        _ => false,
    }
}

fn is_process_initializer(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(ident) => {
            ident.name == "process" && ident.is_global_reference(semantic.scoping())
        }
        Expression::StaticMemberExpression(member) => {
            member.property.name == "process" && is_global_object_direct(&member.object, semantic)
        }
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression) == Some("process")
                && is_global_object_direct(&member.object, semantic)
        }
        Expression::CallExpression(call) => {
            let callee = ast_util::call_callee(&call.callee);
            if is_interop_helper(callee) {
                return call
                    .arguments
                    .first()
                    .and_then(Argument::as_expression)
                    .is_some_and(|arg| is_process_initializer(arg, semantic));
            }
            let is_require = matches!(
                callee,
                Expression::Identifier(ident)
                    if ident.name == "require" && ident.is_global_reference(semantic.scoping())
            ) || matches!(
                callee,
                Expression::StaticMemberExpression(member)
                    if member.property.name == "getBuiltinModule"
                        && is_process_initializer(&member.object, semantic)
            );
            is_require
                && call
                    .arguments
                    .first()
                    .and_then(Argument::as_expression)
                    .and_then(ast_util::literal_string)
                    .is_some_and(|spec| matches!(spec, "process" | "node:process"))
        }
        _ => false,
    }
}

/// Whether `expression` is a trusted `URL` constructor: an immutable named
/// import from `url`/`node:url`, or the untouched global `URL`.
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
    url_is_read_only && global_this_member_is_read_only("URL", None, semantic)
}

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
    member.property.name == "URL" && is_global_object_direct(&member.object, semantic)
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
            member.property.name == "Function" && is_global_object_direct(&member.object, semantic)
        }
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression) == Some("Function")
                && is_global_object_direct(&member.object, semantic)
        }
        _ => false,
    }
}

/// Whether every `import.meta` path property (`url`, `dirname`, `filename`) in
/// this module stays unmutated, including through aliases of `import.meta`.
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
                    || !matches!(
                        member.property.name.as_str(),
                        "url" | "dirname" | "filename"
                    )
                {
                    return false;
                }
                return member_is_write_target(parent_id, semantic);
            }
            AstKind::ComputedMemberExpression(member) => {
                if member.object.span() != nodes.kind(current).span() {
                    return false;
                }
                if let Some(name) = ast_util::literal_string(&member.expression)
                    && !matches!(name, "url" | "dirname" | "filename")
                {
                    return false;
                }
                return member_is_write_target(parent_id, semantic);
            }
            _ => return false,
        }
    }
}

fn member_is_write_target(member_id: NodeId, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let span = nodes.kind(member_id).span();
    match nodes.kind(non_paren_parent(member_id, semantic)) {
        AstKind::AssignmentExpression(assignment) => {
            assignment.left.span().contains_inclusive(span)
        }
        AstKind::UpdateExpression(update) => update.argument.span().contains_inclusive(span),
        AstKind::UnaryExpression(unary) => {
            unary.operator == UnaryOperator::Delete
                && unary.argument.span().contains_inclusive(span)
        }
        AstKind::ForInStatement(stmt) => stmt.left.span().contains_inclusive(span),
        AstKind::ForOfStatement(stmt) => stmt.left.span().contains_inclusive(span),
        AstKind::AssignmentTargetWithDefault(_)
        | AstKind::ArrayAssignmentTarget(_)
        | AstKind::ObjectAssignmentTarget(_)
        | AstKind::AssignmentTargetPropertyProperty(_)
        | AstKind::AssignmentTargetRest(_) => true,
        _ => false,
    }
}

fn member_chain_is_mutated(member_id: NodeId, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let mut current = member_id;
    loop {
        if member_is_write_target(current, semantic) {
            return true;
        }
        let span = nodes.kind(current).span();
        let parent_id = non_paren_parent(current, semantic);
        if parent_id == current {
            return false;
        }
        match nodes.kind(parent_id) {
            AstKind::ChainExpression(_) => current = parent_id,
            AstKind::StaticMemberExpression(member)
                if member.object.span().contains_inclusive(span) =>
            {
                current = parent_id;
            }
            AstKind::ComputedMemberExpression(member)
                if member.object.span().contains_inclusive(span) =>
            {
                current = parent_id;
            }
            _ => return false,
        }
    }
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
        AstKind::Function(_) | AstKind::Class(_) => matches!(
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

pub(crate) fn is_export_assignment(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let AstKind::AssignmentExpression(assignment) = nodes.parent_kind(reference.node_id()) else {
        return false;
    };
    let span = nodes.get_node(reference.node_id()).kind().span();
    assignment.right.span() == span && ast_util::is_export_target(assignment)
}

/// Whether the function at `node_id` references an implicit `arguments` binding.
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
        .without_parentheses()
        .get_identifier_reference()
        .is_some_and(|callee| std::ptr::eq(callee, identifier))
}

pub(crate) fn is_member_read(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let span = nodes.get_node(reference.node_id()).kind().span();
    if reference.is_write() || reference.flags().is_member_write_target() {
        return false;
    }
    let member_id = non_paren_parent(reference.node_id(), semantic);
    let is_object = match nodes.kind(member_id) {
        AstKind::StaticMemberExpression(member) => member
            .object
            .without_parentheses()
            .get_identifier_reference()
            .is_some_and(|object| object.span() == span),
        AstKind::ComputedMemberExpression(member) => member
            .object
            .without_parentheses()
            .get_identifier_reference()
            .is_some_and(|object| object.span() == span),
        _ => false,
    };
    is_object && !member_chain_is_mutated(member_id, semantic)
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

/// Whether `symbol` is a confined local function: not exported, not mutated or
/// redeclared, and every reference is a direct call.
pub(crate) fn function_confined(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    let scoping = semantic.scoping();
    !is_exported(symbol, semantic)
        && !scoping.symbol_is_mutated(symbol)
        && scoping.symbol_redeclarations(symbol).is_empty()
        && semantic
            .symbol_references(symbol)
            .all(|reference| is_direct_call_callee(reference, semantic))
}

/// Whether a class method can only be called through `this.<name>` (or
/// `this.#<name>`) inside its own class body.
pub(crate) fn method_confined(
    class_id: NodeId,
    class_body_id: NodeId,
    method: &MethodDefinition<'_>,
    calls: &MethodCalls<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    let scoping = semantic.scoping();
    if scoping.root_scope_flags().contains_direct_eval() {
        return false;
    }
    if let PropertyKey::PrivateIdentifier(private_id) = &method.key {
        return calls.private_is_confined(class_body_id, private_id.name.as_str(), method.r#static);
    }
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
    !is_exported(symbol, semantic)
        && !scoping.symbol_is_mutated(symbol)
        && scoping.symbol_redeclarations(symbol).is_empty()
        && semantic.symbol_references(symbol).next().is_none()
}

/// Whether a binding whose value is a plain object has only non-mutating,
/// non-escaping references.
pub(crate) fn object_references_are_read_only(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    object_references_are_read_only_inner(symbol, semantic, &mut FxHashSet::default())
}

fn object_references_are_read_only_inner(
    symbol: SymbolId,
    semantic: &Semantic<'_>,
    visiting: &mut FxHashSet<SymbolId>,
) -> bool {
    if semantic.scoping().root_scope_flags().contains_direct_eval()
        || is_exported(symbol, semantic)
        || !visiting.insert(symbol)
    {
        return false;
    }
    let ok = semantic.symbol_references(symbol).all(|reference| {
        !reference.is_write()
            && !reference.flags().is_member_write_target()
            && !is_export_assignment(reference, semantic)
            && (is_member_read(reference, semantic)
                || is_safe_object_call_argument(reference, semantic)
                || is_object_destructuring_init(reference, symbol, semantic, visiting))
    });
    visiting.remove(&symbol);
    ok
}

/// Whether a binding whose value is an array has only read-only, non-escaping
/// references (`for..of` iteration, `.length`, pure non-mutating array reads,
/// or non-mutating element indexing).
pub(crate) fn array_references_are_read_only(symbol: SymbolId, semantic: &Semantic<'_>) -> bool {
    if semantic.scoping().root_scope_flags().contains_direct_eval() || is_exported(symbol, semantic)
    {
        return false;
    }
    semantic.symbol_references(symbol).all(|reference| {
        !reference.is_write()
            && !reference.flags().is_member_write_target()
            && !is_export_assignment(reference, semantic)
            && (is_for_of_rhs(reference, semantic)
                || is_safe_array_member_read(reference, semantic))
    })
}

fn is_for_of_rhs(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    let nodes = semantic.nodes();
    let span = nodes.kind(reference.node_id()).span();
    let parent_id = non_paren_parent(reference.node_id(), semantic);
    matches!(
        nodes.kind(parent_id),
        AstKind::ForOfStatement(for_of) if for_of.right.without_parentheses().span() == span
    )
}

fn is_safe_array_member_read(reference: &Reference, semantic: &Semantic<'_>) -> bool {
    if !is_member_read(reference, semantic) {
        return false;
    }
    let nodes = semantic.nodes();
    let member_id = non_paren_parent(reference.node_id(), semantic);
    let member_span = nodes.kind(member_id).span();
    let call_parent = non_paren_parent(member_id, semantic);
    let is_callee = matches!(
        nodes.kind(call_parent),
        AstKind::CallExpression(call) if call.callee.without_parentheses().span() == member_span
    );
    match nodes.kind(member_id) {
        AstKind::StaticMemberExpression(member) => {
            if is_callee {
                matches!(
                    member.property.name.as_str(),
                    "includes" | "indexOf" | "lastIndexOf" | "join" | "slice" | "concat" | "at"
                )
            } else {
                member.property.name == "length"
            }
        }
        AstKind::ComputedMemberExpression(_) => !is_callee,
        _ => false,
    }
}

/// A read-only destructuring binding `const { a, b } = obj;` where every
/// extracted property either holds an immutable primitive or is itself only
/// read without mutation or escape.
fn is_object_destructuring_init(
    reference: &Reference,
    symbol: SymbolId,
    semantic: &Semantic<'_>,
    visiting: &mut FxHashSet<SymbolId>,
) -> bool {
    if reference.is_write() {
        return false;
    }
    let nodes = semantic.nodes();
    let AstKind::VariableDeclarator(declarator) = nodes.parent_kind(reference.node_id()) else {
        return false;
    };
    let BindingPattern::ObjectPattern(pattern) = &declarator.id else {
        return false;
    };
    if pattern.rest.is_some() {
        return false;
    }
    let object_init =
        initializer(symbol, semantic).and_then(|expr| match expr.without_parentheses() {
            Expression::ObjectExpression(obj) => Some(&**obj),
            _ => None,
        });
    pattern.properties.iter().all(|prop| {
        let Some(key) = ast_util::property_key(&prop.key) else {
            return false;
        };
        let BindingPattern::BindingIdentifier(ident) = &prop.value else {
            return false;
        };
        let Some(binding_sym) = ident.symbol_id.get() else {
            return false;
        };
        if semantic.scoping().symbol_is_mutated(binding_sym)
            || !semantic
                .scoping()
                .symbol_redeclarations(binding_sym)
                .is_empty()
        {
            return false;
        }
        let is_primitive_prop =
            object_init.is_some_and(|obj| object_property_is_primitive_literal(obj, key));
        is_primitive_prop || object_references_are_read_only_inner(binding_sym, semantic, visiting)
    })
}

fn object_property_is_primitive_literal(object: &ObjectExpression<'_>, key: &str) -> bool {
    if key == "__proto__" {
        return false;
    }
    for entry in object.properties.iter().rev() {
        match entry {
            ObjectPropertyKind::ObjectProperty(prop) => {
                if prop.key.is_computed() {
                    return false;
                }
                let Some(prop_key) = ast_util::property_key(&prop.key) else {
                    return false;
                };
                if prop_key == "__proto__" {
                    return false;
                }
                if prop_key == key {
                    return matches!(
                        prop.value.without_parentheses(),
                        Expression::StringLiteral(_)
                            | Expression::NumericLiteral(_)
                            | Expression::BooleanLiteral(_)
                            | Expression::NullLiteral(_)
                    );
                }
            }
            ObjectPropertyKind::MethodProperty(method) => {
                if method.key.is_computed() {
                    return false;
                }
                let Some(prop_key) = ast_util::property_key(&method.key) else {
                    return false;
                };
                if prop_key == "__proto__" || prop_key == key {
                    return false;
                }
            }
            ObjectPropertyKind::SpreadProperty(_) => return false,
        }
    }
    false
}

/// Whether `expression` is a webpack/minified opaque numeric-id module binding
/// such as `const o = r(6928);`.
pub(crate) fn is_opaque_module_receiver(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    let Expression::Identifier(identifier) = expression.without_parentheses() else {
        return false;
    };
    let Some(symbol) = referenced_symbol(identifier, semantic.scoping()) else {
        return false;
    };
    let Some(Expression::CallExpression(call)) =
        initializer(symbol, semantic).map(Expression::without_parentheses)
    else {
        return false;
    };
    matches!(
        call.arguments.first().and_then(Argument::as_expression),
        Some(Expression::NumericLiteral(_))
    )
}

/// An object reference passed directly to a confined local function/arrow whose
/// corresponding parameter only reads properties.
fn is_safe_object_call_argument(reference: &Reference, semantic: &Semantic<'_>) -> bool {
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
    if !function_confined(function_symbol, semantic) {
        return false;
    }
    let (params, scope) = match semantic.symbol_declaration(function_symbol).kind() {
        AstKind::Function(function) => (&function.params, function.scope_id.get()),
        AstKind::VariableDeclarator(declarator) => match declarator
            .init
            .as_ref()
            .map(Expression::without_parentheses)
        {
            Some(Expression::ArrowFunctionExpression(arrow)) => {
                (&arrow.params, arrow.scope_id.get())
            }
            Some(Expression::FunctionExpression(function)) => {
                (&function.params, function.scope_id.get())
            }
            _ => return false,
        },
        _ => return false,
    };
    if scope.is_some_and(|scope| semantic.scoping().scope_flags(scope).contains_direct_eval()) {
        return false;
    }
    let Some(param) = params.items.get(index) else {
        return false;
    };
    if param.initializer.is_some() {
        return false;
    }
    let BindingPattern::BindingIdentifier(binding) = &param.pattern else {
        return false;
    };
    let Some(param_symbol) = binding.symbol_id.get() else {
        return false;
    };
    !semantic.scoping().symbol_is_mutated(param_symbol)
        && semantic
            .symbol_references(param_symbol)
            .all(|ref_| is_member_read(ref_, semantic))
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum MethodKey<'a> {
    Public(&'a str),
    Private(&'a str),
}

pub(crate) struct MethodCalls<'a> {
    calls: FxHashMap<(NodeId, MethodKey<'a>, bool), Vec<&'a CallExpression<'a>>>,
    private_uses: FxHashMap<(NodeId, &'a str), usize>,
}

impl<'a> MethodCalls<'a> {
    pub(crate) fn get(
        &self,
        class_body_id: NodeId,
        key: MethodKey<'a>,
        is_static: bool,
    ) -> &[&'a CallExpression<'a>] {
        self.calls
            .get(&(class_body_id, key, is_static))
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn private_is_confined(
        &self,
        class_body_id: NodeId,
        name: &'a str,
        is_static: bool,
    ) -> bool {
        let total_uses = self
            .private_uses
            .get(&(class_body_id, name))
            .copied()
            .unwrap_or(0);
        let direct_calls = self
            .calls
            .get(&(class_body_id, MethodKey::Private(name), is_static))
            .map_or(0, Vec::len);
        total_uses == direct_calls
    }
}

/// Find the owning `ClassBody` node and staticness for a `this` expression
/// inside `node_id`, respecting non-arrow `Function` and nested `Class`
/// boundaries.
fn owning_class_body(node_id: NodeId, semantic: &Semantic<'_>) -> Option<(NodeId, bool)> {
    let nodes = semantic.nodes();
    let call_span = nodes.kind(node_id).span();
    let mut current = node_id;
    loop {
        let parent_id = nodes.parent_id(current);
        if parent_id == current {
            return None;
        }
        match nodes.kind(parent_id) {
            AstKind::Function(_) => {
                let fn_parent_id = nodes.parent_id(parent_id);
                let AstKind::MethodDefinition(method) = nodes.kind(fn_parent_id) else {
                    return None;
                };
                let body_id = nodes.parent_id(fn_parent_id);
                return matches!(nodes.kind(body_id), AstKind::ClassBody(_))
                    .then_some((body_id, method.r#static));
            }
            AstKind::PropertyDefinition(prop) => {
                if !prop
                    .value
                    .as_ref()
                    .is_some_and(|value| value.span().contains_inclusive(call_span))
                {
                    return None;
                }
                let body_id = nodes.parent_id(parent_id);
                return matches!(nodes.kind(body_id), AstKind::ClassBody(_))
                    .then_some((body_id, prop.r#static));
            }
            AstKind::StaticBlock(_) => {
                let body_id = nodes.parent_id(parent_id);
                return matches!(nodes.kind(body_id), AstKind::ClassBody(_))
                    .then_some((body_id, true));
            }
            AstKind::MethodDefinition(_) | AstKind::ClassBody(_) | AstKind::Class(_) => {
                return None;
            }
            // Arrow functions and all other expression/statement nodes inherit
            // lexical `this`, so continue walking up to the enclosing owner.
            _ => current = parent_id,
        }
    }
}

/// Index `this.<method>(...)` and `this.#<method>(...)` calls by owning
/// `ClassBody` `NodeId`, method key, and staticness, while counting every
/// private-field access inside enclosing class bodies.
pub(crate) fn index_method_calls<'a>(semantic: &Semantic<'a>) -> MethodCalls<'a> {
    let nodes = semantic.nodes();
    let mut calls: FxHashMap<(NodeId, MethodKey<'a>, bool), Vec<&'a CallExpression<'a>>> =
        FxHashMap::default();
    let mut private_uses: FxHashMap<(NodeId, &'a str), usize> = FxHashMap::default();

    for node in nodes.iter() {
        match node.kind() {
            AstKind::CallExpression(call) => {
                let key = match call.callee.without_parentheses() {
                    Expression::StaticMemberExpression(member)
                        if matches!(
                            member.object.without_parentheses(),
                            Expression::ThisExpression(_)
                        ) =>
                    {
                        MethodKey::Public(member.property.name.as_str())
                    }
                    Expression::PrivateFieldExpression(field)
                        if matches!(
                            field.object.without_parentheses(),
                            Expression::ThisExpression(_)
                        ) =>
                    {
                        MethodKey::Private(field.field.name.as_str())
                    }
                    _ => continue,
                };
                if let Some((class_body_id, is_static)) = owning_class_body(node.id(), semantic) {
                    calls
                        .entry((class_body_id, key, is_static))
                        .or_default()
                        .push(call);
                }
            }
            AstKind::PrivateFieldExpression(field) => {
                let name = field.field.name.as_str();
                for ancestor in nodes.ancestors(node.id()) {
                    if matches!(ancestor.kind(), AstKind::ClassBody(_)) {
                        *private_uses.entry((ancestor.id(), name)).or_default() += 1;
                    }
                }
            }
            _ => {}
        }
    }

    MethodCalls {
        calls,
        private_uses,
    }
}
