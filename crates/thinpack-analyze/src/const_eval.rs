//! Compile-time constant evaluation for dead-branch elimination.
//!
//! Evaluates literal expressions, logical/equality combinations, and known
//! target-platform constants (`process.platform`, `process.arch`) so unreachable
//! branches are skipped during module graph discovery and capability collection.

use std::borrow::Cow;

use oxc_ast::AstKind;
use oxc_ast::ast::{
    BinaryExpression, BinaryOperator, BindingPattern, Expression, IdentifierReference,
    LogicalExpression, LogicalOperator, TemplateLiteral, UnaryExpression, UnaryOperator,
};
use oxc_semantic::{IsGlobalReference, Semantic, SymbolId};
use rustc_hash::FxHashSet;

use crate::{TargetPlatform, ast_util, require, semantic_util};

const MAX_EVAL_DEPTH: u8 = 32;

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ConstValue<'a> {
    Bool(bool),
    Number(f64),
    String(Cow<'a, str>),
    Null,
    Undefined,
}

impl ConstValue<'_> {
    pub(crate) fn truthiness(&self) -> bool {
        match self {
            Self::Bool(value) => *value,
            Self::Number(value) => *value != 0.0 && !value.is_nan(),
            Self::String(value) => !value.is_empty(),
            Self::Null | Self::Undefined => false,
        }
    }

    pub(crate) const fn is_nullish(&self) -> bool {
        matches!(self, Self::Null | Self::Undefined)
    }

    const fn typeof_str(&self) -> &'static str {
        match self {
            Self::Bool(_) => "boolean",
            Self::Number(_) => "number",
            Self::String(_) => "string",
            Self::Null => "object",
            Self::Undefined => "undefined",
        }
    }

    fn to_template_string(&self) -> Option<Cow<'_, str>> {
        match self {
            Self::String(value) => Some(Cow::Borrowed(value.as_ref())),
            Self::Bool(true) => Some(Cow::Borrowed("true")),
            Self::Bool(false) => Some(Cow::Borrowed("false")),
            Self::Null => Some(Cow::Borrowed("null")),
            Self::Undefined => Some(Cow::Borrowed("undefined")),
            Self::Number(_) => None,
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
    let mut ctx = EvalContext::new(semantic, full_nodes, target);
    if let Some(value) = ctx.eval(expression, 0) {
        return Some(value.is_nullish());
    }
    match expression.without_parentheses() {
        Expression::ObjectExpression(_)
        | Expression::ArrayExpression(_)
        | Expression::FunctionExpression(_)
        | Expression::ArrowFunctionExpression(_)
        | Expression::ClassExpression(_)
        | Expression::RegExpLiteral(_)
        | Expression::BigIntLiteral(_)
        | Expression::TemplateLiteral(_) => Some(false),
        _ => None,
    }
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
        let expr = expression.without_parentheses();
        match expr {
            Expression::ObjectExpression(_)
            | Expression::ArrayExpression(_)
            | Expression::FunctionExpression(_)
            | Expression::ArrowFunctionExpression(_)
            | Expression::ClassExpression(_)
            | Expression::RegExpLiteral(_) => return Some(true),
            Expression::BigIntLiteral(literal) => {
                return Some(!is_zero_bigint(literal.value.as_str()));
            }
            Expression::LogicalExpression(logical)
                if matches!(logical.operator, LogicalOperator::And | LogicalOperator::Or) =>
            {
                return self.logical_truthiness(logical, depth + 1);
            }
            Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => {
                return self.truthiness(&unary.argument, depth + 1).map(|v| !v);
            }
            Expression::ConditionalExpression(conditional) => {
                return match self.truthiness(&conditional.test, depth + 1) {
                    Some(true) => self.truthiness(&conditional.consequent, depth + 1),
                    Some(false) => self.truthiness(&conditional.alternate, depth + 1),
                    None => None,
                };
            }
            _ => {}
        }
        self.eval(expr, depth).map(|value| value.truthiness())
    }

    fn logical_truthiness(
        &mut self,
        logical: &'a LogicalExpression<'a>,
        depth: u8,
    ) -> Option<bool> {
        match logical.operator {
            LogicalOperator::And => {
                let left = self.truthiness(&logical.left, depth);
                if left == Some(false) {
                    return Some(false);
                }
                let right = self.truthiness(&logical.right, depth);
                if left == Some(true) {
                    right
                } else if right == Some(false) {
                    Some(false)
                } else {
                    None
                }
            }
            LogicalOperator::Or => {
                let left = self.truthiness(&logical.left, depth);
                if left == Some(true) {
                    return Some(true);
                }
                let right = self.truthiness(&logical.right, depth);
                if left == Some(false) {
                    right
                } else if right == Some(true) {
                    Some(true)
                } else {
                    None
                }
            }
            LogicalOperator::Coalesce => None,
        }
    }

    fn eval(&mut self, expression: &'a Expression<'a>, depth: u8) -> Option<ConstValue<'a>> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        match expression.without_parentheses() {
            Expression::BooleanLiteral(literal) => Some(ConstValue::Bool(literal.value)),
            Expression::NumericLiteral(literal) => Some(ConstValue::Number(literal.value)),
            Expression::StringLiteral(literal) => literal
                .value
                .as_str()
                .map(|value| ConstValue::String(Cow::Borrowed(value))),
            Expression::TemplateLiteral(template) => self.eval_template(template, depth + 1),
            Expression::NullLiteral(_) => Some(ConstValue::Null),
            Expression::Identifier(identifier) => self.eval_identifier(identifier, depth + 1),
            Expression::StaticMemberExpression(member) => {
                let prop = member.property.name.as_str();
                if matches!(prop, "platform" | "arch")
                    && is_process_object(&member.object, self.semantic, self.full_nodes)
                {
                    return self.target_property(prop);
                }
                None
            }
            Expression::ComputedMemberExpression(member) => {
                if is_process_object(&member.object, self.semantic, self.full_nodes)
                    && let Some(ConstValue::String(prop)) = self.eval(&member.expression, depth + 1)
                    && matches!(prop.as_ref(), "platform" | "arch")
                {
                    return self.target_property(prop.as_ref());
                }
                None
            }
            Expression::UnaryExpression(unary) => self.eval_unary(unary, depth + 1),
            Expression::BinaryExpression(binary) => self.eval_binary(binary, depth + 1),
            Expression::LogicalExpression(logical) => self.eval_logical(logical, depth + 1),
            Expression::ConditionalExpression(conditional) => {
                if self.truthiness(&conditional.test, depth + 1)? {
                    self.eval(&conditional.consequent, depth + 1)
                } else {
                    self.eval(&conditional.alternate, depth + 1)
                }
            }
            _ => None,
        }
    }

    fn eval_template(
        &mut self,
        template: &'a TemplateLiteral<'a>,
        depth: u8,
    ) -> Option<ConstValue<'a>> {
        if template.expressions.is_empty() {
            return template
                .quasis
                .first()?
                .value
                .cooked?
                .as_str()
                .map(|value| ConstValue::String(Cow::Borrowed(value)));
        }
        let mut out = String::new();
        for (index, quasi) in template.quasis.iter().enumerate() {
            out.push_str(quasi.value.cooked?.as_str()?);
            if let Some(expr) = template.expressions.get(index) {
                let value = self.eval(expr, depth)?;
                out.push_str(&value.to_template_string()?);
            }
        }
        Some(ConstValue::String(Cow::Owned(out)))
    }

    fn eval_identifier(
        &mut self,
        identifier: &'a IdentifierReference<'a>,
        depth: u8,
    ) -> Option<ConstValue<'a>> {
        if identifier.is_global_reference(self.semantic.scoping()) {
            return match identifier.name.as_str() {
                "undefined" => Some(ConstValue::Undefined),
                "NaN" => Some(ConstValue::Number(f64::NAN)),
                "Infinity" => Some(ConstValue::Number(f64::INFINITY)),
                _ => None,
            };
        }
        if !self.full_nodes {
            return None;
        }
        let symbol = semantic_util::referenced_symbol(identifier, self.semantic.scoping())?;
        if let Some(prop) = imported_process_property(symbol, self.semantic) {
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

    fn eval_unary(&mut self, unary: &'a UnaryExpression<'a>, depth: u8) -> Option<ConstValue<'a>> {
        match unary.operator {
            UnaryOperator::LogicalNot => self
                .truthiness(&unary.argument, depth)
                .map(|value| ConstValue::Bool(!value)),
            UnaryOperator::UnaryNegation => match self.eval(&unary.argument, depth)? {
                ConstValue::Number(n) => Some(ConstValue::Number(-n)),
                _ => None,
            },
            UnaryOperator::UnaryPlus => match self.eval(&unary.argument, depth)? {
                ConstValue::Number(n) => Some(ConstValue::Number(n)),
                _ => None,
            },
            UnaryOperator::Void => Some(ConstValue::Undefined),
            UnaryOperator::Typeof => {
                let value = self.eval(&unary.argument, depth)?;
                Some(ConstValue::String(Cow::Borrowed(value.typeof_str())))
            }
            _ => None,
        }
    }

    fn eval_binary(
        &mut self,
        binary: &'a BinaryExpression<'a>,
        depth: u8,
    ) -> Option<ConstValue<'a>> {
        let left = self.eval(&binary.left, depth)?;
        let right = self.eval(&binary.right, depth)?;
        match binary.operator {
            BinaryOperator::StrictEquality => Some(ConstValue::Bool(strict_equals(&left, &right))),
            BinaryOperator::StrictInequality => {
                Some(ConstValue::Bool(!strict_equals(&left, &right)))
            }
            BinaryOperator::Equality => loose_equals(&left, &right).map(ConstValue::Bool),
            BinaryOperator::Inequality => {
                loose_equals(&left, &right).map(|eq| ConstValue::Bool(!eq))
            }
            BinaryOperator::Addition => match (left, right) {
                (ConstValue::String(a), ConstValue::String(b)) => {
                    Some(ConstValue::String(Cow::Owned(format!("{a}{b}"))))
                }
                (ConstValue::Number(a), ConstValue::Number(b)) => Some(ConstValue::Number(a + b)),
                _ => None,
            },
            _ => None,
        }
    }

    fn eval_logical(
        &mut self,
        logical: &'a LogicalExpression<'a>,
        depth: u8,
    ) -> Option<ConstValue<'a>> {
        let left = self.eval(&logical.left, depth)?;
        match logical.operator {
            LogicalOperator::And => {
                if left.truthiness() {
                    self.eval(&logical.right, depth)
                } else {
                    Some(left)
                }
            }
            LogicalOperator::Or => {
                if left.truthiness() {
                    Some(left)
                } else {
                    self.eval(&logical.right, depth)
                }
            }
            LogicalOperator::Coalesce => {
                if left.is_nullish() {
                    self.eval(&logical.right, depth)
                } else {
                    Some(left)
                }
            }
        }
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
        Some(ConstValue::String(Cow::Borrowed(value)))
    }
}

