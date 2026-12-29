//! Unified bounded abstract evaluator for constant folding, dead-branch
//! elimination, module identity resolution, filesystem paths, `PathGlob`
//! directories, and bounded same-file parameter propagation.

pub(crate) mod semantic;
pub(crate) mod value;

use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, BinaryOperator, BindingPattern, CallExpression, Expression, ForOfStatement,
    ForStatementLeft, Function, IdentifierReference, LogicalOperator, NewExpression,
    ObjectExpression, ObjectPropertyKind, PropertyKey, Statement, UnaryOperator,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{IsGlobalReference, NodeId, ScopeFlags, Semantic, SymbolId};
use oxc_span::GetSpan;
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{Conditions, Resolver, normalize};

use crate::{TargetPlatform, ast_util, js_string};
use semantic::{MethodCalls, MethodKey};
use value::{
    DynamicSegment, ModuleIdentity, NullishKind, PathValue, Value, extension_from_suffix,
    relative_url_path,
};

/// Maximum recursion depth for expression evaluation.
const MAX_EVAL_DEPTH: u8 = 24;

/// Maximum call-site parameter propagation depth within a single module.
const MAX_PARAM_DEPTH: u8 = 2;

/// Maximum number of entries eagerly materialized for an object or array
/// literal. Larger tables still support direct single-key member lookup.
const MAX_LITERAL_COLLECTION_LEN: usize = 64;

/// Controls whether same-file function/method parameters may propagate
/// arguments from direct call sites in the same module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ParamMode {
    /// Never resolve function parameters from call sites (used for dead-branch
    /// elimination and unproven receivers).
    None,
    /// Only propagate parameters of confined, non-escaping functions/methods
    /// (used for `fs` asset/directory sinks).
    ConfinedOnly,
    /// Propagate direct call-site arguments even when the wrapper escapes,
    /// widening the union with [`Value::Unknown`] so callers still emit a
    /// dynamic diagnostic (used for `require`/`import` sinks).
    AllowEscaping,
}

/// Static directory candidate extracted from a computed `require`/`import`
/// target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ModuleGlob {
    pub(crate) dir: PathBuf,
    pub(crate) extension: Option<String>,
    /// Whether the glob came from a `path.join`/`path.resolve` call expression
    /// (rather than a relative template/concat), used to bound guarded dynamic
    /// imports.
    pub(crate) from_path_call: bool,
}

/// Pure, bounded abstract evaluator for a single parsed module.
pub(crate) struct Evaluator<'a, 's> {
    semantic: &'s Semantic<'a>,
    module_path: &'s Path,
    base: &'s Path,
    target: TargetPlatform,
    resolver: Option<&'s Resolver<'s>>,
    custom_conditions: &'s [String],
    importer_url_stable: bool,
    require_bindings: &'s FxHashSet<SymbolId>,
    method_calls: OnceCell<MethodCalls<'a>>,
    platform_stable: OnceCell<bool>,
    arch_stable: OnceCell<bool>,
    symbol_cache: FxHashMap<SymbolId, Value>,
    read_only_objects: FxHashMap<SymbolId, bool>,
    visiting: FxHashSet<SymbolId>,
    param_depth: u8,
    param_mode: ParamMode,
}

