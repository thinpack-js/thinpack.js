//! Static `worker_threads.Worker` entries named by a module-relative URL.
//!
//! A worker starts a module of its own, so the worker file and everything it
//! imports have to join the payload. Only a named import of Node's `Worker` and
//! a named import of Node's `URL` prove the call: a writable global, a `require`
//! destructure, or a namespace member can be replaced before the call.

use std::path::{Path, PathBuf};

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, CallExpression, Expression, Function, NewExpression, ObjectPropertyKind, Statement,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{ScopeFlags, Semantic, SymbolId};
use thinpack_resolve::normalize;

use crate::require;

/// The path a `new Worker(new URL(<relative>, import.meta.url))` call loads.
///
/// `Worker` has to be the immutable named import from `worker_threads`, `URL`
/// the immutable named import from `url`, and the options have to leave the
/// first argument a filename. A worker path the program computes stays a runtime
/// value and still needs `--include`.
pub(super) fn entry<'a>(
    call: &'a NewExpression<'a>,
    semantic: &Semantic<'a>,
    module: &Path,
) -> Option<PathBuf> {
    if !require::named_import(
        &call.callee,
        semantic,
        "Worker",
        &["worker_threads", "node:worker_threads"],
    ) || !options_are_filename(&call.arguments)
    {
        return None;
    }
    let Expression::NewExpression(url) = call
        .arguments
        .first()?
        .as_expression()?
        .without_parentheses()
    else {
        return None;
    };
    if !require::named_import(&url.callee, semantic, "URL", &["url", "node:url"])
        || !url
            .arguments
            .get(1)
            .and_then(Argument::as_expression)
            .is_some_and(require::is_import_meta_url)
    {
        return None;
    }
    let target = match url
        .arguments
        .first()?
        .as_expression()?
        .without_parentheses()
    {
        Expression::StringLiteral(literal) => literal.value.as_str()?,
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
            template.quasis.first()?.value.cooked?.as_str()?
        }
        _ => return None,
    };
    relative_path(target, module)
}

/// The path a relative URL path names from the directory at `base`.
///
/// An absolute URL, an encoded segment, a query, a fragment, or whitespace the
/// parser strips would need URL evaluation the analyzer does not do; a path join
/// reproduces the remaining literals exactly.
pub(super) fn relative_path_from(literal: &str, base: &Path) -> Option<PathBuf> {
    if literal.starts_with('/')
        || literal.ends_with('/')
        || literal.trim() != literal
        || literal.chars().any(|character| {
            matches!(character, '?' | '#' | '\\' | ':' | '%') || character.is_ascii_control()
        })
    {
        return None;
    }
    let relative = Path::new(literal);
    // A URL that names a directory, or nothing, is not a module. A final `.`
    // segment is a directory URL even though `Path` drops it as a component.
    relative.file_name()?;
    if matches!(literal.rsplit('/').next(), Some("." | "..")) {
        return None;
    }
    Some(normalize(&base.join(relative)))
}

/// [`relative_path_from`] for a URL based at the module file `module`.
fn relative_path(literal: &str, module: &Path) -> Option<PathBuf> {
    relative_path_from(literal, module.parent().unwrap_or_else(|| Path::new("/")))
}

/// Whether the `Worker` options leave the first argument a filename.
///
/// `eval: true` compiles the first argument as source. The constructor defaults
/// `eval` to false, so a plain object literal proves the filename when every
/// property is unambiguous and `eval`, if present, is a boolean `false`. A
/// spread, a computed key, an accessor, `__proto__`, or any other `eval` leaves
/// the effective value unproved.
fn options_are_filename(arguments: &[Argument<'_>]) -> bool {
    let Some(options) = arguments.get(1).and_then(Argument::as_expression) else {
        return true;
    };
    let Some(object) = require::plain_object(options) else {
        return false;
    };
    object.properties.iter().all(|entry| {
        // `plain_object` rejects every other property kind.
        let ObjectPropertyKind::ObjectProperty(property) = entry else {
            return true;
        };
        require::property_key(&property.key) != Some("eval")
            || matches!(
                property.value.without_parentheses(),
                Expression::BooleanLiteral(literal) if !literal.value
            )
    })
}

/// Whether `callee` is a `Worker` constructor from `worker_threads`.
///
/// This admits the forms a bundled `CommonJS` program uses: the immutable named
/// import, a `require('worker_threads')` namespace member, and esbuild's lazy
/// `function _worker_threads() { const data = require('worker_threads'); ...
/// return data; }()` wrapper. A same-named class or a namespace from another
/// module proves nothing.
pub(super) fn constructor(callee: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match callee.without_parentheses() {
        Expression::Identifier(identifier) if identifier.name == "Worker" => require::named_import(
            callee,
            semantic,
            "Worker",
            &["worker_threads", "node:worker_threads"],
        ),
        Expression::StaticMemberExpression(member) if member.property.name == "Worker" => {
            worker_threads_value(&member.object, semantic)
        }
        _ => false,
    }
}

fn worker_threads_value(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::CallExpression(call) => {
            is_worker_threads_require(&call.callee, &call.arguments, semantic)
                || lazy_worker_threads(call, semantic)
        }
        Expression::Identifier(identifier) => {
            let Some(symbol) = require::referenced_symbol(identifier, semantic.scoping()) else {
                return false;
            };
            match semantic.symbol_declaration(symbol).kind() {
                AstKind::ImportNamespaceSpecifier(specifier) => {
                    matches!(
                        semantic.nodes().parent_kind(specifier.node_id.get()),
                        AstKind::ImportDeclaration(declaration)
                            if declaration.source.value.as_str()
                                == Some("worker_threads")
                                || declaration.source.value.as_str() == Some("node:worker_threads")
                    )
                }
                _ => require::initializer(symbol, semantic)
                    .is_some_and(|init| worker_threads_value(init, semantic)),
            }
        }
        _ => false,
    }
}

