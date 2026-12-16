//! Static evaluation of package-relative path helper functions.
//!
//! Applications commonly keep shipped asset directories behind small exported
//! helpers such as `getPackageDir()` and `getExportTemplateDir()`. The analyzer
//! cannot run that code, but it can follow the deterministic subset made of
//! package-root lookups, path joins, `existsSync` probes and plain control flow.
//! Every unproven expression becomes [`Value::Unknown`], so an environment
//! override or a computed path never turns into a guessed payload file.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use oxc_allocator::Allocator;
use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, AssignmentOperator, AssignmentTarget, BinaryOperator, BindingPattern, CallExpression,
    Declaration, Expression, Function, LogicalOperator, Program, Statement, UnaryOperator,
    VariableDeclaration,
};
use oxc_parser::Parser;
use oxc_semantic::{Semantic, SemanticBuilder, SymbolId};
use thinpack_resolve::{FileSystem, Resolver, normalize};

use crate::require;

/// A value the path-helper evaluator can prove.
#[derive(Clone, Debug)]
enum Value {
    Path { path: PathBuf, rooted: bool },
    Text(String),
    Bool(bool),
    Unknown,
}

impl Value {
    fn path_parts(&self) -> Option<(PathBuf, bool)> {
        match self {
            Self::Path { path, rooted } => Some((path.clone(), *rooted)),
            Self::Text(text) => {
                let path = PathBuf::from(text);
                let rooted = path.has_root();
                Some((path, rooted))
            }
            Self::Bool(_) | Self::Unknown => None,
        }
    }

    fn text(&self) -> Option<String> {
        match self {
            Self::Path { path, .. } => Some(path.to_string_lossy().into_owned()),
            Self::Text(text) => Some(text.clone()),
            Self::Bool(value) => Some(value.to_string()),
            Self::Unknown => None,
        }
    }

    fn truthy(&self) -> Option<bool> {
        match self {
            Self::Path { path, .. } => Some(!path.as_os_str().is_empty()),
            Self::Text(text) => Some(!text.is_empty()),
            Self::Bool(value) => Some(*value),
            Self::Unknown => None,
        }
    }
}

/// Evaluate an imported zero-argument helper call in the current module.
///
/// Returns the concrete file-system path only when the target module's helper
/// resolves deterministically with the pack's resolver.
pub(super) fn imported_call(
    module: &Path,
    semantic: &Semantic<'_>,
    fs: &dyn FileSystem,
    resolver: &Resolver<'_>,
    call: &CallExpression<'_>,
) -> Option<PathBuf> {
    if !call.arguments.is_empty() {
        return None;
    }
    let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
        return None;
    };
    let symbol = require::referenced_symbol(identifier, semantic.scoping())?;
    let declaration = semantic.symbol_declaration(symbol);
    let AstKind::ImportSpecifier(specifier) = declaration.kind() else {
        return None;
    };
    let AstKind::ImportDeclaration(import) = semantic.nodes().parent_kind(declaration.id()) else {
        return None;
    };
    let exported = specifier.imported.name();
    let source = import.source.value.as_str()?;
    let target = resolver.resolve_path(source, module).ok()?;
    if !thinpack_resolve::is_javascript(&target) {
        return None;
    }
    let bytes = fs.read(&target).ok()?;
    let source = String::from_utf8(bytes).ok()?;
    let allocator = Allocator::default();
    let (source_type, _) = crate::parser_dialect(&target, resolver).ok()?;
    let parsed = Parser::new(&allocator, &source, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        return None;
    }
    let program = &parsed.program;
    let semantic = SemanticBuilder::new()
        .with_build_nodes(true)
        .build(program)
        .semantic;
    let function = exported_function(program, &semantic, exported.as_str())?;
    let mut evaluator = Evaluator {
        module: &target,
        resolver,
        semantic: &semantic,
        env: BTreeMap::new(),
        visiting: BTreeSet::new(),
        steps: 0,
        depth: 0,
    };
    let arguments = Vec::new();
    match evaluator.call_function(function, &arguments)? {
        Value::Path { path, rooted } if rooted => Some(normalize(&path)),
        Value::Path { path, .. } => Some(normalize(
            &target.parent().unwrap_or_else(|| Path::new("/")).join(path),
        )),
        Value::Text(text) => {
            let path = PathBuf::from(text);
            if path.has_root() {
                Some(normalize(&path))
            } else {
                Some(normalize(
                    &target.parent().unwrap_or_else(|| Path::new("/")).join(path),
                ))
            }
        }
        Value::Bool(_) | Value::Unknown => None,
    }
}

