//! Static evaluation of package-relative path helper functions.
//!
//! Applications commonly keep shipped asset directories behind small exported
//! helpers such as `getPackageDir()` and `getExportTemplateDir()`. The analyzer
//! cannot run that code, but it can follow the deterministic subset made of
//! package-root lookups, path joins, `existsSync` probes and plain control flow.
//! Every unproven expression becomes [`Value::Unknown`], so an environment
//! override or a computed path never turns into a guessed payload file.

use std::path::Path;

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, AssignmentOperator, AssignmentTarget, BinaryOperator, BindingPattern, CallExpression,
    Declaration, Expression, Function, LogicalOperator, Program, Statement, UnaryOperator,
    VariableDeclaration,
};
use oxc_semantic::{Semantic, SymbolId};
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{Conditions, Resolver, normalize};

use crate::path_util::{self, PathValue};
use crate::static_path::{self, PathContext};
use crate::{ast_util, require, semantic_util};

/// A value the path-helper evaluator can prove.
#[derive(Clone, Debug)]
enum Value {
    Path(PathValue),
    Text(String),
    Bool(bool),
    Unknown,
}

impl Value {
    fn path_value(&self) -> Option<PathValue> {
        match self {
            Self::Path(value) => Some(value.clone()),
            Self::Text(text) => Some(PathValue::from_str(text)),
            Self::Bool(_) | Self::Unknown => None,
        }
    }

    fn text(&self) -> Option<String> {
        match self {
            Self::Path(value) => value.path().map(|path| path.to_string_lossy().into_owned()),
            Self::Text(text) => Some(text.clone()),
            Self::Bool(value) => Some(value.to_string()),
            Self::Unknown => None,
        }
    }

    fn truthy(&self) -> Option<bool> {
        match self {
            Self::Path(PathValue::CwdRelative) => Some(true),
            Self::Path(value) => value.path().map(|path| !path.as_os_str().is_empty()),
            Self::Text(text) => Some(!text.is_empty()),
            Self::Bool(value) => Some(*value),
            Self::Unknown => None,
        }
    }
}

/// Evaluate an imported zero-argument helper call in the current module.
///
/// Returns the concrete file-system path only when the target module's helper
/// resolves deterministically with the pack's resolver. Results are cached per
/// `(target_module, export_name)` on `ModuleCache`.
pub(crate) fn imported_call(
    module: &Path,
    semantic: &Semantic<'_>,
    context: PathContext<'_>,
    call: &CallExpression<'_>,
) -> Option<PathValue> {
    let (fs, resolver, modules, scratch) = (
        context.fs?,
        context.resolver?,
        context.modules?,
        context.scratch?,
    );
    if !call.arguments.is_empty() {
        return None;
    }
    let Expression::Identifier(identifier) = ast_util::call_callee(&call.callee) else {
        return None;
    };
    let symbol = semantic_util::referenced_symbol(identifier, semantic.scoping())?;
    let declaration = semantic.symbol_declaration(symbol);
    let AstKind::ImportSpecifier(specifier) = declaration.kind() else {
        return None;
    };
    let AstKind::ImportDeclaration(import) = semantic.nodes().parent_kind(declaration.id()) else {
        return None;
    };
    let exported = specifier.imported.name();
    let source = import.source.value.as_str()?;
    let conditions = Conditions::with_custom(true, context.custom_conditions);
    let target = resolver
        .resolve_path_with_conditions(source, module, conditions)
        .ok()?;
    if !thinpack_resolve::is_javascript(&target) {
        return None;
    }
    modules.imported_path_call(&target, exported.as_str(), fs, resolver, scratch)
}

