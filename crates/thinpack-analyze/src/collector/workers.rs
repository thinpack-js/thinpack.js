//! `worker_threads` and `threads` worker entry discovery.

use std::path::Path;

use oxc_ast::AstKind;
use oxc_ast::ast::{Argument, Expression, NewExpression, ObjectProperty};
use oxc_semantic::NodeId;
use oxc_span::GetSpan;
use thinpack_resolve::Conditions;

use super::{SpecifierCollector, path_specifier};
use crate::{Warning, WarningHint, ast_util, require, semantic_util, static_path, worker};

impl<'a> SpecifierCollector<'a, '_> {
    /// Record a computed path stored in a static object property. pnpm builds
    /// `workerScriptPath: path.join(__dirname, "worker.js")` and its worker pool
    /// later passes the field to `Worker`; the property is the only static edge.
    fn worker_property(&mut self, property: &ObjectProperty<'_>) {
        if property.key.is_computed() || ast_util::property_key(&property.key).is_none() {
            return;
        }
        let value = property.value.without_parentheses();
        if matches!(
            value,
            Expression::CallExpression(_) | Expression::BinaryExpression(_)
        ) {
            self.record_worker_path(value, property.node_id.get());
        }
    }

    /// Record a static path passed to a `Worker`-named constructor. The callee
    /// may be a namespace member built by a lazy require, as in jest-worker.
    fn worker_static_argument(&mut self, call: &NewExpression<'_>) {
        if worker::constructor(call.callee.without_parentheses(), self.semantic)
            && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
        {
            self.record_worker_path(argument, call.node_id.get());
        }
    }

    fn record_worker_path(&mut self, expression: &Expression<'_>, node: NodeId) {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let path =
            static_path::evaluate_rooted(expression, base, self.semantic, self.path_context())
                .or_else(|| {
                    let returned = worker::method_return(expression, self.semantic)?;
                    static_path::evaluate_module_url(
                        returned,
                        self.path,
                        self.semantic,
                        self.importer_url_is_stable(),
                    )
                });
        let Some(path) = path else {
            return;
        };
        if thinpack_resolve::is_javascript(&path) && self.resolver.is_file(&path) {
            let optional = self.worker_is_guarded(node);
            self.worker_candidates
                .entry(path)
                .and_modify(|current| *current &= optional)
                .or_insert(optional);
        }
    }

    /// Add the worker candidates after the module's builtin references are known.
    pub(super) fn record_worker_modules(&mut self, escaped: bool) {
        let check_threads = escaped || self.program.source_text.contains("threads");
        if self.worker_threads || check_threads {
            for node in self.semantic.nodes().iter() {
                match node.kind() {
                    AstKind::ObjectProperty(property) if self.worker_threads => {
                        self.worker_property(property);
                    }
                    AstKind::NewExpression(call) => {
                        if self.worker_threads {
                            self.worker_entry(call);
                            self.worker_static_argument(call);
                        }
                        if check_threads {
                            self.record_threads_worker_call(call);
                        }
                    }
                    _ => {}
                }
            }
        }
        for (path, optional) in std::mem::take(&mut self.worker_candidates) {
            self.add(path_specifier(&path), false, optional, false);
        }
    }

    /// Record a relative worker script passed to `new threads.Worker('./worker')`.
    /// The threads package resolves that path against the caller module at run
    /// time, so the literal argument names a module next to this call.
    fn record_threads_worker_call(&mut self, call: &NewExpression<'a>) {
        let callee = call.callee.without_parentheses();
        let is_threads_worker = match callee {
            Expression::StaticMemberExpression(member) if member.property.name == "Worker" => {
                require::module_source(&member.object, self.semantic) == Some("threads")
            }
            Expression::Identifier(_) => {
                semantic_util::named_import(callee, self.semantic, "Worker", &["threads"])
            }
            _ => false,
        };
        if !is_threads_worker {
            return;
        }
        let Some(argument) = call
            .arguments
            .first()
            .and_then(Argument::as_expression)
            .map(Expression::without_parentheses)
        else {
            return;
        };
        let resolved = if let Expression::StringLiteral(literal) = argument {
            let Some(specifier) = literal.value.as_str() else {
                return;
            };
            if !(specifier.starts_with("./") || specifier.starts_with("../")) {
                return;
            }
            let conditions = Conditions::with_custom(false, self.custom_conditions);
            match self
                .resolver
                .resolve_path_with_conditions(specifier, self.path, conditions)
            {
                Ok(path) => Some(path),
                Err(thinpack_resolve::Error::NotFound) => {
                    self.warnings.push(Warning::with_hint(
                        format!(
                            "{}: threads worker script `{specifier}` is missing",
                            self.path.display()
                        ),
                        false,
                        WarningHint::IncludePath,
                    ));
                    None
                }
                Err(_) => None,
            }
        } else {
            let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
            static_path::evaluate_rooted(argument, base, self.semantic, self.path_context())
        };
        let Some(path) = resolved else {
            return;
        };
        if !thinpack_resolve::is_javascript(&path) || !self.resolver.is_file(&path) {
            return;
        }
        let optional = self.worker_is_guarded(call.node_id.get());
        self.worker_candidates
            .entry(path)
            .and_modify(|current| *current &= optional)
            .or_insert(optional);
    }

    fn worker_is_guarded(&self, node: NodeId) -> bool {
        let nodes = self.semantic.nodes();
        let span = nodes.kind(node).span();
        nodes.ancestors(node).any(|ancestor| {
            matches!(ancestor.kind(), AstKind::TryStatement(statement)
                if statement.block.span.contains_inclusive(span))
        })
    }

    /// Record the module a `new Worker(new URL(...))` call starts as a module
    /// edge, so the worker and everything it imports join the payload. The proof
    /// is the immutable `worker_threads.Worker` and `node:url` imports, the
    /// relative literal, and this module's own unchanged URL; a worker path the
    /// program computes stays a runtime value and still needs an explicit include.
    fn worker_entry(&mut self, call: &NewExpression<'_>) {
        let Some(path) = worker::entry(call, self.semantic, self.path) else {
            return;
        };
        if !self.importer_url_is_stable() {
            return;
        }
        self.add(
            path_specifier(&path),
            true,
            self.worker_is_guarded(call.node_id.get()),
            false,
        );
    }
}