impl<'a, 's> Evaluator<'a, 's> {
    #[expect(
        clippy::too_many_arguments,
        reason = "constructs the per-module evaluator with explicit immutable context"
    )]
    pub(crate) fn new(
        semantic: &'s Semantic<'a>,
        module_path: &'s Path,
        base: &'s Path,
        target: TargetPlatform,
        resolver: Option<&'s Resolver<'s>>,
        custom_conditions: &'s [String],
        importer_url_stable: bool,
        require_bindings: &'s FxHashSet<SymbolId>,
    ) -> Self {
        Self {
            semantic,
            module_path,
            base,
            target,
            resolver,
            custom_conditions,
            importer_url_stable,
            require_bindings,
            method_calls: OnceCell::new(),
            platform_stable: OnceCell::new(),
            arch_stable: OnceCell::new(),
            symbol_cache: FxHashMap::default(),
            read_only_objects: FxHashMap::default(),
            visiting: FxHashSet::default(),
            param_depth: 0,
            param_mode: ParamMode::ConfinedOnly,
        }
    }

    pub(crate) const fn semantic(&self) -> &'s Semantic<'a> {
        self.semantic
    }

    pub(crate) const fn importer_url_stable(&self) -> bool {
        self.importer_url_stable
    }

    /// Evaluate `expression` with confined same-file parameter propagation.
    pub(crate) fn eval(&mut self, expression: &Expression<'a>) -> Value {
        self.eval_with_mode(expression, ParamMode::ConfinedOnly)
    }

    /// Evaluate `expression` under an explicit [`ParamMode`].
    pub(crate) fn eval_with_mode(&mut self, expression: &Expression<'a>, mode: ParamMode) -> Value {
        self.eval_expr_with_mode(expression, mode, 0)
    }

    fn eval_expr_with_mode(
        &mut self,
        expression: &Expression<'a>,
        mode: ParamMode,
        depth: u8,
    ) -> Value {
        let prev = self.param_mode;
        self.param_mode = mode;
        let value = self.eval_expr(expression, depth);
        self.param_mode = prev;
        value
    }

    /// Evaluate `expression` to a statically known ECMAScript truthiness under
    /// `self.target` (without parameter propagation, so dead-branch elimination
    /// never speculates across call sites).
    pub(crate) fn eval_truthiness(&mut self, expression: &Expression<'a>) -> Option<bool> {
        let prev = self.param_mode;
        self.param_mode = ParamMode::None;
        let result = self.truthiness(expression, 0);
        self.param_mode = prev;
        result
    }

    /// Evaluate whether `expression` is statically known to be nullish
    /// (`Some(true)`), non-nullish (`Some(false)`), or unknown (`None`).
    pub(crate) fn eval_nullish(&mut self, expression: &Expression<'a>) -> Option<bool> {
        let prev = self.param_mode;
        self.param_mode = ParamMode::None;
        let result = self.nullish(expression, 0);
        self.param_mode = prev;
        result
    }

    /// Evaluate `expression` to a proven [`ModuleIdentity`], if any.
    pub(crate) fn eval_module_ref(
        &mut self,
        expression: &Expression<'a>,
    ) -> Option<ModuleIdentity> {
        self.eval_module_ref_at(expression, 0)
    }

    fn eval_module_ref_at(
        &mut self,
        expression: &Expression<'a>,
        depth: u8,
    ) -> Option<ModuleIdentity> {
        match self.eval_expr_with_mode(expression, ParamMode::None, depth) {
            Value::ModuleRef(identity) => Some(identity),
            _ => None,
        }
    }

    /// Whether `expression` resolves to the global object (`globalThis`,
    /// `global`, `self`, chained accesses, or immutable aliases / logical
    /// fallbacks thereof).
    pub(crate) fn is_global_object(&mut self, expression: &Expression<'a>) -> bool {
        if semantic::is_global_object_direct(expression, self.semantic) {
            return true;
        }
        match self.eval_with_mode(expression, ParamMode::None) {
            Value::ModuleRef(ModuleIdentity::GlobalObject) => true,
            Value::Union(items) => items
                .iter()
                .any(|item| matches!(item, Value::ModuleRef(ModuleIdentity::GlobalObject))),
            _ => false,
        }
    }

    /// Whether `expression` resolves to `process` (global, `globalThis.process`,
    /// or `require('process')` / `import process from 'node:process'`).
    pub(crate) fn is_process_object(&mut self, expression: &Expression<'a>) -> bool {
        matches!(
            self.eval_module_ref(expression),
            Some(ModuleIdentity::Process)
        )
    }

    /// Whether `call` invokes a proven `fs` or `fs/promises` API in `direct` or
    /// `promises`, returning the canonical API name (e.g. `"fs.readFileSync"`,
    /// `"fs.promises.readFile"`).
    pub(crate) fn match_fs_call(
        &mut self,
        call: &CallExpression<'a>,
        direct: &[&'static str],
        promises: &[&'static str],
    ) -> Option<&'static str> {
        let callee = ast_util::call_callee(&call.callee);
        let identity = self.eval_module_ref(callee)?;
        let (parent, method) = identity.as_member()?;
        match parent {
            ModuleIdentity::FsModule { promises: false } => direct
                .iter()
                .find(|&&name| name == method)
                .map(|&name| fs_api_label(name, false)),
            ModuleIdentity::FsModule { promises: true } => promises
                .iter()
                .find(|&&name| name == method)
                .map(|&name| fs_api_label(name, true)),
            _ => None,
        }
    }

    /// Evaluate a literal module URL expression (`new URL('./asset', import.meta.url)`,
    /// its `.href`, `new URL('./asset', import.meta.resolve('pkg'))`,
    /// `fileURLToPath(...)`, or `import.meta.resolve(...)`) to a local file path.
    pub(crate) fn eval_module_url_path(&mut self, expression: &Expression<'a>) -> Option<PathBuf> {
        self.eval_module_url_path_at(expression, 0)
    }

    fn eval_module_url_path_at(
        &mut self,
        expression: &Expression<'a>,
        depth: u8,
    ) -> Option<PathBuf> {
        if !self.importer_url_stable || depth >= MAX_EVAL_DEPTH {
            return None;
        }
        match expression.without_parentheses() {
            Expression::NewExpression(url) => self.eval_new_url(url, depth),
            Expression::StaticMemberExpression(member) if member.property.name == "href" => {
                let Expression::NewExpression(url) = member.object.without_parentheses() else {
                    return None;
                };
                self.eval_new_url(url, depth)
            }
            Expression::CallExpression(call) => {
                if let Some(arg) = self.file_url_to_path_arg_at(call, depth) {
                    if ast_util::is_import_meta_url(arg) {
                        return Some(self.module_path.to_path_buf());
                    }
                    return self.eval_module_url_path_at(arg, depth + 1);
                }
                if let Some(specifier) = self.import_meta_resolve_specifier_at(call, depth) {
                    return self
                        .resolve_specifier_path(&specifier, true)
                        .and_then(|path| path.normalized_rooted());
                }
                None
            }
            _ => None,
        }
    }

    /// Extract the single argument of a proven `fileURLToPath(...)` call.
    pub(crate) fn file_url_to_path_arg<'e>(
        &mut self,
        call: &'e CallExpression<'a>,
    ) -> Option<&'e Expression<'a>> {
        self.file_url_to_path_arg_at(call, 0)
    }

    fn file_url_to_path_arg_at<'e>(
        &mut self,
        call: &'e CallExpression<'a>,
        depth: u8,
    ) -> Option<&'e Expression<'a>> {
        let callee = ast_util::call_callee(&call.callee);
        let identity = self.eval_module_ref_at(callee, depth)?;
        if !matches!(
            identity.as_member(),
            Some((ModuleIdentity::UrlModule, "fileURLToPath"))
        ) {
            return None;
        }
        let [argument] = call.arguments.as_slice() else {
            return None;
        };
        argument.as_expression()
    }

    /// Extract bounded module-directory candidates from a computed `require` or
    /// `import` target expression (unwrapping `pathToFileURL(...)` and inspecting
    /// assigned values of identifiers).
    pub(crate) fn eval_module_globs(&mut self, expression: &Expression<'a>) -> Vec<ModuleGlob> {
        let target = self.unwrap_path_to_file_url(expression);
        let candidates: Vec<&Expression<'a>> = match target.without_parentheses() {
            Expression::Identifier(identifier) => {
                let Some(symbol) = semantic::referenced_symbol(identifier, self.semantic.scoping())
                else {
                    return Vec::new();
                };
                semantic::assigned_values(symbol, self.semantic)
            }
            _ => vec![target],
        };
        let mut results = Vec::new();
        for candidate in candidates {
            for glob in self.eval_single_module_glob(candidate) {
                if !results.contains(&glob) {
                    results.push(glob);
                }
            }
        }
        results
    }

    /// Unwrap `pathToFileURL(arg)` or `url.pathToFileURL(arg)` when the callee
    /// provably originates from `url` / `node:url`.
    pub(crate) fn unwrap_path_to_file_url<'e>(
        &mut self,
        expression: &'e Expression<'a>,
    ) -> &'e Expression<'a> {
        let Expression::CallExpression(call) = expression.without_parentheses() else {
            return expression;
        };
        let callee = ast_util::call_callee(&call.callee);
        let is_path_to_file_url = matches!(
            self.eval_module_ref(callee)
                .as_ref()
                .and_then(ModuleIdentity::as_member),
            Some((ModuleIdentity::UrlModule, "pathToFileURL"))
        );
        if is_path_to_file_url
            && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
        {
            return argument.without_parentheses();
        }
        expression
    }

    fn eval_single_module_glob(&mut self, expression: &Expression<'a>) -> Vec<ModuleGlob> {
        let expression = expression.without_parentheses();
        let mut out = Vec::new();

        // 1. Rooted PathGlob from unified evaluation (`path.join(__dirname, ...)`,
        //    `${__dirname}/cmds/${name}.js`, `__dirname + '/plugins/' + name + '.js'`).
        let from_path_call = matches!(expression, Expression::CallExpression(call) if self.is_path_join_or_resolve(call));
        let value = self.eval_with_mode(expression, ParamMode::None);
        for part in value.into_parts() {
            if let Value::PathGlob { dir, suffix } = part
                && dir != self.base
                && !self.base.starts_with(&dir)
            {
                let extension = suffix
                    .as_deref()
                    .and_then(extension_from_suffix)
                    .map(str::to_owned);
                out.push(ModuleGlob {
                    dir,
                    extension,
                    from_path_call,
                });
            }
        }
        if !out.is_empty() {
            return out;
        }

        // 2. Module-relative string patterns (`./commands/${name}.js`,
        //    `'./lib/' + name`, `'../ext/'.concat(name, '-ext')`).
        if let Some(glob) = self.eval_relative_module_glob(expression) {
            out.push(glob);
        }
        out
    }

    fn eval_relative_module_glob(&mut self, expression: &Expression<'a>) -> Option<ModuleGlob> {
        match expression.without_parentheses() {
            // Direct relative template literal: only bounded when a literal
            // extension follows the interpolation (e.g. `` `./commands/${name}.js` ``).
            Expression::TemplateLiteral(template) if template.expressions.len() == 1 => {
                let prefix = template.quasis.first()?.value.cooked?.as_str()?;
                let suffix = template.quasis.last()?.value.cooked?.as_str()?;
                let dir = self.relative_module_dir(prefix)?;
                let extension = extension_from_suffix(suffix)?;
                Some(ModuleGlob {
                    dir,
                    extension: Some(extension.to_owned()),
                    from_path_call: false,
                })
            }
            // Binary `+` concatenation: `'./plugins/' + name`,
            // `'./plugins/' + name + '.js'`, or `'./plugins/' + name + '.' + 'js'`.
            Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
                self.eval_relative_addition_glob(expression)
            }
            // Compiler-emitted `'../core-extensions/'.concat(name, '-extension')`.
            Expression::CallExpression(call) => self.eval_relative_concat_glob(call),
            _ => None,
        }
    }

    fn eval_relative_addition_glob(&mut self, expression: &Expression<'a>) -> Option<ModuleGlob> {
        let mut parts = Vec::new();
        if !flatten_addition(expression, &mut parts, 0) {
            return None;
        }
        let mut prefix = String::new();
        let mut first_dynamic = None;
        for (index, part) in parts.iter().enumerate() {
            if let Some(text) = self.eval_with_mode(part, ParamMode::None).exact_string() {
                prefix.push_str(text);
            } else {
                first_dynamic = Some(index);
                break;
            }
        }
        let first_dynamic = first_dynamic?;
        let DynamicSegment::Bounded {
            dir_prefix,
            suffix: first_suffix,
        } = analyze_dynamic_segment(parts[first_dynamic], self.semantic)
        else {
            return None;
        };
        if let Some(sub_dir) = dir_prefix {
            if !prefix.is_empty() && !prefix.ends_with('/') {
                return None;
            }
            prefix.push_str(&sub_dir);
            if !prefix.ends_with('/') {
                prefix.push('/');
            }
        }
        let dir = self.relative_module_dir(&prefix)?;
        let mut trailing_suffix = first_suffix.unwrap_or_default();
        for part in &parts[first_dynamic + 1..] {
            if let Some(text) = self.eval_with_mode(part, ParamMode::None).exact_string() {
                if text.contains(['/', '\\']) || text.contains("..") {
                    return None;
                }
                trailing_suffix.push_str(text);
            } else {
                match analyze_dynamic_segment(part, self.semantic) {
                    DynamicSegment::Bounded {
                        dir_prefix: None,
                        suffix,
                    } => {
                        trailing_suffix = suffix.unwrap_or_default();
                    }
                    _ => return None,
                }
            }
        }
        if trailing_suffix.contains(['/', '\\']) || trailing_suffix.contains("..") {
            return None;
        }
        let extension = (!trailing_suffix.is_empty())
            .then(|| extension_from_suffix(&trailing_suffix).map(str::to_owned))
            .flatten();
        Some(ModuleGlob {
            dir,
            extension,
            from_path_call: false,
        })
    }

    fn eval_relative_concat_glob(&mut self, call: &CallExpression<'a>) -> Option<ModuleGlob> {
        let Expression::StaticMemberExpression(member) = call.callee.without_parentheses() else {
            return None;
        };
        if member.property.name != "concat" {
            return None;
        }
        let mut prefix = self
            .eval_with_mode(&member.object, ParamMode::None)
            .exact_string()?
            .to_owned();
        let mut suffix = String::new();
        let mut dynamic = false;
        for argument in &call.arguments {
            let arg_expr = argument.as_expression()?;
            let evaluated = self.eval_with_mode(arg_expr, ParamMode::None);
            if let Some(text) = evaluated.exact_string() {
                if dynamic {
                    suffix.push_str(text);
                } else {
                    prefix.push_str(text);
                }
            } else if dynamic {
                return None;
            } else {
                dynamic = true;
            }
        }
        if !dynamic || suffix.contains(['/', '\\']) || suffix.contains("..") {
            return None;
        }
        let dir = self.relative_module_dir(&prefix)?;
        let extension = (!suffix.is_empty())
            .then(|| extension_from_suffix(&suffix).map(str::to_owned))
            .flatten();
        Some(ModuleGlob {
            dir,
            extension,
            from_path_call: false,
        })
    }

    fn relative_module_dir(&self, prefix: &str) -> Option<PathBuf> {
        if !thinpack_resolve::is_relative_specifier(prefix) || !prefix.ends_with('/') {
            return None;
        }
        let dir = normalize(&self.base.join(prefix));
        (dir != self.base && !self.base.starts_with(&dir)).then_some(dir)
    }

    fn is_path_join_or_resolve(&mut self, call: &CallExpression<'a>) -> bool {
        let callee = ast_util::call_callee(&call.callee);
        self.match_path_helper(callee)
            .is_some_and(|helper| matches!(helper, PathHelper::Join | PathHelper::Resolve))
    }

    // --- Core expression evaluation ---

    fn truthiness(&mut self, expression: &Expression<'a>, depth: u8) -> Option<bool> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        match expression.get_inner_expression() {
            Expression::ObjectExpression(_)
            | Expression::ArrayExpression(_)
            | Expression::FunctionExpression(_)
            | Expression::ArrowFunctionExpression(_)
            | Expression::ClassExpression(_)
            | Expression::RegExpLiteral(_) => Some(true),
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
            expr => self.eval_expr(expr, depth).truthiness(),
        }
    }

    fn nullish(&mut self, expression: &Expression<'a>, depth: u8) -> Option<bool> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        match expression.get_inner_expression() {
            Expression::TemplateLiteral(_)
            | Expression::ObjectExpression(_)
            | Expression::ArrayExpression(_)
            | Expression::FunctionExpression(_)
            | Expression::ArrowFunctionExpression(_)
            | Expression::ClassExpression(_)
            | Expression::RegExpLiteral(_) => Some(false),
            expr => self.eval_expr(expr, depth).is_nullish(),
        }
    }

    fn eval_expr(&mut self, expression: &Expression<'a>, depth: u8) -> Value {
        if depth >= MAX_EVAL_DEPTH {
            return Value::Unknown;
        }
        match expression.without_parentheses() {
            Expression::BooleanLiteral(lit) => Value::Bool(lit.value),
            Expression::NumericLiteral(lit) => Value::Number(lit.value),
            Expression::NullLiteral(_) => Value::Nullish(NullishKind::Null),
            Expression::StringLiteral(lit) => Value::String(js_string(lit.value)),
            Expression::TemplateLiteral(template) => self.eval_template(template, false, depth + 1),
            Expression::TaggedTemplateExpression(tagged)
                if semantic::is_string_raw_tag(&tagged.tag, self.semantic) =>
            {
                self.eval_template(&tagged.quasi, true, depth + 1)
            }
            Expression::ObjectExpression(object) => self.eval_object(object, depth + 1),
            Expression::ArrayExpression(array) => self.eval_array(array, depth + 1),
            Expression::Identifier(ident) => self.eval_identifier(ident, depth + 1),
            Expression::UnaryExpression(unary) => match unary.operator {
                UnaryOperator::LogicalNot => self
                    .truthiness(&unary.argument, depth + 1)
                    .map_or(Value::Unknown, |v| Value::Bool(!v)),
                UnaryOperator::Void => Value::Nullish(NullishKind::Undefined),
                _ => Value::Unknown,
            },
            Expression::BinaryExpression(binary) => self.eval_binary(binary, depth + 1),
            Expression::LogicalExpression(logical) => self.eval_logical(logical, depth + 1),
            Expression::ConditionalExpression(cond) => self.eval_conditional(cond, depth + 1),
            Expression::StaticMemberExpression(member) => {
                self.eval_member(&member.object, member.property.name.as_str(), depth + 1)
            }
            Expression::ComputedMemberExpression(member) => {
                let key_val = self.eval_expr(&member.expression, depth + 1);
                let Some(key) = key_val.exact_string() else {
                    return Value::Unknown;
                };
                self.eval_member(&member.object, key, depth + 1)
            }
            Expression::CallExpression(call) => self.eval_call(call, depth + 1),
            Expression::NewExpression(new_expr) => self
                .eval_new_url(new_expr, depth + 1)
                .map_or(Value::Unknown, |path| Value::Path(PathValue::Rooted(path))),
            Expression::AwaitExpression(await_expr) => {
                if let Expression::ImportExpression(import_expr) =
                    await_expr.argument.without_parentheses()
                    && let Some(specifier) = self
                        .eval_expr(&import_expr.source, depth + 1)
                        .exact_string()
                {
                    return Value::ModuleRef(ModuleIdentity::from_specifier(specifier));
                }
                Value::Unknown
            }
            Expression::SequenceExpression(seq) => {
                if let [first, target] = seq.expressions.as_slice()
                    && matches!(
                        first.without_parentheses(),
                        Expression::NumericLiteral(literal) if literal.value == 0.0
                    )
                {
                    self.eval_expr(target, depth + 1)
                } else {
                    Value::Unknown
                }
            }
            _ => Value::Unknown,
        }
    }

    fn eval_template(
        &mut self,
        template: &oxc_ast::ast::TemplateLiteral<'a>,
        raw: bool,
        depth: u8,
    ) -> Value {
        let mut acc: Option<Value> = None;
        for (index, quasi) in template.quasis.iter().enumerate() {
            let text = if raw {
                quasi.value.raw.as_str().to_owned()
            } else {
                let Some(cooked) = quasi.value.cooked else {
                    return Value::Unknown;
                };
                js_string(cooked)
            };
            acc = Some(match acc {
                None => Value::String(text),
                Some(prev) => {
                    if text.is_empty() {
                        prev
                    } else {
                        Value::concat(prev, Value::String(text))
                    }
                }
            });
            if let Some(expr) = template.expressions.get(index) {
                let part = self.eval_expr(expr, depth);
                acc = Some(match acc {
                    None => part,
                    Some(prev) => {
                        if matches!(&prev, Value::String(s) if s.is_empty()) {
                            part
                        } else {
                            Value::concat(prev, part)
                        }
                    }
                });
            }
        }
        acc.unwrap_or_else(|| Value::String(String::new()))
    }

    fn eval_object(&mut self, object: &ObjectExpression<'a>, depth: u8) -> Value {
        if object.properties.len() > MAX_LITERAL_COLLECTION_LEN
            || !ast_util::plain_object_expression(object)
        {
            return Value::Unknown;
        }
        let mut map = BTreeMap::new();
        for entry in &object.properties {
            let ObjectPropertyKind::ObjectProperty(property) = entry else {
                return Value::Unknown;
            };
            let Some(key) = ast_util::property_key(&property.key) else {
                return Value::Unknown;
            };
            let value = self.eval_expr(&property.value, depth);
            map.insert(key.to_owned(), value);
        }
        Value::Object(map)
    }

    fn eval_array(&mut self, array: &oxc_ast::ast::ArrayExpression<'a>, depth: u8) -> Value {
        if array.elements.len() > MAX_LITERAL_COLLECTION_LEN {
            return Value::Unknown;
        }
        let mut items = Vec::with_capacity(array.elements.len());
        for element in &array.elements {
            let Some(expr) = element.as_expression() else {
                return Value::Unknown;
            };
            items.push(self.eval_expr(expr, depth));
        }
        Value::Array(items)
    }

    fn eval_binary(&mut self, binary: &oxc_ast::ast::BinaryExpression<'a>, depth: u8) -> Value {
        match binary.operator {
            BinaryOperator::Addition => {
                let left = self.eval_expr(&binary.left, depth);
                let right = self.eval_expr(&binary.right, depth);
                Value::concat(left, right)
            }
            BinaryOperator::StrictEquality | BinaryOperator::StrictInequality => {
                let left = self.eval_expr(&binary.left, depth);
                let right = self.eval_expr(&binary.right, depth);
                let Some(eq) = left.strict_eq(&right) else {
                    return Value::Unknown;
                };
                Value::Bool(if binary.operator == BinaryOperator::StrictEquality {
                    eq
                } else {
                    !eq
                })
            }
            _ => Value::Unknown,
        }
    }

    fn eval_logical(&mut self, logical: &oxc_ast::ast::LogicalExpression<'a>, depth: u8) -> Value {
        let left = self.eval_expr(&logical.left, depth);
        match logical.operator {
            LogicalOperator::And => match left.truthiness() {
                Some(false) => left,
                Some(true) => self.eval_expr(&logical.right, depth),
                None => Value::Unknown,
            },
            LogicalOperator::Or => match left.truthiness() {
                Some(true) => left,
                Some(false) => self.eval_expr(&logical.right, depth),
                None => {
                    let right = self.eval_expr(&logical.right, depth);
                    Value::union([left, right])
                }
            },
            LogicalOperator::Coalesce => match left.is_nullish() {
                Some(false) => left,
                Some(true) => self.eval_expr(&logical.right, depth),
                None => {
                    let right = self.eval_expr(&logical.right, depth);
                    Value::union([left, right])
                }
            },
        }
    }

    fn eval_conditional(
        &mut self,
        cond: &oxc_ast::ast::ConditionalExpression<'a>,
        depth: u8,
    ) -> Value {
        match self.truthiness(&cond.test, depth) {
            Some(true) => self.eval_expr(&cond.consequent, depth),
            Some(false) => self.eval_expr(&cond.alternate, depth),
            None => {
                let consequent = self.eval_expr(&cond.consequent, depth);
                let alternate = self.eval_expr(&cond.alternate, depth);
                Value::union([consequent, alternate])
            }
        }
    }

    fn eval_identifier(&mut self, identifier: &IdentifierReference<'a>, depth: u8) -> Value {
        let name = identifier.name.as_str();
        if identifier.is_global_reference(self.semantic.scoping()) {
            return match name {
                "undefined" => Value::Nullish(NullishKind::Undefined),
                "__dirname" => Value::Path(PathValue::Rooted(self.base.to_path_buf())),
                "__filename" => Value::Path(PathValue::Rooted(self.module_path.to_path_buf())),
                "globalThis" | "global" | "self" => Value::ModuleRef(ModuleIdentity::GlobalObject),
                "process" => Value::ModuleRef(ModuleIdentity::Process),
                "require" => Value::ModuleRef(ModuleIdentity::RuntimeRequire),
                _ => Value::Unknown,
            };
        }
        let Some(symbol) = semantic::referenced_symbol(identifier, self.semantic.scoping()) else {
            return Value::Unknown;
        };
        if self.require_bindings.contains(&symbol) {
            return Value::ModuleRef(ModuleIdentity::RuntimeRequire);
        }
        if !self.visiting.insert(symbol) {
            return Value::Unknown;
        }
        let cacheable = matches!(self.param_mode, ParamMode::None)
            && self.is_cacheable_read_only_binding(symbol);
        if cacheable && let Some(cached) = self.symbol_cache.get(&symbol) {
            self.visiting.remove(&symbol);
            return cached.clone();
        }
        let value = self.eval_symbol(symbol, depth);
        self.visiting.remove(&symbol);
        if cacheable && depth < MAX_EVAL_DEPTH / 2 {
            self.symbol_cache.insert(symbol, value.clone());
        }
        value
    }

    fn is_cacheable_read_only_binding(&self, symbol: SymbolId) -> bool {
        let scoping = self.semantic.scoping();
        !scoping.symbol_is_mutated(symbol)
            && scoping.symbol_redeclarations(symbol).is_empty()
            && matches!(
                self.semantic.symbol_declaration(symbol).kind(),
                AstKind::VariableDeclarator(_)
                    | AstKind::ImportSpecifier(_)
                    | AstKind::ImportDefaultSpecifier(_)
                    | AstKind::ImportNamespaceSpecifier(_)
            )
    }

    fn is_object_read_only(&mut self, symbol: SymbolId) -> bool {
        *self
            .read_only_objects
            .entry(symbol)
            .or_insert_with(|| semantic::object_references_are_read_only(symbol, self.semantic))
    }

    fn eval_symbol(&mut self, symbol: SymbolId, depth: u8) -> Value {
        let scoping = self.semantic.scoping();
        let declaration = self.semantic.symbol_declaration(symbol);
        match declaration.kind() {
            // ESM imports
            AstKind::ImportDefaultSpecifier(_) | AstKind::ImportNamespaceSpecifier(_) => {
                let AstKind::ImportDeclaration(import) =
                    self.semantic.nodes().parent_kind(declaration.id())
                else {
                    return Value::Unknown;
                };
                import.source.value.as_str().map_or(Value::Unknown, |src| {
                    Value::ModuleRef(ModuleIdentity::from_specifier(src))
                })
            }
            AstKind::ImportSpecifier(specifier) => {
                let AstKind::ImportDeclaration(import) =
                    self.semantic.nodes().parent_kind(declaration.id())
                else {
                    return Value::Unknown;
                };
                import.source.value.as_str().map_or(Value::Unknown, |src| {
                    Value::ModuleRef(
                        ModuleIdentity::from_specifier(src)
                            .member(specifier.imported.name().as_str()),
                    )
                })
            }
            // Same-file parameter propagation (bounded depth <= 2)
            AstKind::FormalParameter(_) => self.eval_parameter(symbol, declaration.id(), depth),
            // Variable declarations (plain bindings, destructuring, `for..of` loop variables)
            AstKind::VariableDeclarator(declarator) => {
                // `for (const c of candidates)` loop binding
                if declarator.init.is_none() {
                    return self.eval_for_of_binding(symbol, declaration.id(), depth);
                }

                // Destructured object binding: `const { platform } = process`,
                // `const { readFileSync } = require('fs')`, `const { a } = obj`
                if let BindingPattern::ObjectPattern(pattern) = &declarator.id {
                    if scoping.symbol_is_mutated(symbol)
                        || !scoping.symbol_redeclarations(symbol).is_empty()
                    {
                        return Value::Unknown;
                    }
                    let Some(init) = declarator.init.as_ref() else {
                        return Value::Unknown;
                    };
                    let Some(key) = pattern.properties.iter().find_map(|prop| {
                        let BindingPattern::BindingIdentifier(binding) = &prop.value else {
                            return None;
                        };
                        (binding.symbol_id.get() == Some(symbol))
                            .then(|| ast_util::property_key(&prop.key))
                            .flatten()
                    }) else {
                        return Value::Unknown;
                    };
                    let value = self.eval_member(init, key, depth);
                    if contains_object(&value) && !self.is_object_read_only(symbol) {
                        return Value::Unknown;
                    }
                    if contains_array(&value)
                        && !semantic::array_references_are_read_only(symbol, self.semantic)
                    {
                        return Value::Unknown;
                    }
                    return value;
                }

                // Regular immutable binding (including `let x = require(...); x = __toESM(x)`).
                let Some(init) = semantic::module_source_initializer(symbol, self.semantic) else {
                    return Value::Unknown;
                };
                if let Expression::ObjectExpression(object) = init {
                    if object.properties.len() > MAX_LITERAL_COLLECTION_LEN
                        || !ast_util::plain_object_expression(object)
                        || !self.is_object_read_only(symbol)
                    {
                        return Value::Unknown;
                    }
                    return self.eval_object(object, depth);
                }
                let value = self.eval_expr(init, depth);
                // Any binding whose evaluated value contains an Object or Array
                // (including through conditional/logical expressions) must stay
                // unmutated and unescaped so property/element reads remain sound.
                if contains_object(&value) && !self.is_object_read_only(symbol) {
                    return Value::Unknown;
                }
                if contains_array(&value)
                    && !semantic::array_references_are_read_only(symbol, self.semantic)
                {
                    return Value::Unknown;
                }
                value
            }
            _ => Value::Unknown,
        }
    }

    fn eval_for_of_binding(&mut self, symbol: SymbolId, declarator_id: NodeId, depth: u8) -> Value {
        let scoping = self.semantic.scoping();
        if scoping.symbol_is_mutated(symbol) || !scoping.symbol_redeclarations(symbol).is_empty() {
            return Value::Unknown;
        }
        let nodes = self.semantic.nodes();
        let var_decl_id = nodes.parent_id(declarator_id);
        let AstKind::ForOfStatement(for_of) = nodes.parent_kind(var_decl_id) else {
            return Value::Unknown;
        };
        if !matches_single_for_of_binding(for_of, symbol) {
            return Value::Unknown;
        }
        match self.eval_expr(&for_of.right, depth) {
            Value::Array(elements) if !elements.is_empty() => Value::union(elements),
            _ => Value::Unknown,
        }
    }

    fn eval_parameter(&mut self, symbol: SymbolId, param_node_id: NodeId, depth: u8) -> Value {
        if self.param_mode == ParamMode::None || self.param_depth >= MAX_PARAM_DEPTH {
            return Value::Unknown;
        }
        let scoping = self.semantic.scoping();
        let nodes = self.semantic.nodes();
        let Some(param) = nodes.kind(param_node_id).as_formal_parameter() else {
            return Value::Unknown;
        };
        if param.initializer.is_some()
            || !matches!(&param.pattern, BindingPattern::BindingIdentifier(_))
            || scoping.symbol_is_mutated(symbol)
            || !scoping.symbol_redeclarations(symbol).is_empty()
        {
            return Value::Unknown;
        }

        // Locate parameter index and enclosing function / arrow.
        let Some((index, params_id)) = nodes.ancestors(param_node_id).find_map(|node| {
            let formal = node.kind().as_formal_parameters()?;
            let index = formal
                .items
                .iter()
                .position(|item| item.node_id.get() == param_node_id)?;
            Some((index, node.id()))
        }) else {
            return Value::Unknown;
        };
        let fn_node = nodes.parent_node(params_id);
        let fn_id = fn_node.id();
        let (fn_scope, uses_args) = match fn_node.kind() {
            AstKind::Function(function) => (
                function.scope_id.get(),
                semantic::uses_arguments(fn_id, self.semantic),
            ),
            AstKind::ArrowFunctionExpression(arrow) => (arrow.scope_id.get(), false),
            _ => return Value::Unknown,
        };
        if uses_args
            || fn_scope.is_some_and(|scope| scoping.scope_flags(scope).contains_direct_eval())
        {
            return Value::Unknown;
        }

        let (call_args, confined, all_calls_complete) =
            self.collect_param_call_arguments(fn_id, index);
        if call_args.is_empty() {
            return Value::Unknown;
        }
        if self.param_mode == ParamMode::ConfinedOnly && !confined {
            return Value::Unknown;
        }

        self.param_depth += 1;
        let mut values: Vec<Value> = call_args
            .into_iter()
            .map(|arg| self.eval_expr(arg, depth))
            .collect();
        self.param_depth -= 1;

        if !confined || !all_calls_complete {
            values.push(Value::Unknown);
        }
        Value::union(values)
    }

    fn collect_param_call_arguments(
        &self,
        fn_id: NodeId,
        index: usize,
    ) -> (Vec<&'a Expression<'a>>, bool, bool) {
        let nodes = self.semantic.nodes();

        // Class method: `this.<method>(...)` or `this.#<method>(...)` inside the same class body.
        if let AstKind::MethodDefinition(method) = nodes.parent_kind(fn_id) {
            let class_body = nodes.parent_node(method.node_id.get());
            if !matches!(class_body.kind(), AstKind::ClassBody(_)) {
                return (Vec::new(), false, false);
            }
            let method_key = match &method.key {
                PropertyKey::PrivateIdentifier(private_id) => {
                    Some(MethodKey::Private(private_id.name.as_str()))
                }
                _ => ast_util::property_key(&method.key).map(MethodKey::Public),
            };
            let Some(method_key) = method_key else {
                return (Vec::new(), false, false);
            };
            let calls = self
                .method_calls
                .get_or_init(|| semantic::index_method_calls(self.semantic));
            let mut args = Vec::new();
            let mut complete = true;
            for call in calls.get(class_body.id(), method_key, method.r#static) {
                if let Some(arg) = ast_util::call_argument(call, index) {
                    args.push(arg);
                } else {
                    complete = false;
                }
            }
            let confined = semantic::method_confined(
                nodes.parent_id(class_body.id()),
                class_body.id(),
                method,
                calls,
                self.semantic,
            );
            return (args, confined, complete);
        }

        // Named function declaration, function expression, or arrow assigned to a variable.
        let fn_symbol = match nodes.kind(fn_id) {
            AstKind::Function(function) => match nodes.parent_kind(fn_id) {
                AstKind::VariableDeclarator(declaration)
                    if declaration
                        .init
                        .as_ref()
                        .is_some_and(|init| init.span() == function.span) =>
                {
                    declaration
                        .id
                        .get_binding_identifier()
                        .and_then(|ident| ident.symbol_id.get())
                }
                _ => function.id.as_ref().and_then(|id| id.symbol_id.get()),
            },
            AstKind::ArrowFunctionExpression(arrow) => {
                let AstKind::VariableDeclarator(declaration) = nodes.parent_kind(fn_id) else {
                    return (Vec::new(), false, false);
                };
                if declaration
                    .init
                    .as_ref()
                    .is_none_or(|init| init.span() != arrow.span)
                {
                    return (Vec::new(), false, false);
                }
                declaration
                    .id
                    .get_binding_identifier()
                    .and_then(|ident| ident.symbol_id.get())
            }
            _ => None,
        };
        let Some(fn_symbol) = fn_symbol else {
            return (Vec::new(), false, false);
        };

        let mut args = Vec::new();
        let mut complete = true;
        for reference in self.semantic.symbol_references(fn_symbol) {
            if !semantic::is_direct_call_callee(reference, self.semantic) {
                continue;
            }
            let AstKind::CallExpression(call) = nodes.parent_kind(reference.node_id()) else {
                continue;
            };
            if let Some(arg) = ast_util::call_argument(call, index) {
                args.push(arg);
            } else {
                complete = false;
            }
        }
        let confined = semantic::function_confined(fn_symbol, self.semantic);
        (args, confined, complete)
    }

    fn eval_member(&mut self, object: &Expression<'a>, property: &str, depth: u8) -> Value {
        if matches!(object.without_parentheses(), Expression::ImportMeta(_)) {
            if !self.importer_url_stable {
                return Value::Unknown;
            }
            return match property {
                "dirname" => Value::Path(PathValue::Rooted(self.base.to_path_buf())),
                "filename" => Value::Path(PathValue::Rooted(self.module_path.to_path_buf())),
                _ => Value::Unknown,
            };
        }
        if property == "href"
            && let Expression::NewExpression(url) = object.without_parentheses()
            && let Some(path) = self.eval_new_url(url, depth)
        {
            return Value::Path(PathValue::Rooted(path));
        }
        // Direct single-key lookup on an object literal (or read-only binding
        // initialized to an object literal) avoids allocating or evaluating all
        // sibling properties on large lookup tables.
        match object.without_parentheses() {
            Expression::ObjectExpression(obj) => {
                return self.eval_object_property_direct(obj, property, depth);
            }
            Expression::Identifier(ident)
                if !ident.is_global_reference(self.semantic.scoping()) =>
            {
                if let Some(symbol) = semantic::referenced_symbol(ident, self.semantic.scoping())
                    && !self.require_bindings.contains(&symbol)
                    && let Some(Expression::ObjectExpression(obj)) =
                        semantic::initializer(symbol, self.semantic)
                {
                    if !self.is_object_read_only(symbol) || !self.visiting.insert(symbol) {
                        return Value::Unknown;
                    }
                    let value = self.eval_object_property_direct(obj, property, depth);
                    self.visiting.remove(&symbol);
                    return value;
                }
            }
            _ => {}
        }
        let receiver = self.eval_expr(object, depth);
        self.eval_property(&receiver, property)
    }

    fn eval_object_property_direct(
        &mut self,
        object: &ObjectExpression<'a>,
        property: &str,
        depth: u8,
    ) -> Value {
        if property == "__proto__" {
            return Value::Unknown;
        }
        let mut matched: Option<&Expression<'a>> = None;
        for entry in &object.properties {
            let ObjectPropertyKind::ObjectProperty(prop) = entry else {
                return Value::Unknown;
            };
            if prop.key.is_computed() {
                return Value::Unknown;
            }
            let Some(key) = ast_util::property_key(&prop.key) else {
                return Value::Unknown;
            };
            if key == "__proto__" {
                return Value::Unknown;
            }
            if key == property {
                if matched.is_some() {
                    return Value::Unknown;
                }
                matched = Some(&prop.value);
            }
        }
        matched.map_or_else(
            || {
                if is_object_prototype_property(property) {
                    Value::Unknown
                } else {
                    Value::Nullish(NullishKind::Undefined)
                }
            },
            |value| self.eval_expr(value, depth),
        )
    }

    fn eval_property(&self, receiver: &Value, property: &str) -> Value {
        match receiver {
            Value::Object(map) => map.get(property).cloned().unwrap_or_else(|| {
                if is_object_prototype_property(property) {
                    Value::Unknown
                } else {
                    Value::Nullish(NullishKind::Undefined)
                }
            }),
            Value::ModuleRef(ModuleIdentity::Process) => {
                self.target_property(property).map_or_else(
                    || Value::ModuleRef(ModuleIdentity::Process.member(property)),
                    |value| Value::String(value.to_owned()),
                )
            }
            Value::ModuleRef(identity) => Value::ModuleRef(identity.clone().member(property)),
            Value::Union(items) => {
                let mapped: Vec<Value> = items
                    .iter()
                    .map(|item| self.eval_property(item, property))
                    .collect();
                Value::union(mapped)
            }
            _ => Value::Unknown,
        }
    }

    fn target_property(&self, property: &str) -> Option<&'static str> {
        let (value, cell) = match property {
            "platform" if self.target.os != "unknown" => (self.target.os, &self.platform_stable),
            "arch" if self.target.arch != "unknown" => (self.target.arch, &self.arch_stable),
            _ => return None,
        };
        let stable =
            *cell.get_or_init(|| !semantic::process_property_mutated(property, self.semantic));
        stable.then_some(value)
    }

    fn eval_call(&mut self, call: &CallExpression<'a>, depth: u8) -> Value {
        let callee = ast_util::call_callee(&call.callee);

        // Interop wrappers (`__importDefault`, `__importStar`, `__toESM`, ...).
        if semantic::is_interop_helper(callee)
            && let Some(arg) = call.arguments.first().and_then(Argument::as_expression)
        {
            return self.eval_expr(arg, depth);
        }

        // `import.meta.resolve('...')`
        if let Some(specifier) = self.import_meta_resolve_specifier_at(call, depth) {
            if !self.importer_url_stable {
                return Value::Unknown;
            }
            return self
                .resolve_specifier_path(&specifier, true)
                .map_or(Value::Unknown, Value::Path);
        }

        let callee_val = self.eval_expr(callee, depth);
        if let Some(mod_id) = callee_val.as_module_ref()
            && let Some(value) = self.eval_module_ref_call(mod_id, call, depth)
        {
            return value;
        }

        // Webpack/minified bundles load `path` via an opaque numeric module id
        // such as `const o = r(6928); o.join(__dirname, ...)`.
        if let Some(helper) = self.match_opaque_path_helper(callee) {
            return self.eval_path_helper(helper, call, depth);
        }

        // Lazy namespace wrapper: `function _mod() { const data = require("..."); ... return data; }()`
        if call.arguments.is_empty()
            && let Some(identity) = self.eval_lazy_module_wrapper(callee, depth)
        {
            return Value::ModuleRef(identity);
        }

        Value::Unknown
    }

    fn eval_module_ref_call(
        &mut self,
        mod_id: &ModuleIdentity,
        call: &CallExpression<'a>,
        depth: u8,
    ) -> Option<Value> {
        match mod_id {
            ModuleIdentity::RuntimeRequire | ModuleIdentity::ImporterRequire => {
                let value = call
                    .arguments
                    .first()
                    .and_then(Argument::as_expression)
                    .and_then(|arg| {
                        self.eval_expr(arg, depth)
                            .exact_string()
                            .map(|spec| Value::ModuleRef(ModuleIdentity::from_specifier(spec)))
                    })
                    .unwrap_or(Value::Unknown);
                Some(value)
            }
            ModuleIdentity::Member(inner) => match (&inner.0, inner.1.as_str()) {
                (ModuleIdentity::Process, "getBuiltinModule") => {
                    let value = call
                        .arguments
                        .first()
                        .and_then(Argument::as_expression)
                        .and_then(|arg| {
                            self.eval_expr(arg, depth)
                                .exact_string()
                                .map(|spec| Value::ModuleRef(ModuleIdentity::from_specifier(spec)))
                        })
                        .unwrap_or(Value::Unknown);
                    Some(value)
                }
                (ModuleIdentity::Builtin(builtin), "createRequire") if builtin == "module" => {
                    let value = if self.importer_url_stable
                        && call
                            .arguments
                            .first()
                            .and_then(Argument::as_expression)
                            .is_some_and(ast_util::is_import_meta_url)
                    {
                        Value::ModuleRef(ModuleIdentity::ImporterRequire)
                    } else {
                        Value::Unknown
                    };
                    Some(value)
                }
                (ModuleIdentity::UrlModule, "fileURLToPath") => {
                    if !self.importer_url_stable {
                        return Some(Value::Unknown);
                    }
                    let [arg] = call.arguments.as_slice() else {
                        return Some(Value::Unknown);
                    };
                    let Some(arg) = arg.as_expression() else {
                        return Some(Value::Unknown);
                    };
                    if ast_util::is_import_meta_url(arg) {
                        return Some(Value::Path(PathValue::Rooted(
                            self.module_path.to_path_buf(),
                        )));
                    }
                    Some(self.eval_expr(arg, depth))
                }
                (ModuleIdentity::UrlModule, "pathToFileURL") => {
                    let [arg] = call.arguments.as_slice() else {
                        return Some(Value::Unknown);
                    };
                    Some(
                        arg.as_expression()
                            .map_or(Value::Unknown, |expr| self.eval_expr(expr, depth)),
                    )
                }
                (ModuleIdentity::RuntimeRequire, "resolve") => Some(
                    call.arguments
                        .first()
                        .and_then(Argument::as_expression)
                        .and_then(|arg| {
                            self.eval_expr(arg, depth).exact_string().map(str::to_owned)
                        })
                        .and_then(|spec| self.resolve_specifier_path(&spec, false))
                        .map_or(Value::Unknown, Value::Path),
                ),
                (ModuleIdentity::ImporterRequire, "resolve") => Some(if self.importer_url_stable {
                    call.arguments
                        .first()
                        .and_then(Argument::as_expression)
                        .and_then(|arg| {
                            self.eval_expr(arg, depth).exact_string().map(str::to_owned)
                        })
                        .and_then(|spec| self.resolve_specifier_path(&spec, false))
                        .map_or(Value::Unknown, Value::Path)
                } else {
                    Value::Unknown
                }),
                (ModuleIdentity::PathModule, name) => PathHelper::from_name(name)
                    .map(|helper| self.eval_path_helper(helper, call, depth)),
                _ => None,
            },
            _ => None,
        }
    }

    fn eval_path_helper(
        &mut self,
        helper: PathHelper,
        call: &CallExpression<'a>,
        depth: u8,
    ) -> Value {
        if call
            .arguments
            .iter()
            .any(|arg| matches!(arg, Argument::SpreadElement(_)))
        {
            return Value::Unknown;
        }
        match helper {
            PathHelper::Dirname => {
                if call.arguments.len() != 1 {
                    return Value::Unknown;
                }
                let Some(arg) = call.arguments.first().and_then(Argument::as_expression) else {
                    return Value::Unknown;
                };
                let value = self.eval_expr(arg, depth);
                Value::path_dirname(&value)
            }
            PathHelper::Join | PathHelper::Resolve => {
                let mut evaluated = Vec::with_capacity(call.arguments.len());
                for arg in &call.arguments {
                    let Some(expr) = arg.as_expression() else {
                        return Value::Unknown;
                    };
                    evaluated.push(self.eval_expr(expr, depth));
                }
                let last_dynamic = if matches!(evaluated.last(), Some(Value::Unknown))
                    && let Some(expr) = call.arguments.last().and_then(Argument::as_expression)
                {
                    analyze_dynamic_segment(expr, self.semantic)
                } else {
                    DynamicSegment::Bounded {
                        dir_prefix: None,
                        suffix: None,
                    }
                };
                Value::path_combine(
                    &evaluated,
                    matches!(helper, PathHelper::Resolve),
                    &last_dynamic,
                )
            }
        }
    }

    fn match_opaque_path_helper(&self, callee: &Expression<'a>) -> Option<PathHelper> {
        let Expression::StaticMemberExpression(member) = callee else {
            return None;
        };
        let helper = PathHelper::from_name(member.property.name.as_str())?;
        semantic::is_opaque_module_receiver(&member.object, self.semantic).then_some(helper)
    }

    fn match_path_helper(&mut self, callee: &Expression<'a>) -> Option<PathHelper> {
        if let Some(identity) = self.eval_module_ref(callee)
            && let Some((ModuleIdentity::PathModule, name)) = identity.as_member()
        {
            return PathHelper::from_name(name);
        }
        self.match_opaque_path_helper(callee)
    }

    fn eval_lazy_module_wrapper(
        &mut self,
        callee: &Expression<'a>,
        depth: u8,
    ) -> Option<ModuleIdentity> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        let Expression::Identifier(identifier) = callee.without_parentheses() else {
            return None;
        };
        let symbol = semantic::referenced_symbol(identifier, self.semantic.scoping())?;
        let function = semantic::function_of(symbol, self.semantic)?;
        if !function.params.items.is_empty() || function.params.rest.is_some() {
            return None;
        }
        let body = function.body.as_ref()?;
        if !self.visiting.insert(symbol) {
            return None;
        }
        let found = body.statements.iter().find_map(|statement| {
            let Statement::VariableDeclaration(declaration) = statement else {
                return None;
            };
            declaration.declarations.iter().find_map(|declarator| {
                let init = declarator.init.as_ref()?;
                let Expression::CallExpression(call) = init.without_parentheses() else {
                    return None;
                };
                let Value::ModuleRef(identity) = self.eval_call(call, depth + 1) else {
                    return None;
                };
                let sym = declarator.id.get_binding_identifier()?.symbol_id.get()?;
                Some((sym, identity))
            })
        });
        self.visiting.remove(&symbol);
        let (data, identity) = found?;
        let mut checker = ReturnOnlySymbol {
            data,
            semantic: self.semantic,
            all: true,
            found: false,
        };
        checker.visit_function_body(body);
        (checker.all && checker.found).then_some(identity)
    }

    fn eval_new_url(&mut self, expression: &NewExpression<'a>, depth: u8) -> Option<PathBuf> {
        if !self.importer_url_stable
            || !semantic::is_url_constructor(&expression.callee, self.semantic)
        {
            return None;
        }
        let target = ast_util::literal_string(expression.arguments.first()?.as_expression()?)?;
        let base_expr = expression.arguments.get(1)?.as_expression()?;
        let base_dir = self.eval_url_base_dir(base_expr, depth)?;
        relative_url_path(target, &base_dir)
    }

    fn eval_url_base_dir(&mut self, expression: &Expression<'a>, depth: u8) -> Option<PathBuf> {
        if depth >= MAX_EVAL_DEPTH {
            return None;
        }
        if ast_util::is_import_meta_url(expression) {
            return Some(self.base.to_path_buf());
        }
        match expression.without_parentheses() {
            Expression::CallExpression(call) => {
                let specifier = self.import_meta_resolve_specifier_at(call, depth + 1)?;
                let resolved = self
                    .resolve_specifier_path(&specifier, true)?
                    .normalized_rooted()?;
                resolved.parent().map(Path::to_path_buf)
            }
            Expression::Identifier(identifier) => {
                let symbol = semantic::referenced_symbol(identifier, self.semantic.scoping())?;
                if !self.visiting.insert(symbol) {
                    return None;
                }
                let dir = semantic::initializer(symbol, self.semantic)
                    .and_then(|init| self.eval_url_base_dir(init, depth + 1));
                self.visiting.remove(&symbol);
                dir
            }
            _ => None,
        }
    }

    fn import_meta_resolve_specifier_at(
        &mut self,
        call: &CallExpression<'a>,
        depth: u8,
    ) -> Option<String> {
        let Expression::StaticMemberExpression(member) = call.callee.without_parentheses() else {
            return None;
        };
        if member.property.name != "resolve"
            || !matches!(
                member.object.without_parentheses(),
                Expression::ImportMeta(_)
            )
        {
            return None;
        }
        let argument = call.arguments.first()?.as_expression()?;
        self.eval_expr_with_mode(argument, ParamMode::None, depth)
            .exact_string()
            .map(str::to_owned)
    }

    fn resolve_specifier_path(&self, specifier: &str, is_import: bool) -> Option<PathValue> {
        let resolver = self.resolver?;
        let importer = self.base.join("__thinpack_resolve__.js");
        let conditions = Conditions::with_custom(is_import, self.custom_conditions);
        resolver
            .resolve_path_with_conditions(specifier, &importer, conditions)
            .ok()
            .map(PathValue::Rooted)
    }
}