/// Evaluate an already-parsed target module's exported zero-argument path helper.
pub(crate) fn evaluate_exported(
    target: &Path,
    program: &Program<'_>,
    semantic: &Semantic<'_>,
    exported: &str,
    resolver: &Resolver<'_>,
) -> Option<PathValue> {
    let function = exported_function(program, semantic, exported)?;
    let mut evaluator = Evaluator {
        module: target,
        resolver,
        semantic,
        env: FxHashMap::default(),
        visiting: FxHashSet::default(),
        importer_url_stable: None,
        steps: 0,
        depth: 0,
    };
    let value = evaluator.call_function(function, &[])?.path_value()?;
    Some(match value {
        PathValue::Rooted(path) => PathValue::Rooted(normalize(&path)),
        PathValue::Relative(path) => PathValue::Relative(normalize(&path)),
        PathValue::CwdRelative => PathValue::CwdRelative,
    })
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

fn is_builtin_name(name: &str) -> bool {
    matches!(
        name,
        "existsSync" | "fileURLToPath" | "join" | "resolve" | "dirname" | "basename"
    )
}

fn builtin_modules(name: &str) -> &'static [&'static str] {
    match name {
        "existsSync" => &["fs", "node:fs"],
        "fileURLToPath" => &["url", "node:url"],
        "join" | "resolve" | "dirname" | "basename" => &[
            "path",
            "node:path",
            "path/posix",
            "node:path/posix",
            "path/win32",
            "node:path/win32",
        ],
        _ => &[],
    }
}

struct Evaluator<'a, 'r> {
    module: &'r Path,
    resolver: &'r Resolver<'r>,
    semantic: &'r Semantic<'a>,
    env: FxHashMap<SymbolId, Value>,
    visiting: FxHashSet<SymbolId>,
    importer_url_stable: Option<bool>,
    steps: u32,
    depth: u32,
}

