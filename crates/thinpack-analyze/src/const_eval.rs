//! Compile-time constant evaluation for dead-branch elimination.
//!
//! Evaluates literal expressions, logical/strict-equality combinations, and
//! known target-platform constants (`process.platform`, `process.arch`) so
//! unreachable branches are skipped during module graph discovery and
//! capability collection.

use oxc_ast::AstKind;
use oxc_ast::ast::{
    BinaryOperator, BindingPattern, Expression, IdentifierReference, LogicalOperator, UnaryOperator,
};
use oxc_semantic::{IsGlobalReference, Semantic, SymbolId};
use rustc_hash::FxHashSet;

use crate::{TargetPlatform, ast_util, semantic_util};

const MAX_EVAL_DEPTH: u8 = 32;

#[derive(Clone, Copy, Debug)]
enum ConstValue<'a> {
    Bool(bool),
    Number(f64),
    String(&'a str),
    Null,
    Undefined,
    /// Object, array, function, class, or regexp literal: always truthy and non-nullish,
    /// with unknown reference identity for `===`.
    TruthyObject,
}

impl ConstValue<'_> {
    const fn truthiness(self) -> bool {
        match self {
            Self::Bool(value) => value,
            Self::Number(value) => value != 0.0 && !value.is_nan(),
            Self::String(value) => !value.is_empty(),
            Self::Null | Self::Undefined => false,
            Self::TruthyObject => true,
        }
    }

    const fn is_nullish(self) -> bool {
        matches!(self, Self::Null | Self::Undefined)
    }

    fn strict_eq(self, other: Self) -> Option<bool> {
        match (self, other) {
            (Self::TruthyObject, _) | (_, Self::TruthyObject) => None,
            (Self::Bool(a), Self::Bool(b)) => Some(a == b),
            (Self::Number(a), Self::Number(b)) => Some(a == b),
            (Self::String(a), Self::String(b)) => Some(a == b),
            (Self::Null, Self::Null) | (Self::Undefined, Self::Undefined) => Some(true),
            _ => Some(false),
        }
    }
}

/// Evaluates `expression` to a statically known ECMAScript boolean truthiness
/// under `target`, returning `None` when the value depends on runtime state.
pub(crate) fn eval_truthiness(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
    target: TargetPlatform,
) -> Option<bool> {
    EvalContext::new(semantic, full_nodes, target).truthiness(expression, 0)
}

/// Evaluates whether `expression` is statically known to be nullish (`Some(true)`),
/// statically known to be non-nullish (`Some(false)`), or unknown (`None`).
pub(crate) fn eval_nullish(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
    target: TargetPlatform,
) -> Option<bool> {
    if let Some(value) = EvalContext::new(semantic, full_nodes, target).eval(expression, 0) {
        return Some(value.is_nullish());
    }
    matches!(
        expression.without_parentheses(),
        Expression::TemplateLiteral(_)
    )
    .then_some(false)
}

struct EvalContext<'a, 's> {
    semantic: &'s Semantic<'a>,
    full_nodes: bool,
    target: TargetPlatform,
    visiting: FxHashSet<SymbolId>,
}

impl<'a, 's> EvalContext<'a, 's> {
    fn new(semantic: &'s Semantic<'a>, full_nodes: bool, target: TargetPlatform) -> Self {
        Self {
            semantic,
            full_nodes,
            target,
            visiting: FxHashSet::default(),
        }
    }