#[derive(Clone, Copy)]
enum PathHelper {
    Join,
    Resolve,
    Dirname,
}

impl PathHelper {
    fn from_name(name: &str) -> Option<Self> {
        match name {
            "join" => Some(Self::Join),
            "resolve" => Some(Self::Resolve),
            "dirname" => Some(Self::Dirname),
            _ => None,
        }
    }
}

fn fs_api_label(method: &str, promises: bool) -> &'static str {
    if promises {
        match method {
            "readFile" => "fs.promises.readFile",
            "readdir" => "fs.promises.readdir",
            "writeFile" => "fs.promises.writeFile",
            "appendFile" => "fs.promises.appendFile",
            "mkdir" => "fs.promises.mkdir",
            "mkdtemp" => "fs.promises.mkdtemp",
            "unlink" => "fs.promises.unlink",
            "rm" => "fs.promises.rm",
            "rmdir" => "fs.promises.rmdir",
            "truncate" => "fs.promises.truncate",
            "rename" => "fs.promises.rename",
            "copyFile" => "fs.promises.copyFile",
            "cp" => "fs.promises.cp",
            "link" => "fs.promises.link",
            "symlink" => "fs.promises.symlink",
            "open" => "fs.promises.open",
            _ => "fs.promises",
        }
    } else {
        match method {
            "readFile" => "fs.readFile",
            "readFileSync" => "fs.readFileSync",
            "createReadStream" => "fs.createReadStream",
            "readdir" => "fs.readdir",
            "readdirSync" => "fs.readdirSync",
            "writeFile" => "fs.writeFile",
            "writeFileSync" => "fs.writeFileSync",
            "appendFile" => "fs.appendFile",
            "appendFileSync" => "fs.appendFileSync",
            "createWriteStream" => "fs.createWriteStream",
            "mkdir" => "fs.mkdir",
            "mkdirSync" => "fs.mkdirSync",
            "mkdtemp" => "fs.mkdtemp",
            "mkdtempSync" => "fs.mkdtempSync",
            "unlink" => "fs.unlink",
            "unlinkSync" => "fs.unlinkSync",
            "rm" => "fs.rm",
            "rmSync" => "fs.rmSync",
            "rmdir" => "fs.rmdir",
            "rmdirSync" => "fs.rmdirSync",
            "truncate" => "fs.truncate",
            "truncateSync" => "fs.truncateSync",
            "rename" => "fs.rename",
            "renameSync" => "fs.renameSync",
            "copyFile" => "fs.copyFile",
            "copyFileSync" => "fs.copyFileSync",
            "cp" => "fs.cp",
            "cpSync" => "fs.cpSync",
            "link" => "fs.link",
            "linkSync" => "fs.linkSync",
            "symlink" => "fs.symlink",
            "symlinkSync" => "fs.symlinkSync",
            "open" => "fs.open",
            "openSync" => "fs.openSync",
            _ => "fs",
        }
    }
}