impl<'a> Evaluator<'a, '_> {
    fn importer_url_is_stable(&mut self) -> bool {
        *self
            .importer_url_stable
            .get_or_insert_with(|| semantic_util::importer_url_is_stable(self.semantic))
    }

    fn step(&mut self) -> Option<()> {
        self.steps += 1;
        (self.steps < 10_000).then_some(())
    }

    fn call_function(&mut self, function: &Function<'a>, arguments: &[Value]) -> Option<Value> {
        self.step()?;
        if self.depth >= 64
            || function.r#async
            || function.generator
            || function.params.rest.is_some()
        {
            return None;
        }
        let body = function.body.as_ref()?;
        let parameters = function
            .params
            .items
            .iter()
            .map(|parameter| match &parameter.pattern {
                BindingPattern::BindingIdentifier(binding) => binding.symbol_id.get(),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        for (index, symbol) in parameters.into_iter().enumerate() {
            let value = arguments.get(index).cloned().unwrap_or(Value::Unknown);
            self.env.insert(symbol, value);
        }
        self.depth += 1;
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
            Expression::TaggedTemplateExpression(_) => {
                semantic_util::static_string(expression, self.semantic)
                    .map_or(Value::Unknown, Value::Text)
            }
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
                        semantic_util::referenced_symbol(identifier, self.semantic.scoping())
                {
                    self.env.insert(symbol, value.clone());
                }
                value
            }
            _ => Value::Unknown,
        }
    }

    fn identifier(&mut self, identifier: &oxc_ast::ast::IdentifierReference<'a>) -> Value {
        if let Some(symbol) = semantic_util::referenced_symbol(identifier, self.semantic.scoping())
        {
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
            "__dirname" => Value::Path(PathValue::Rooted(
                self.module
                    .parent()
                    .unwrap_or_else(|| Path::new("/"))
                    .to_path_buf(),
            )),
            "__filename" => Value::Path(PathValue::Rooted(self.module.to_path_buf())),
            _ => Value::Unknown,
        }
    }

    fn member(&mut self, member: &oxc_ast::ast::StaticMemberExpression<'a>) -> Value {
        if matches!(&member.object, Expression::ImportMeta(_))
            && member.property.name == "url"
            && self.importer_url_is_stable()
        {
            return Value::Text(format!("file://{}", self.module.to_string_lossy()));
        }
        Value::Unknown
    }

    fn call(&mut self, call: &CallExpression<'a>) -> Value {
        let callee = ast_util::call_callee(&call.callee);
        match callee {
            Expression::Identifier(identifier) => {
                let name = identifier.name.as_str();
                if is_builtin_name(name)
                    && semantic_util::named_import(
                        callee,
                        self.semantic,
                        name,
                        builtin_modules(name),
                    )
                    && let Some(value) = self.builtin_call(name, call)
                {
                    return value;
                }
                self.local_call(identifier, call)
            }
            Expression::StaticMemberExpression(member) if member.property.name == "includes" => {
                self.includes_call(member, call)
            }
            Expression::StaticMemberExpression(member) => {
                let name = member.property.name.as_str();
                if is_builtin_name(name)
                    && require::module_source(&member.object, self.semantic)
                        .is_some_and(|source| builtin_modules(name).contains(&source))
                    && let Some(value) = self.builtin_call(name, call)
                {
                    return value;
                }
                Value::Unknown
            }
            _ => Value::Unknown,
        }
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
        let Some(PathValue::Rooted(path)) = self.expression(argument).path_value() else {
            return Value::Unknown;
        };
        let path = normalize(&path);
        Value::Bool(self.resolver.is_file(&path) || self.resolver.is_dir(&path))
    }

    fn file_url_call(&mut self, call: &CallExpression<'a>) -> Value {
        let [argument] = call.arguments.as_slice() else {
            return Value::Unknown;
        };
        let Some(argument) = argument.as_expression() else {
            return Value::Unknown;
        };
        if !self.importer_url_is_stable() {
            return Value::Unknown;
        }
        if ast_util::is_import_meta_url(argument) {
            return Value::Path(PathValue::Rooted(self.module.to_path_buf()));
        }
        if let Expression::NewExpression(url) = argument.without_parentheses()
            && semantic_util::is_url_constructor(&url.callee, self.semantic)
            && let Some(path) = static_path::relative_url_path(
                &url.arguments,
                self.module.parent().unwrap_or_else(|| Path::new("/")),
            )
        {
            return Value::Path(PathValue::Rooted(path));
        }
        Value::Unknown
    }

    fn path_builtin_call(&mut self, name: &str, call: &CallExpression<'a>) -> Value {
        let mut arguments = Vec::with_capacity(call.arguments.len());
        for argument in &call.arguments {
            let Some(argument) = argument.as_expression() else {
                return Value::Unknown;
            };
            arguments.push(self.expression(argument));
        }
        Self::path_call(name, &arguments)
    }

    fn local_call(
        &mut self,
        identifier: &oxc_ast::ast::IdentifierReference<'a>,
        call: &CallExpression<'a>,
    ) -> Value {
        let Some(symbol) = semantic_util::referenced_symbol(identifier, self.semantic.scoping())
        else {
            return Value::Unknown;
        };
        let Some(function) = semantic_util::function_of(symbol, self.semantic) else {
            return Value::Unknown;
        };
        let mut arguments = Vec::with_capacity(call.arguments.len());
        for argument in &call.arguments {
            let Some(argument) = argument.as_expression() else {
                return Value::Unknown;
            };
            arguments.push(self.expression(argument));
        }
        self.call_function(function, &arguments)
            .unwrap_or(Value::Unknown)
    }

    fn path_call(name: &str, arguments: &[Value]) -> Value {
        match name {
            "join" => {
                let Some(values) = arguments
                    .iter()
                    .map(Value::path_value)
                    .collect::<Option<Vec<_>>>()
                else {
                    return Value::Unknown;
                };
                Value::Path(path_util::join(&values))
            }
            "resolve" => {
                let Some(values) = arguments
                    .iter()
                    .map(Value::path_value)
                    .collect::<Option<Vec<_>>>()
                else {
                    return Value::Unknown;
                };
                Value::Path(path_util::resolve(&values))
            }
            "dirname" => {
                let [argument] = arguments else {
                    return Value::Unknown;
                };
                let Some(value) = argument.path_value() else {
                    return Value::Unknown;
                };
                path_util::dirname(&value).map_or(Value::Unknown, Value::Path)
            }
            "basename" => {
                let Some(argument) = arguments.first() else {
                    return Value::Unknown;
                };
                let Some(value) = argument.path_value() else {
                    return Value::Unknown;
                };
                let Some(name) = value.path().and_then(Path::file_name) else {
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
            BinaryOperator::Addition => {
                if matches!(left, Value::Path(PathValue::CwdRelative))
                    || matches!(right, Value::Path(PathValue::CwdRelative))
                {
                    return Value::Path(PathValue::CwdRelative);
                }
                match (left.text(), right.text()) {
                    (Some(left), Some(right)) => Value::Text(left + &right),
                    _ => Value::Unknown,
                }
            }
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