    fn truthiness(&mut self, expression: &'a Expression<'a>, depth: u8) -> Option<bool> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        match expression.without_parentheses() {
            Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => {
                self.truthiness(&unary.argument, depth + 1).map(|v| !v)
            }
            Expression::LogicalExpression(logical)
                if matches!(logical.operator, LogicalOperator::And | LogicalOperator::Or) =>
            {
                let short = logical.operator == LogicalOperator::Or;
                let left = self.truthiness(&logical.left, depth + 1);
                if left == Some(short) {
                    return Some(short);
                }
                let right = self.truthiness(&logical.right, depth + 1);
                if left == Some(!short) {
                    right
                } else {
                    (right == Some(short)).then_some(short)
                }
            }
            Expression::ConditionalExpression(cond) => {
                let branch = if self.truthiness(&cond.test, depth + 1)? {
                    &cond.consequent
                } else {
                    &cond.alternate
                };
                self.truthiness(branch, depth + 1)
            }
            expr => self.eval(expr, depth).map(ConstValue::truthiness),
        }
    }

    fn eval(&mut self, expression: &'a Expression<'a>, depth: u8) -> Option<ConstValue<'a>> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        if let Some(value) = ast_util::literal_string(expression) {
            return Some(ConstValue::String(value));
        }
        match expression.without_parentheses() {
            Expression::BooleanLiteral(lit) => Some(ConstValue::Bool(lit.value)),
            Expression::NumericLiteral(lit) => Some(ConstValue::Number(lit.value)),
            Expression::NullLiteral(_) => Some(ConstValue::Null),
            Expression::ObjectExpression(_)
            | Expression::ArrayExpression(_)
            | Expression::FunctionExpression(_)
            | Expression::ArrowFunctionExpression(_)
            | Expression::ClassExpression(_)
            | Expression::RegExpLiteral(_) => Some(ConstValue::TruthyObject),
            Expression::Identifier(ident) => self.eval_identifier(ident, depth + 1),
            Expression::StaticMemberExpression(m)
                if is_process_object(&m.object, self.semantic) =>
            {
                self.target_property(m.property.name.as_str())
            }
            Expression::ComputedMemberExpression(m)
                if is_process_object(&m.object, self.semantic) =>
            {
                let ConstValue::String(prop) = self.eval(&m.expression, depth + 1)? else {
                    return None;
                };
                self.target_property(prop)
            }
            Expression::UnaryExpression(unary) => match unary.operator {
                UnaryOperator::LogicalNot => self
                    .truthiness(&unary.argument, depth + 1)
                    .map(|v| ConstValue::Bool(!v)),
                UnaryOperator::Void => Some(ConstValue::Undefined),
                _ => None,
            },
            Expression::BinaryExpression(binary) => {
                let eq = self
                    .eval(&binary.left, depth + 1)?
                    .strict_eq(self.eval(&binary.right, depth + 1)?)?;
                match binary.operator {
                    BinaryOperator::StrictEquality => Some(ConstValue::Bool(eq)),
                    BinaryOperator::StrictInequality => Some(ConstValue::Bool(!eq)),
                    _ => None,
                }
            }
            Expression::LogicalExpression(logical) => {
                let left = self.eval(&logical.left, depth + 1)?;
                let take_right = match logical.operator {
                    LogicalOperator::And => left.truthiness(),
                    LogicalOperator::Or => !left.truthiness(),
                    LogicalOperator::Coalesce => left.is_nullish(),
                };
                if take_right {
                    self.eval(&logical.right, depth + 1)
                } else {
                    Some(left)
                }
            }
            Expression::ConditionalExpression(cond) => {
                let branch = if self.truthiness(&cond.test, depth + 1)? {
                    &cond.consequent
                } else {
                    &cond.alternate
                };
                self.eval(branch, depth + 1)
            }
            _ => None,
        }
    }

    fn eval_identifier(
        &mut self,
        identifier: &'a IdentifierReference<'a>,
        depth: u8,
    ) -> Option<ConstValue<'a>> {
        if identifier.is_global_reference(self.semantic.scoping()) {
            return (identifier.name == "undefined").then_some(ConstValue::Undefined);
        }
        if !self.full_nodes {
            return None;
        }
        let symbol = semantic_util::referenced_symbol(identifier, self.semantic.scoping())?;
        if let Some(prop) = destructured_process_property(symbol, self.semantic) {
            return self.target_property(prop);
        }
        if !self.visiting.insert(symbol) {
            return None;
        }
        let value = semantic_util::initializer(symbol, self.semantic)
            .and_then(|init| self.eval(init, depth));
        self.visiting.remove(&symbol);
        value
    }

    fn target_property(&self, property: &str) -> Option<ConstValue<'a>> {
        let value = match property {
            "platform" if self.target.os != "unknown" => self.target.os,
            "arch" if self.target.arch != "unknown" => self.target.arch,
            _ => return None,
        };
        if self.full_nodes
            && !semantic_util::global_member_is_stable("process", Some(property), self.semantic)
        {
            return None;
        }
        Some(ConstValue::String(value))
    }
}

fn is_process_object(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(id) => {
            id.name == "process" && id.is_global_reference(semantic.scoping())
        }
        Expression::StaticMemberExpression(m) => {
            m.property.name == "process" && semantic_util::is_global_object(&m.object, semantic)
        }
        Expression::ComputedMemberExpression(m) => {
            ast_util::literal_string(&m.expression) == Some("process")
                && semantic_util::is_global_object(&m.object, semantic)
        }
        _ => false,
    }
}

/// Recognizes immutable `const { platform, arch } = process` bindings.
fn destructured_process_property(
    symbol: SymbolId,
    semantic: &Semantic<'_>,
) -> Option<&'static str> {
    let scoping = semantic.scoping();
    if scoping.symbol_is_mutated(symbol) || !scoping.symbol_redeclarations(symbol).is_empty() {
        return None;
    }
    let AstKind::VariableDeclarator(decl) = semantic.symbol_declaration(symbol).kind() else {
        return None;
    };
    let BindingPattern::ObjectPattern(pattern) = &decl.id else {
        return None;
    };
    if !decl
        .init
        .as_ref()
        .is_some_and(|init| is_process_object(init, semantic))
    {
        return None;
    }
    pattern.properties.iter().find_map(|prop| {
        let BindingPattern::BindingIdentifier(binding) = &prop.value else {
            return None;
        };
        if binding.symbol_id.get() != Some(symbol) {
            return None;
        }
        match ast_util::property_key(&prop.key) {
            Some("platform") => Some("platform"),
            Some("arch") => Some("arch"),
            _ => None,
        }
    })
}
