//! Static string properties of plain object literals.
//!
//! Programs routinely keep a path or a package name in a shared constants
//! object: `path.join(__dirname, options.BANNER)`. The analyzer cannot prove
//! the receiver, but a plain object literal in this module (with a stable
//! binding) or a directly required module (literal values only; assignments
//! after the literal are not tracked) usually supplies the value. Values are
//! collected without following code: only literal strings and templates in a
//! plain object belong here, so a lookup can never approve a computed one.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use oxc_allocator::Allocator;
use oxc_ast::ast::ObjectPropertyKind;
use oxc_ast::ast::{
    Argument, AssignmentExpression, Expression, ImportExpression, ObjectExpression, Program,
    VariableDeclarator,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_parser::Parser;
use oxc_semantic::Semantic;
use oxc_span::SourceType;
use thinpack_resolve::{FileSystem, is_javascript};

use crate::Resolver;
use crate::require;

/// The literal string properties of one module and its relative dependencies.
#[derive(Default)]
pub(super) struct Constants {
    pub local: BTreeMap<String, BTreeSet<String>>,
    pub specifiers: BTreeSet<String>,
}

impl Constants {
    /// Collect object properties and relative module requests in `program`.
    pub(super) fn collect(program: &Program<'_>, semantic: &Semantic<'_>) -> Self {
        if semantic.scoping().root_scope_flags().contains_direct_eval() {
            return Self::default();
        }
        let mut collector = Collector {
            constants: Self::default(),
            semantic,
        };
        collector.visit_program(program);
        collector.constants
    }
}

struct Collector<'s, 'a> {
    constants: Constants,
    semantic: &'s Semantic<'a>,
}

impl<'a> VisitJs<'a> for Collector<'_, 'a> {
    fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
        if let Some(symbol) = declarator
            .id
            .get_binding_identifier()
            .and_then(|identifier| identifier.symbol_id.get())
            && let Some(object) = require::stable_object(symbol, self.semantic)
        {
            collect_object(object, &mut self.constants.local);
        }
        walk_js::walk_variable_declarator(self, declarator);
    }

    fn visit_assignment_expression(&mut self, assignment: &AssignmentExpression<'a>) {
        if require::is_export_target(assignment)
            && let Expression::ObjectExpression(object) = assignment.right.without_parentheses()
        {
            collect_object(object, &mut self.constants.local);
        }
        walk_js::walk_assignment_expression(self, assignment);
    }

    fn visit_import_declaration(&mut self, declaration: &oxc_ast::ast::ImportDeclaration<'a>) {
        self.dependency(declaration.source.value.as_str().unwrap_or_default());
        walk_js::walk_import_declaration(self, declaration);
    }

    fn visit_export_from_declaration(
        &mut self,
        declaration: &oxc_ast::ast::ExportFromDeclaration<'a>,
    ) {
        self.dependency(declaration.source.value.as_str().unwrap_or_default());
        walk_js::walk_export_from_declaration(self, declaration);
    }

    fn visit_import_expression(&mut self, expression: &ImportExpression<'a>) {
        if let Expression::StringLiteral(literal) = &expression.source {
            self.dependency(literal.value.as_str().unwrap_or_default());
        }
        walk_js::walk_import_expression(self, expression);
    }

    fn visit_call_expression(&mut self, call: &oxc_ast::ast::CallExpression<'a>) {
        if require::is_runtime_require(&call.callee, self.semantic)
            && let Some(Argument::StringLiteral(literal)) = call.arguments.first()
        {
            self.dependency(literal.value.as_str().unwrap_or_default());
        }
        walk_js::walk_call_expression(self, call);
    }
}

impl Collector<'_, '_> {
    fn dependency(&mut self, specifier: &str) {
        if specifier.starts_with('.') {
            self.constants.specifiers.insert(specifier.to_owned());
        }
    }
}

/// The literal string an expression always produces, if it is one.
fn literal(expression: &Expression<'_>) -> Option<String> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => literal.value.as_str().map(str::to_owned),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => template
            .quasis
            .first()?
            .value
            .cooked
            .and_then(oxc_str::JSStr::as_str)
            .map(str::to_owned),
        _ => None,
    }
}

/// The literal string properties a JavaScript module defines in object
/// literals. A missing, unreadable, or unparsable file contributes nothing.
pub(super) fn read(path: &Path, fs: &dyn FileSystem) -> BTreeMap<String, BTreeSet<String>> {
    let Ok(bytes) = fs.read(path) else {
        return BTreeMap::new();
    };
    let Ok(source) = String::from_utf8(bytes) else {
        return BTreeMap::new();
    };
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(path).unwrap_or_default();
    let parsed = Parser::new(&allocator, &source, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return BTreeMap::new();
    }
    let mut collector = Properties::default();
    collector.visit_program(&parsed.program);
    collector.values
}

#[derive(Default)]
struct Properties {
    values: BTreeMap<String, BTreeSet<String>>,
}

impl<'a> VisitJs<'a> for Properties {
    fn visit_object_expression(&mut self, object: &ObjectExpression<'a>) {
        collect_object(object, &mut self.values);
        walk_js::walk_object_expression(self, object);
    }
}

fn collect_object(object: &ObjectExpression<'_>, values: &mut BTreeMap<String, BTreeSet<String>>) {
    if !require::plain_object_expression(object) {
        return;
    }
    for entry in &object.properties {
        let ObjectPropertyKind::ObjectProperty(property) = entry else {
            continue;
        };
        if let Some(name) = require::property_key(&property.key)
            && let Some(value) = literal(&property.value)
        {
            values.entry(name.to_owned()).or_default().insert(value);
        }
    }
}

/// Resolve a relative dependency to a JavaScript file in the same payload.
pub(super) fn dependency_file(
    specifier: &str,
    from: &Path,
    lookup: Resolver<'_>,
) -> Option<PathBuf> {
    if !specifier.starts_with('.') {
        return None;
    }
    let resolved = lookup.resolve_path(specifier, from).ok()?;
    (is_javascript(&resolved) && lookup.fs().is_file(&resolved)).then_some(resolved)
}

/// Whether a member-derived specifier names a module this pack can carry.
pub(super) fn resolves(specifier: &str, from: &Path, lookup: Resolver<'_>) -> bool {
    lookup.resolve_path(specifier, from).is_ok()
}