fn is_object_prototype_property(name: &str) -> bool {
    matches!(
        name,
        "toString"
            | "valueOf"
            | "constructor"
            | "hasOwnProperty"
            | "isPrototypeOf"
            | "propertyIsEnumerable"
            | "toLocaleString"
            | "__proto__"
    )
}

fn flatten_addition<'a, 'b>(
    expr: &'b Expression<'a>,
    out: &mut Vec<&'b Expression<'a>>,
    depth: u8,
) -> bool {
    if depth >= MAX_EVAL_DEPTH {
        return false;
    }
    match expr.without_parentheses() {
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            flatten_addition(&binary.left, out, depth + 1)
                && flatten_addition(&binary.right, out, depth + 1)
        }
        other => {
            out.push(other);
            true
        }
    }
}

/// Inspect a dynamic path segment (template literal, chained `+`, or immutable
/// binding thereof) to extract any literal directory prefix before the first
/// dynamic part and any trailing literal suffix after the final dynamic part,
/// rejecting separators or `..` after a dynamic part.
fn analyze_dynamic_segment(expression: &Expression<'_>, semantic: &Semantic<'_>) -> DynamicSegment {
    let mut chunks = Vec::new();
    let mut visiting = FxHashSet::default();
    if !collect_concat_chunks(expression, semantic, 0, &mut visiting, &mut chunks) {
        return DynamicSegment::Invalid;
    }
    let Some(first_dyn) = chunks.iter().position(Option::is_none) else {
        return DynamicSegment::Bounded {
            dir_prefix: None,
            suffix: None,
        };
    };
    let mut prefix = String::new();
    for lit in chunks[..first_dyn].iter().flatten() {
        prefix.push_str(lit);
    }
    let (dir_prefix, remainder) =
        prefix
            .rfind(['/', '\\'])
            .map_or((None, prefix.as_str()), |last_sep| {
                let dir = if last_sep == 0 {
                    &prefix[..=0]
                } else {
                    &prefix[..last_sep]
                };
                (Some(dir.to_owned()), &prefix[last_sep + 1..])
            });
    if remainder.contains("..") {
        return DynamicSegment::Invalid;
    }
    for lit in chunks[first_dyn + 1..].iter().flatten() {
        if lit.contains(['/', '\\']) || lit.contains("..") {
            return DynamicSegment::Invalid;
        }
    }
    let last_dyn = chunks
        .iter()
        .rposition(Option::is_none)
        .expect("first_dyn exists");
    let mut suffix = String::new();
    for lit in chunks[last_dyn + 1..].iter().flatten() {
        suffix.push_str(lit);
    }
    if suffix.contains("..") {
        return DynamicSegment::Invalid;
    }
    DynamicSegment::Bounded {
        dir_prefix,
        suffix: (!suffix.is_empty()).then_some(suffix),
    }
}

