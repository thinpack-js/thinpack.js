//! Module-load callee recognition, `require` alias tracking, specifier
//! evaluation, and same-file wrapper parameter inference.

mod params;
mod specifiers;
mod wrappers;

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, AssignmentOperator, BindingPattern, Expression, IdentifierReference, ObjectExpression,
};
use oxc_semantic::{Scoping, Semantic, SymbolId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::ast_util::property_key;
use crate::semantic_util::{
    initializer, literal_source, named_import, referenced_symbol, static_string,
};

pub(crate) use params::ParameterArguments;
pub(crate) use specifiers::{
    is_package_local_target, selected_bin, selected_bins, specifiers, specifiers_with_member,
};
pub(crate) use wrappers::{
    LateImport, exported_require_wrappers, is_importer_require_call, late_import,
    late_import_bindings, lazy_require_bindings, module_wrapper_external_specifier,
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
                    wrappers::module_wrapper_require(node.id(), entry, semantic)
                {
                    module_wrapper_requires.insert(symbol, dependencies);
                }
            }
            AstKind::CallExpression(call) => {
                wrappers::collect_umd_require_bindings(call, semantic, &mut require_bindings);
            }
            AstKind::Function(function) => {
                params::collect_parameter_specifiers(
                    node.id(),
                    &function.params,
                    function.scope_id.get(),
                    semantic,
                    &mut method_calls,
                    &mut parameter_specifiers,
                );
            }
            AstKind::ArrowFunctionExpression(function) => {
                params::collect_parameter_specifiers(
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
                || wrappers::is_create_require_result(init, semantic)
                || wrappers::is_esbuild_wrapper(init, semantic)
                || wrappers::is_require_fallback(init)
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

pub(crate) fn is_runtime_require(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    expression
        .without_parentheses()
        .get_identifier_reference()
        .is_some_and(|identifier| is_runtime_require_reference(identifier, semantic))
}

pub(super) fn is_runtime_require_reference(
    identifier: &IdentifierReference<'_>,
    semantic: &Semantic<'_>,
) -> bool {
    identifier.name == "require"
        && matches_require_binding(identifier, semantic.scoping(), |symbol| {
            initializer(symbol, semantic)
                .is_some_and(|init| wrappers::is_create_require_result(init, semantic))
        })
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