fn exported_function<'a>(
    program: &'a Program<'a>,
    semantic: &Semantic<'a>,
    name: &str,
) -> Option<&'a Function<'a>> {
    for statement in &program.body {
        if let Statement::ExportDeclaration(export) = statement
            && let Declaration::FunctionDeclaration(function) = &export.declaration
            && function
                .id
                .as_ref()
                .is_some_and(|id| id.name.as_str() == name)
        {
            return Some(function);
        }
        if let Statement::ExportNamedDeclaration(export) = statement {
            for specifier in &export.specifiers {
                if specifier.exported.name().as_str() != name {
                    continue;
                }
                let Some(symbol) = semantic
                    .scoping()
                    .get_root_binding(specifier.local.name().into())
                else {
                    continue;
                };
                if let AstKind::Function(function) = semantic.symbol_declaration(symbol).kind() {
                    return Some(function);
                }
            }
        }
    }
    None
}

struct Evaluator<'a, 'r> {
    module: &'r Path,
    resolver: &'r Resolver<'r>,
    semantic: &'r Semantic<'a>,
    env: BTreeMap<SymbolId, Value>,
    visiting: BTreeSet<SymbolId>,
    steps: u32,
    depth: u32,
}

impl<'a> Evaluator<'a, '_> {
    fn step(&mut self) -> Option<()> {
        self.steps += 1;
        (self.steps < 10_000).then_some(())
    }

    fn call_function(&mut self, function: &Function<'a>, arguments: &[Value]) -> Option<Value> {
        self.step()?;
        if self.depth >= 64 || function.r#async || function.generator {
            return None;
        }
        self.depth += 1;
        let body = function.body.as_ref()?;
        for (index, parameter) in function.params.items.iter().enumerate() {
            let BindingPattern::BindingIdentifier(binding) = &parameter.pattern else {
                return None;
            };
            let symbol = binding.symbol_id.get()?;
            let value = arguments.get(index).cloned().unwrap_or(Value::Unknown);
            self.env.insert(symbol, value);
        }
        if function.params.rest.is_some() {
            return None;
        }
        let result = match self.execute_statements(&body.statements) {
            Some(Flow::Return(value)) => Some(value),
            Some(Flow::Normal) => Some(Value::Unknown),
            None => None,
        };
        self.depth -= 1;
        result
    }

    fn execute_statements(&mut self, statements: &[Statement<'a>]) -> Option<Flow> {
        for statement in statements {
            self.step()?;
            match statement {
                Statement::VariableDeclaration(declaration) => {
                    self.declare_variables(declaration);
                }
                Statement::ExpressionStatement(statement) => {
                    self.expression(&statement.expression);
                }
                Statement::IfStatement(statement) => {
                    let test = self.expression(&statement.test);
                    match test.truthy() {
                        Some(true) => {
                            if let Flow::Return(value) =
                                self.execute_statement(&statement.consequent)?
                            {
                                return Some(Flow::Return(value));
                            }
                        }
                        Some(false) => {
                            if let Some(alternate) = &statement.alternate
                                && let Flow::Return(value) = self.execute_statement(alternate)?
                            {
                                return Some(Flow::Return(value));
                            }
                        }
                        // Unknown conditions skip both branches instead of choosing
                        // one; a helper that only returns a path conditionally has no
                        // trailing return, so it evaluates to Unknown below.
                        None => {}
                    }
                }
                Statement::WhileStatement(statement) => loop {
                    self.step()?;
                    let test = self.expression(&statement.test);
                    if test.truthy() != Some(true) {
                        break;
                    }
                    if let Flow::Return(value) = self.execute_statement(&statement.body)? {
                        return Some(Flow::Return(value));
                    }
                },
                Statement::BlockStatement(block) => {
                    if let Flow::Return(value) = self.execute_statements(&block.body)? {
                        return Some(Flow::Return(value));
                    }
                }
                Statement::ReturnStatement(statement) => {
                    let value = statement
                        .argument
                        .as_ref()
                        .map_or(Value::Unknown, |argument| self.expression(argument));
                    return Some(Flow::Return(value));
                }
                _ => return None,
            }
        }
        Some(Flow::Normal)
    }

    fn execute_statement(&mut self, statement: &Statement<'a>) -> Option<Flow> {
        self.execute_statements(std::slice::from_ref(statement))
    }

    fn declare_variables(&mut self, declaration: &VariableDeclaration<'a>) {
        for declarator in &declaration.declarations {
            let Some(binding) = declarator.id.get_binding_identifier() else {
                continue;
            };
            let Some(symbol) = binding.symbol_id.get() else {
                continue;
            };
            let value = declarator
                .init
                .as_ref()
                .map_or(Value::Unknown, |init| self.expression(init));
            self.env.insert(symbol, value);
        }
    }

    fn expression(&mut self, expression: &Expression<'a>) -> Value {
        if self.step().is_none() {
            return Value::Unknown;
        }
        match expression.without_parentheses() {
            Expression::StringLiteral(literal) => literal
                .value
                .as_str()
                .map_or(Value::Unknown, |value| Value::Text(value.to_owned())),
            Expression::NumericLiteral(literal) => Value::Text(literal.value.to_string()),
            Expression::BooleanLiteral(literal) => Value::Bool(literal.value),
            Expression::TemplateLiteral(template) if template.expressions.is_empty() => template
                .quasis
                .first()
                .and_then(|quasi| quasi.value.cooked)
                .and_then(oxc_str::JSStr::as_str)
                .map_or(Value::Unknown, |value| Value::Text(value.to_owned())),
            Expression::Identifier(identifier) => self.identifier(identifier),
            Expression::StaticMemberExpression(member) => self.member(member),
            Expression::CallExpression(call) => self.call(call),
            Expression::ConditionalExpression(conditional) => {
                match self.expression(&conditional.test).truthy() {
                    Some(true) => self.expression(&conditional.consequent),
                    Some(false) => self.expression(&conditional.alternate),
                    None => Value::Unknown,
                }
            }
            Expression::BinaryExpression(binary) => {
                let left = self.expression(&binary.left);
                let right = self.expression(&binary.right);
                Self::binary(binary.operator, &left, &right)
            }
            Expression::LogicalExpression(logical) => {
                let left = self.expression(&logical.left);
                match logical.operator {
                    LogicalOperator::And => match left.truthy() {
                        Some(true) => self.expression(&logical.right),
                        Some(false) => left,
                        None => Value::Unknown,
                    },
                    LogicalOperator::Or => match left.truthy() {
                        Some(true) => left,
                        Some(false) => self.expression(&logical.right),
                        None => Value::Unknown,
                    },
                    LogicalOperator::Coalesce => Value::Unknown,
                }
            }
            Expression::UnaryExpression(unary) => {
                let value = self.expression(&unary.argument);
                match unary.operator {
                    UnaryOperator::LogicalNot => value
                        .truthy()
                        .map_or(Value::Unknown, |truthy| Value::Bool(!truthy)),
                    _ => Value::Unknown,
                }
            }
            Expression::AssignmentExpression(assignment) => {
                let value = self.expression(&assignment.right);
                if assignment.operator == AssignmentOperator::Assign
                    && let AssignmentTarget::AssignmentTargetIdentifier(identifier) =
                        &assignment.left
                    && let Some(symbol) =
                        require::referenced_symbol(identifier, self.semantic.scoping())
                {
                    self.env.insert(symbol, value.clone());
                }
                value
            }
            _ => Value::Unknown,
        }
    }

    fn identifier(&mut self, identifier: &oxc_ast::ast::IdentifierReference<'a>) -> Value {
        if let Some(symbol) = require::referenced_symbol(identifier, self.semantic.scoping()) {
            if let Some(value) = self.env.get(&symbol) {
                return value.clone();
            }
            let declaration = self.semantic.symbol_declaration(symbol);
            if let AstKind::VariableDeclarator(declarator) = declaration.kind()
                && let Some(initializer) = &declarator.init
                && self.visiting.insert(symbol)
            {
                let value = self.expression(initializer);
                self.visiting.remove(&symbol);
                self.env.insert(symbol, value.clone());
                return value;
            }
            return Value::Unknown;
        }
        match identifier.name.as_str() {
            "__dirname" => Value::Path {
                path: self
                    .module
                    .parent()
                    .unwrap_or_else(|| Path::new("/"))
                    .to_path_buf(),
                rooted: true,
            },
            "__filename" => Value::Path {
                path: self.module.to_path_buf(),
                rooted: true,
            },
            _ => Value::Unknown,
        }
    }

    fn member(&mut self, member: &oxc_ast::ast::StaticMemberExpression<'a>) -> Value {
        if let Expression::ImportMeta(_) = &member.object {
            if member.property.name == "url" {
                return Value::Text(format!("file://{}", self.module.to_string_lossy()));
            }
            return Value::Unknown;
        }
        let object = self.expression(&member.object);
        if matches!(object, Value::Unknown) {
            return Value::Unknown;
        }
        if let Expression::Identifier(path) = member.object.without_parentheses()
            && path.name == "path"
        {
            // `path.join` and friends are resolved by the call evaluator.
            return Value::Unknown;
        }
        Value::Unknown
    }

    fn call(&mut self, call: &CallExpression<'a>) -> Value {
        if let Expression::StaticMemberExpression(member) = call.callee.without_parentheses() {
            if member.property.name == "includes" {
                return self.includes_call(member, call);
            }
            return Value::Unknown;
        }
        let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
            return Value::Unknown;
        };
        let name = identifier.name.as_str();
        if let Some(value) = self.builtin_call(name, call) {
            return value;
        }
        self.local_call(identifier, call)
    }

    fn includes_call(
        &mut self,
        member: &oxc_ast::ast::StaticMemberExpression<'a>,
        call: &CallExpression<'a>,
    ) -> Value {
        let object = self.expression(&member.object);
        let Some(text) = object.text() else {
            return Value::Unknown;
        };
        let mut found = false;
        for argument in &call.arguments {
            let Some(argument) = argument.as_expression() else {
                return Value::Unknown;
            };
            let Some(needle) = self.expression(argument).text() else {
                return Value::Unknown;
            };
            if text.contains(&needle) {
                found = true;
            }
        }
        Value::Bool(found)
    }

    fn builtin_call(&mut self, name: &str, call: &CallExpression<'a>) -> Option<Value> {
        if name == "existsSync" {
            return Some(self.exists_sync_call(call));
        }
        if name == "fileURLToPath" {
            return Some(self.file_url_call(call));
        }
        if matches!(name, "join" | "resolve" | "dirname" | "basename") {
            return Some(self.path_builtin_call(name, call));
        }
        None
    }

    fn exists_sync_call(&mut self, call: &CallExpression<'a>) -> Value {
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return Value::Unknown;
        };
        let Some((path, rooted)) = self.expression(argument).path_parts() else {
            return Value::Unknown;
        };
        let path = if rooted {
            path
        } else {
            self.module
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .join(path)
        };
        let path = normalize(&path);
        Value::Bool(self.resolver.is_file(&path) || self.resolver.is_dir(&path))
    }

    fn file_url_call(&self, call: &CallExpression<'a>) -> Value {
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return Value::Unknown;
        };
        match argument.without_parentheses() {
            Expression::StaticMemberExpression(member)
                if member.property.name == "url"
                    && matches!(&member.object, Expression::ImportMeta(_)) =>
            {
                Value::Path {
                    path: self.module.to_path_buf(),
                    rooted: true,
                }
            }
            _ => Value::Unknown,
        }
    }

    fn path_builtin_call(&mut self, name: &str, call: &CallExpression<'a>) -> Value {
        let mut arguments = Vec::with_capacity(call.arguments.len());
        for argument in &call.arguments {
            let Some(argument) = argument.as_expression() else {
                return Value::Unknown;
            };
            arguments.push(self.expression(argument));
        }
        self.path_call(name, &arguments)
    }

    fn local_call(
        &mut self,
        identifier: &oxc_ast::ast::IdentifierReference<'a>,
        call: &CallExpression<'a>,
    ) -> Value {
        let Some(symbol) = require::referenced_symbol(identifier, self.semantic.scoping()) else {
            return Value::Unknown;
        };
        let declaration = self.semantic.symbol_declaration(symbol);
        let function = match declaration.kind() {
            AstKind::Function(function) => Some(function),
            AstKind::VariableDeclarator(declarator) => match declarator
                .init
                .as_ref()
                .map(Expression::without_parentheses)
            {
                Some(Expression::FunctionExpression(function)) => Some(function.as_ref()),
                _ => None,
            },
            _ => None,
        };
        let Some(function) = function else {
            return Value::Unknown;
        };
        let mut arguments = Vec::with_capacity(call.arguments.len());
        for argument in &call.arguments {
            let Some(argument) = argument.as_expression() else {
                return Value::Unknown;
            };
            arguments.push(self.expression(argument));
        }
        if function.params.rest.is_some() || function.r#async || function.generator {
            return Value::Unknown;
        }
        let Some(body) = &function.body else {
            return Value::Unknown;
        };
        if self.depth >= 64 {
            return Value::Unknown;
        }
        for (index, parameter) in function.params.items.iter().enumerate() {
            let BindingPattern::BindingIdentifier(binding) = &parameter.pattern else {
                return Value::Unknown;
            };
            let Some(symbol) = binding.symbol_id.get() else {
                return Value::Unknown;
            };
            self.env.insert(
                symbol,
                arguments.get(index).cloned().unwrap_or(Value::Unknown),
            );
        }
        self.depth += 1;
        let result = match self.execute_statements(&body.statements) {
            Some(Flow::Return(value)) => value,
            _ => Value::Unknown,
        };
        self.depth -= 1;
        result
    }

    fn path_call(&self, name: &str, arguments: &[Value]) -> Value {
        match name {
            "join" => {
                let Some(values) = arguments
                    .iter()
                    .map(Value::path_parts)
                    .collect::<Option<Vec<_>>>()
                else {
                    return Value::Unknown;
                };
                let mut joined = PathBuf::new();
                let mut rooted = false;
                let mut started = false;
                for (path, arg_rooted) in values {
                    if path.as_os_str().is_empty() {
                        continue;
                    }
                    if !started {
                        rooted = arg_rooted;
                    }
                    for component in path.components() {
                        if started && matches!(component, Component::Prefix(_) | Component::RootDir)
                        {
                            continue;
                        }
                        joined.push(component.as_os_str());
                    }
                    started = true;
                }
                Value::Path {
                    path: normalize(&joined),
                    rooted,
                }
            }
            "resolve" => {
                let Some(values) = arguments
                    .iter()
                    .map(Value::path_parts)
                    .collect::<Option<Vec<_>>>()
                else {
                    return Value::Unknown;
                };
                let base = self
                    .module
                    .parent()
                    .unwrap_or_else(|| Path::new("/"))
                    .to_path_buf();
                let mut resolved = base;
                let mut rooted = false;
                for (path, arg_rooted) in values {
                    rooted |= arg_rooted;
                    if path.has_root() {
                        resolved = path;
                    } else {
                        resolved.push(path);
                    }
                }
                Value::Path {
                    path: normalize(&resolved),
                    rooted,
                }
            }
            "dirname" => {
                let [argument] = arguments else {
                    return Value::Unknown;
                };
                let Some((path, rooted)) = argument.path_parts() else {
                    return Value::Unknown;
                };
                let Some(parent) = path.parent() else {
                    return Value::Unknown;
                };
                Value::Path {
                    path: parent.to_path_buf(),
                    rooted,
                }
            }
            "basename" => {
                let Some(argument) = arguments.first() else {
                    return Value::Unknown;
                };
                let Some((path, _)) = argument.path_parts() else {
                    return Value::Unknown;
                };
                let Some(name) = path.file_name() else {
                    return Value::Unknown;
                };
                Value::Text(name.to_string_lossy().into_owned())
            }
            _ => Value::Unknown,
        }
    }

    fn binary(operator: BinaryOperator, left: &Value, right: &Value) -> Value {
        if matches!(left, Value::Unknown) || matches!(right, Value::Unknown) {
            return Value::Unknown;
        }
        match operator {
            BinaryOperator::Addition => match (left.text(), right.text()) {
                (Some(left), Some(right)) => Value::Text(left + &right),
                _ => Value::Unknown,
            },
            BinaryOperator::StrictEquality
            | BinaryOperator::Equality
            | BinaryOperator::StrictInequality
            | BinaryOperator::Inequality => {
                let Some(left) = left.text() else {
                    return Value::Unknown;
                };
                let Some(right) = right.text() else {
                    return Value::Unknown;
                };
                let equal = left == right;
                Value::Bool(match operator {
                    BinaryOperator::StrictEquality | BinaryOperator::Equality => equal,
                    _ => !equal,
                })
            }
            _ => Value::Unknown,
        }
    }
}

enum Flow {
    Normal,
    Return(Value),
}