fn collect_concat_chunks(
    expression: &Expression<'_>,
    semantic: &Semantic<'_>,
    depth: usize,
    visiting: &mut FxHashSet<SymbolId>,
    chunks: &mut Vec<Option<String>>,
) -> bool {
    if depth >= usize::from(MAX_EVAL_DEPTH) {
        chunks.push(None);
        return true;
    }
    match expression.without_parentheses() {
        Expression::StringLiteral(lit) => {
            let Some(text) = lit.value.as_str() else {
                return false;
            };
            chunks.push(Some(text.to_owned()));
            true
        }
        Expression::TemplateLiteral(template) => {
            for (index, quasi) in template.quasis.iter().enumerate() {
                let Some(cooked) = quasi.value.cooked.and_then(oxc_str::JSStr::as_str) else {
                    return false;
                };
                if !cooked.is_empty() {
                    chunks.push(Some(cooked.to_owned()));
                }
                if let Some(expr) = template.expressions.get(index)
                    && !collect_concat_chunks(expr, semantic, depth + 1, visiting, chunks)
                {
                    return false;
                }
            }
            true
        }
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            collect_concat_chunks(&binary.left, semantic, depth + 1, visiting, chunks)
                && collect_concat_chunks(&binary.right, semantic, depth + 1, visiting, chunks)
        }
        Expression::Identifier(ident) => {
            if let Some(symbol) = semantic::referenced_symbol(ident, semantic.scoping())
                && visiting.insert(symbol)
            {
                let ok = if let Some(init) = semantic::initializer(symbol, semantic) {
                    collect_concat_chunks(init, semantic, depth + 1, visiting, chunks)
                } else {
                    chunks.push(None);
                    true
                };
                visiting.remove(&symbol);
                ok
            } else {
                chunks.push(None);
                true
            }
        }
        _ => {
            chunks.push(None);
            true
        }
    }
}

fn contains_object(value: &Value) -> bool {
    value
        .as_parts()
        .iter()
        .any(|part| matches!(part, Value::Object(_)))
}

fn contains_array(value: &Value) -> bool {
    value
        .as_parts()
        .iter()
        .any(|part| matches!(part, Value::Array(_)))
}

fn matches_single_for_of_binding(statement: &ForOfStatement<'_>, symbol: SymbolId) -> bool {
    let ForStatementLeft::VariableDeclaration(declaration) = &statement.left else {
        return false;
    };
    let [declarator] = declaration.declarations.as_slice() else {
        return false;
    };
    let BindingPattern::BindingIdentifier(binding) = &declarator.id else {
        return false;
    };
    binding.symbol_id.get() == Some(symbol)
}

struct ReturnOnlySymbol<'s, 'a> {
    data: SymbolId,
    semantic: &'s Semantic<'a>,
    all: bool,
    found: bool,
}

impl<'a> VisitJs<'a> for ReturnOnlySymbol<'_, 'a> {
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
        if semantic::referenced_symbol(identifier, self.semantic.scoping()) == Some(self.data) {
            self.found = true;
        } else {
            self.all = false;
        }
        walk_js::walk_return_statement(self, statement);
    }
}