fn is_worker_threads_require(
    callee: &Expression<'_>,
    arguments: &[Argument<'_>],
    semantic: &Semantic<'_>,
) -> bool {
    require::is_runtime_require(callee, semantic)
        && arguments
            .first()
            .and_then(Argument::as_expression)
            .and_then(|argument| require::static_string(argument, semantic))
            .is_some_and(|specifier| {
                matches!(specifier.as_str(), "worker_threads" | "node:worker_threads")
            })
}

/// esbuild's lazy namespace wrapper:
/// `function name() { const data = require("worker_threads"); ... return data; }`.
fn lazy_worker_threads(call: &CallExpression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
        return false;
    };
    let Some(symbol) = require::referenced_symbol(identifier, semantic.scoping()) else {
        return false;
    };
    let Some(function) = function_of(symbol, semantic) else {
        return false;
    };
    if !function.params.items.is_empty() || function.params.rest.is_some() {
        return false;
    }
    let Some(body) = function.body.as_ref() else {
        return false;
    };
    let Some(data) = body.statements.iter().find_map(|statement| {
        let Statement::VariableDeclaration(declaration) = statement else {
            return None;
        };
        declaration.declarations.iter().find_map(|declarator| {
            let init = declarator.init.as_ref()?;
            is_worker_threads_require_of(init, semantic)
                .then(|| declarator.id.get_binding_identifier()?.symbol_id.get())
                .flatten()
        })
    }) else {
        return false;
    };
    let mut returns = Returns {
        data,
        semantic,
        all: true,
        found: false,
    };
    returns.visit_function_body(body);
    returns.all && returns.found
}

fn function_of<'a>(
    symbol: SymbolId,
    semantic: &Semantic<'a>,
) -> Option<&'a oxc_ast::ast::Function<'a>> {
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

fn is_worker_threads_require_of(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::CallExpression(call) = expression.without_parentheses() else {
        return false;
    };
    is_worker_threads_require(&call.callee, &call.arguments, semantic)
}

struct Returns<'s, 'a> {
    data: SymbolId,
    semantic: &'s Semantic<'a>,
    all: bool,
    found: bool,
}

impl<'a> VisitJs<'a> for Returns<'_, 'a> {
    fn visit_function(&mut self, _function: &Function<'a>, _flags: ScopeFlags) {}

    fn visit_arrow_function_expression(
        &mut self,
        _function: &oxc_ast::ast::ArrowFunctionExpression<'a>,
    ) {
    }

    fn visit_return_statement(&mut self, statement: &oxc_ast::ast::ReturnStatement<'a>) {
        let Some(argument) = statement.argument.as_ref() else {
            self.all = false;
            return;
        };
        let Expression::Identifier(identifier) = argument.without_parentheses() else {
            self.all = false;
            return;
        };
        if require::referenced_symbol(identifier, self.semantic.scoping()) == Some(self.data) {
            self.found = true;
        } else {
            self.all = false;
        }
        walk_js::walk_return_statement(self, statement);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_url_paths_reject_literals_the_url_parser_rewrites() {
        let module = Path::new("/app/main.mjs");
        assert_eq!(
            relative_path("./sub/../worker.mjs", module),
            Some(PathBuf::from("/app/worker.mjs"))
        );
        for literal in [
            "/app/worker.mjs",
            "//host/worker.mjs",
            "./worker.mjs?x",
            "./worker.mjs#f",
            "./w%20r.mjs",
            "src\\worker.mjs",
            "c:/worker.mjs",
            ".",
            "..",
            "./worker.mjs/.",
            "./worker.mjs/..",
            "./dir/",
            "",
            " ./worker.mjs",
            "./worker.mjs ",
            "./wor\tker.mjs",
            "./wor\u{0}ker.mjs",
        ] {
            assert_eq!(relative_path(literal, module), None, "{literal:?}");
        }
    }
}