fn is_process_object(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    full_nodes: bool,
) -> bool {
    match expression.without_parentheses() {
        Expression::Identifier(identifier) => {
            (identifier.name == "process" && identifier.is_global_reference(semantic.scoping()))
                || (full_nodes
                    && matches!(
                        require::module_source(expression, semantic),
                        Some("process" | "node:process")
                    ))
        }
        Expression::StaticMemberExpression(member) => {
            member.property.name == "process"
                && semantic_util::is_global_object(&member.object, semantic)
        }
        Expression::ComputedMemberExpression(member) => {
            ast_util::literal_string(&member.expression) == Some("process")
                && semantic_util::is_global_object(&member.object, semantic)
        }
        Expression::CallExpression(_) => {
            full_nodes
                && matches!(
                    require::module_source(expression, semantic),
                    Some("process" | "node:process")
                )
        }
        _ => false,
    }
}

/// Recognizes `import { platform, arch } from 'node:process'` and immutable
/// `const { platform, arch } = process` bindings.
fn imported_process_property(symbol: SymbolId, semantic: &Semantic<'_>) -> Option<&'static str> {
    let scoping = semantic.scoping();
    if scoping.symbol_is_mutated(symbol) || !scoping.symbol_redeclarations(symbol).is_empty() {
        return None;
    }
    let declaration = semantic.symbol_declaration(symbol);
    match declaration.kind() {
        AstKind::ImportSpecifier(specifier) => {
            let AstKind::ImportDeclaration(import) = semantic.nodes().parent_kind(declaration.id())
            else {
                return None;
            };
            if !matches!(
                import.source.value.as_str(),
                Some("process" | "node:process")
            ) {
                return None;
            }
            match specifier.imported.name().as_str() {
                "platform" => Some("platform"),
                "arch" => Some("arch"),
                _ => None,
            }
        }
        AstKind::VariableDeclarator(declarator) => {
            let init = declarator.init.as_ref()?;
            if !is_process_object(init, semantic, true) {
                return None;
            }
            let BindingPattern::ObjectPattern(pattern) = &declarator.id else {
                return None;
            };
            pattern.properties.iter().find_map(|property| {
                let BindingPattern::BindingIdentifier(binding) = &property.value else {
                    return None;
                };
                if binding.symbol_id.get() != Some(symbol) {
                    return None;
                }
                match ast_util::property_key(&property.key) {
                    Some("platform") => Some("platform"),
                    Some("arch") => Some("arch"),
                    _ => None,
                }
            })
        }
        _ => None,
    }
}

/// ECMAScript `===` / `==` numeric equality (exact IEEE-754 comparison where
/// `-0.0 == 0.0` and `NaN != NaN`).
#[allow(clippy::float_cmp)]
const fn js_number_eq(a: f64, b: f64) -> bool {
    a == b
}

fn strict_equals(left: &ConstValue<'_>, right: &ConstValue<'_>) -> bool {
    match (left, right) {
        (ConstValue::Bool(a), ConstValue::Bool(b)) => a == b,
        (ConstValue::Number(a), ConstValue::Number(b)) => js_number_eq(*a, *b),
        (ConstValue::String(a), ConstValue::String(b)) => a == b,
        (ConstValue::Null, ConstValue::Null) | (ConstValue::Undefined, ConstValue::Undefined) => {
            true
        }
        _ => false,
    }
}

fn loose_equals(left: &ConstValue<'_>, right: &ConstValue<'_>) -> Option<bool> {
    match (left, right) {
        (ConstValue::Bool(a), ConstValue::Bool(b)) => Some(a == b),
        (ConstValue::Number(a), ConstValue::Number(b)) => Some(js_number_eq(*a, *b)),
        (ConstValue::String(a), ConstValue::String(b)) => Some(a == b),
        (ConstValue::Null | ConstValue::Undefined, ConstValue::Null | ConstValue::Undefined) => {
            Some(true)
        }
        (ConstValue::Null | ConstValue::Undefined, _)
        | (_, ConstValue::Null | ConstValue::Undefined) => Some(false),
        _ => None,
    }
}

fn is_zero_bigint(raw: &str) -> bool {
    let digits = raw
        .trim_end_matches('n')
        .strip_prefix("0x")
        .or_else(|| raw.trim_end_matches('n').strip_prefix("0X"))
        .or_else(|| raw.trim_end_matches('n').strip_prefix("0b"))
        .or_else(|| raw.trim_end_matches('n').strip_prefix("0B"))
        .or_else(|| raw.trim_end_matches('n').strip_prefix("0o"))
        .or_else(|| raw.trim_end_matches('n').strip_prefix("0O"))
        .unwrap_or_else(|| raw.trim_end_matches('n'));
    !digits.is_empty() && digits.bytes().all(|b| b == b'0' || b == b'_')
}
