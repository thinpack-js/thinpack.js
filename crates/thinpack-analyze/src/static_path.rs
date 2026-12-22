//! Evaluation of filesystem paths built from `__dirname` or a module URL.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, BinaryExpression, BinaryOperator, CallExpression, Expression, LogicalOperator,
    NewExpression, ObjectPropertyKind, UnaryOperator,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{Semantic, SymbolId};
use oxc_span::GetSpan;
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{Conditions, FileSystem, Resolver, normalize};

use crate::cache::{ModuleCache, ScratchAllocator};
use crate::path_util::{self, PathValue};
use crate::require;

/// Resources available while evaluating a static path expression. `EMPTY`
/// keeps path-only callers free of filesystem and module resolution.
#[derive(Clone, Copy)]
pub(crate) struct PathContext<'a> {
    pub(crate) resolver: Option<&'a Resolver<'a>>,
    pub(crate) fs: Option<&'a dyn FileSystem>,
    pub(crate) module: Option<&'a Path>,
    pub(crate) modules: Option<&'a ModuleCache>,
    pub(crate) scratch: Option<&'a ScratchAllocator>,
    pub(crate) custom_conditions: &'a [String],
}

impl PathContext<'_> {
    pub(crate) const EMPTY: Self = Self {
        resolver: None,
        fs: None,
        module: None,
        modules: None,
        scratch: None,
        custom_conditions: &[],
    };
}

/// The result of evaluating an expression as a static file system path.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PathEvaluation {
    /// A path rooted away from the process working directory.
    Rooted(PathBuf),
    /// A statically known path that Node resolves against `process.cwd()`.
    Unrooted,
    /// The expression is not statically known.
    Unknown,
}

const PATH_MODULES: &[&str] = &[
    "node:path",
    "path",
    "node:path/posix",
    "path/posix",
    "node:path/win32",
    "path/win32",
];

impl PathEvaluation {
    pub(crate) fn rooted(self) -> Option<PathBuf> {
        match self {
            Self::Rooted(path) => Some(path),
            Self::Unrooted | Self::Unknown => None,
        }
    }
}

/// The callee a call invokes. TypeScript emits `(0, path_1.join)(...)` when it
/// compiles an imported function call to `CommonJS`; the leading literal `0` is
/// inert, so evaluate the final expression exactly like `path_1.join(...)`.
/// Any other sequence keeps its side effects and stays unknown.
pub(crate) fn call_callee<'a, 'b>(callee: &'b Expression<'a>) -> &'b Expression<'a> {
    let callee = callee.without_parentheses();
    if let Expression::SequenceExpression(sequence) = callee
        && let [first, target] = sequence.expressions.as_slice()
        && matches!(
            first.without_parentheses(),
            Expression::NumericLiteral(literal) if literal.value == 0.0
        )
    {
        return target.without_parentheses();
    }
    callee
}

/// Evaluate a path expression rooted at `__dirname` (`path.join`, `path.resolve`,
/// `join`, `resolve`, `__dirname + "..."`, or a relative `new URL`). Only literal
/// segments and bindings assigned once to one of them are accepted, so arbitrary
/// dynamic paths are left alone.
///
/// Only a rooted result names a file independent of the process working
/// directory. A relative literal or a relative `path.resolve(...)` is reported as
/// [`PathEvaluation::Unrooted`] instead of being anchored at the module directory.
pub(crate) fn evaluate<'a>(
    expression: &Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> PathEvaluation {
    evaluate_with_options(
        expression,
        base,
        semantic,
        None,
        None,
        importer_url_stable,
        context,
    )
}

/// [`evaluate`] with one static member read replaced by `value`. The analyzer
/// cannot prove the receiver of `options.BANNER`, but a literal property value
/// collected from this module or a directly required module can stand in for it.
pub(crate) fn evaluate_with_member<'a>(
    expression: &Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    property: &str,
    value: &str,
    context: PathContext<'_>,
) -> PathEvaluation {
    evaluate_with_options(
        expression,
        base,
        semantic,
        None,
        Some(Member {
            property,
            value: MemberValue::Text(value),
        }),
        false,
        context,
    )
}

/// [`evaluate`] with one static member read replaced by a rooted path, such as
/// a package-root field assigned from `path.join(__dirname, '..')`.
pub(crate) fn evaluate_with_path_member<'a>(
    expression: &Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    property: &str,
    path: &Path,
    context: PathContext<'_>,
) -> PathEvaluation {
    evaluate_with_options(
        expression,
        base,
        semantic,
        None,
        Some(Member {
            property,
            value: MemberValue::Path(path),
        }),
        false,
        context,
    )
}

/// [`evaluate`] with parameter bindings supplied by a call of the same-file
/// function the read belongs to. A bound expression replaces the declaration
/// lookup for its symbol.
pub(crate) fn evaluate_with_bindings<'a>(
    expression: &Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    bindings: &FxHashMap<SymbolId, &'a Expression<'a>>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> PathEvaluation {
    evaluate_with_options(
        expression,
        base,
        semantic,
        Some(bindings),
        None,
        importer_url_stable,
        context,
    )
}

/// The rooted directory a computed path expression reads from, when a fixed
/// path prefix is followed by one unknown final segment. A missing component
/// would otherwise hide every file an asset read or directory scan can reach.
pub(crate) fn evaluate_directory<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    evaluate_directory_with_options(
        expression,
        base,
        semantic,
        None,
        importer_url_stable,
        context,
    )
}

/// [`evaluate_directory`] with same-file call arguments bound for parameters.
pub(crate) fn evaluate_directory_with_bindings<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    bindings: &FxHashMap<SymbolId, &'a Expression<'a>>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    evaluate_directory_with_options(
        expression,
        base,
        semantic,
        Some(bindings),
        importer_url_stable,
        context,
    )
}

fn evaluate_directory_with_options<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    bindings: Option<&FxHashMap<SymbolId, &'a Expression<'a>>>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    let mut eval = PathEval {
        bindings,
        member: None,
        ..PathEval::new(base, semantic, context)
    };
    eval.directory_prefix(expression, importer_url_stable)
}

fn evaluate_with_options<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    bindings: Option<&FxHashMap<SymbolId, &'a Expression<'a>>>,
    member: Option<Member<'_>>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> PathEvaluation {
    let mut eval = PathEval {
        bindings,
        member,
        ..PathEval::new(base, semantic, context)
    };
    let Some(value) = eval.path_value(expression, importer_url_stable) else {
        return PathEvaluation::Unknown;
    };
    match value {
        PathValue::Rooted(path) if path.has_root() => PathEvaluation::Rooted(normalize(&path)),
        PathValue::Rooted(_) => PathEvaluation::Unknown,
        PathValue::Relative(_) | PathValue::CwdRelative => PathEvaluation::Unrooted,
    }
}

/// Evaluate a path expression that the caller resolves against `base` when it
/// is relative, as yargs `commandDir` and require-directory resolve their
/// directory argument against the calling module. A cwd-dependent expression
/// still stays unknown.
pub(crate) fn evaluate_from_base<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    let mut eval = PathEval::new(base, semantic, context);
    let value = eval.path_value(expression, importer_url_stable)?;
    match value {
        PathValue::Rooted(path) if path.has_root() => Some(normalize(&path)),
        PathValue::Relative(path) => Some(normalize(&base.join(path))),
        PathValue::Rooted(_) | PathValue::CwdRelative => None,
    }
}

/// Evaluate a path expression that is rooted in the file system rather than in
/// the process working directory. A relative `path.resolve(...)` is rejected:
/// Node would resolve it against `cwd`, which packing does not know.
pub(crate) fn evaluate_rooted<'a>(
    expression: &Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    let value = PathEval::new(base, semantic, context).path_value(expression, false)?;
    value.rooted().filter(|path| path.has_root()).map(normalize)
}

/// The directory a computed module path selects from, when a literal prefix
/// names it and one final computed segment follows. The optional extension is
/// the literal suffix that segment appends (`.js` in
/// `` `${name}.js` ``), so packing can keep only the matching candidates.
///
/// A concatenated prefix has to end with a separator, because `'./lib' + name`
/// can name the sibling `lib-extra` as well as a child of `./lib`; a literal
/// suffix after the computed segment has to be an extension, because anything
/// else names a path below the directory rather than an entry in it.
///
/// The module's own directory and its ancestors are rejected: a computed load
/// there would sweep every sibling instead of a shipped candidate directory.
pub(crate) fn module_directory<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
) -> Option<(PathBuf, Option<&'a str>)> {
    let expression = expression.without_parentheses();
    // ``require(`./commands/${command}.js`)`` names a directory next to the module
    // and one literal extension without a `path.join`/`path.resolve` call.
    if let Expression::TemplateLiteral(template) = expression {
        if template.expressions.len() != 1 {
            return None;
        }
        let prefix = template
            .quasis
            .first()?
            .value
            .cooked
            .and_then(oxc_str::JSStr::as_str)?;
        let directory = relative_directory(prefix, base)?;
        return Some((directory, Some(extension(expression)?)));
    }
    if let Expression::BinaryExpression(binary) = expression {
        return binary_directory(binary, base, semantic, expression);
    }
    let Expression::CallExpression(call) = expression else {
        return None;
    };
    let callee = match call_callee(&call.callee) {
        Expression::Identifier(identifier) => identifier.name.as_str(),
        Expression::StaticMemberExpression(member) => member.property.name.as_str(),
        _ => return None,
    };
    if callee == "concat" {
        return concat_directory(call, base, semantic);
    }
    if callee != "join" && callee != "resolve" {
        return None;
    }
    // Only a final computed segment can select from a fixed directory.
    let (last, prefix) = call.arguments.split_last()?;
    let mut eval = PathEval::new(base, semantic, PathContext::EMPTY);
    let arguments = prefix
        .iter()
        .map(|argument| eval.path_value(argument.as_expression()?, false))
        .collect::<Option<Vec<_>>>()?;
    let dynamic = last.as_expression()?;
    if eval.path_value(dynamic, false).is_some() {
        return None;
    }
    if !arguments
        .first()
        .and_then(PathValue::rooted)
        .is_some_and(|first| first == base || first.starts_with(base))
    {
        return None;
    }
    let path = if callee == "join" {
        path_util::join(&arguments)
    } else {
        path_util::resolve(&arguments)
    };
    let PathValue::Rooted(path) = path else {
        return None;
    };
    if path == base || base.starts_with(&path) {
        return None;
    }
    let filter = match candidates(dynamic) {
        Candidates::Modules => None,
        Candidates::Extension(extension) => Some(extension),
        Candidates::BelowDirectory => return None,
    };
    Some((path, filter))
}

/// ``require('./lib/grant/' + name)`` names a directory next to the module and
/// loads the name the final computed segment selects. A concatenated literal
/// suffix, as in ``'./plugins/' + name + '.js'``, keeps only that extension.
fn binary_directory<'a>(
    binary: &'a BinaryExpression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    expression: &'a Expression<'a>,
) -> Option<(PathBuf, Option<&'a str>)> {
    if binary.operator != BinaryOperator::Addition {
        return None;
    }
    let mut eval = PathEval::new(base, semantic, PathContext::EMPTY);
    if eval.path_value(&binary.right, false).is_some() {
        // The appended literal is a suffix on the computed segment. A suffix
        // containing a separator names a path below the directory and stays a
        // diagnostic; a plain basename suffix keeps all module candidates.
        let (directory, _) = module_directory(&binary.left, base, semantic)?;
        let filter = match classify_suffix(suffix(expression)) {
            Candidates::Modules => None,
            Candidates::Extension(extension) => Some(extension),
            Candidates::BelowDirectory => return None,
        };
        return Some((directory, filter));
    }
    let value = eval.path_value(&binary.left, false)?;
    let (path, rooted) = match value {
        PathValue::Rooted(path) => (path, true),
        PathValue::Relative(path) => {
            if !path.starts_with(".") {
                return None;
            }
            (path, false)
        }
        PathValue::CwdRelative => return None,
    };
    // `'./plugins' + name` can name the sibling `plugins-extra`, not just an
    // entry of `./plugins`, so only a prefix that ends with a separator proves
    // the directory.
    if !path.to_string_lossy().ends_with('/') {
        return None;
    }
    let directory = normalize(&if rooted { path } else { base.join(path) });
    if directory == base || base.starts_with(&directory) {
        return None;
    }
    let filter = match candidates(&binary.right) {
        Candidates::Modules => None,
        Candidates::Extension(extension) => Some(extension),
        Candidates::BelowDirectory => return None,
    };
    Some((directory, filter))
}

/// ``require("../core-extensions/".concat(name, "-extension"))`` is the
/// compiler-emitted string concatenation form of the same computed segment.
fn concat_directory<'a>(
    call: &'a CallExpression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
) -> Option<(PathBuf, Option<&'a str>)> {
    let Expression::StaticMemberExpression(member) = call.callee.without_parentheses() else {
        return None;
    };
    if member.property.name != "concat" {
        return None;
    }
    let mut prefix = String::from(literal_string(&member.object, semantic)?);
    let mut suffix = String::new();
    let mut suffix_literal = None;
    let mut suffix_parts = 0;
    let mut dynamic = false;
    for argument in &call.arguments {
        let expression = argument.as_expression()?;
        if let Some(text) = literal_string(expression, semantic) {
            if dynamic {
                suffix.push_str(text);
                suffix_literal = Some(text);
                suffix_parts += 1;
            } else {
                prefix.push_str(text);
            }
        } else if dynamic {
            return None;
        } else {
            dynamic = true;
        }
    }
    if !dynamic {
        return None;
    }
    let directory = relative_directory(&prefix, base)?;
    if suffix.contains(['/', '\\']) {
        return None;
    }
    let extension = if suffix_parts == 1 {
        suffix_literal.and_then(extension_text)
    } else {
        None
    };
    Some((directory, extension))
}

/// A relative literal prefix that names a directory other than the module's own
/// directory or one of its ancestors.
fn relative_directory(prefix: &str, base: &Path) -> Option<PathBuf> {
    if !(prefix.starts_with("./") || prefix.starts_with("../")) || !prefix.ends_with('/') {
        return None;
    }
    let directory = normalize(&base.join(prefix));
    (directory != base && !base.starts_with(&directory)).then_some(directory)
}

fn literal_string<'a>(expression: &'a Expression<'a>, semantic: &Semantic<'a>) -> Option<&'a str> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => literal.value.as_str(),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => template
            .quasis
            .first()?
            .value
            .cooked
            .and_then(oxc_str::JSStr::as_str),
        Expression::TaggedTemplateExpression(tagged)
            if require::is_string_raw_tag(&tagged.tag, semantic)
                && tagged.quasi.expressions.is_empty() =>
        {
            Some(tagged.quasi.quasis.first()?.value.raw.as_str())
        }
        _ => None,
    }
}

/// The candidates a computed final path segment's literal suffix leaves.
enum Candidates<'a> {
    /// No extension filter (no suffix or a non-extension basename suffix), so
    /// every JavaScript module in the directory matches.
    Modules,
    /// The suffix is this extension, so only files ending with it match.
    Extension(&'a str),
    /// The suffix names a path below the directory, which no filter on the
    /// directory itself can bound.
    BelowDirectory,
}

/// The candidates a computed final path segment selects.
fn candidates<'a>(expression: &'a Expression<'a>) -> Candidates<'a> {
    classify_suffix(suffix(expression))
}

fn classify_suffix(suffix: Option<&str>) -> Candidates<'_> {
    let Some(suffix) = suffix else {
        return Candidates::Modules;
    };
    if suffix.contains(['/', '\\']) {
        return Candidates::BelowDirectory;
    }
    extension_text(suffix).map_or(Candidates::Modules, Candidates::Extension)
}

/// The literal suffix a computed final path segment appends, if it appends one.
fn suffix<'a>(expression: &'a Expression<'a>) -> Option<&'a str> {
    match expression.without_parentheses() {
        Expression::TemplateLiteral(template) if !template.expressions.is_empty() => template
            .quasis
            .last()?
            .value
            .cooked
            .and_then(oxc_str::JSStr::as_str),
        Expression::BinaryExpression(binary)
            if binary.operator == BinaryOperator::Addition
                && let Expression::StringLiteral(literal) = binary.right.without_parentheses() =>
        {
            literal.value.as_str()
        }
        _ => None,
    }
}

/// The literal extension a computed final path segment appends.
fn extension<'a>(expression: &'a Expression<'a>) -> Option<&'a str> {
    extension_text(suffix(expression)?)
}

fn extension_text(suffix: &str) -> Option<&str> {
    let extension = suffix.strip_prefix('.')?;
    (!extension.is_empty()
        && extension.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        }))
    .then_some(extension)
}

fn concatenate(left: PathValue, right: PathValue) -> PathValue {
    let (left_path, left_rooted) = match left {
        PathValue::Rooted(path) => (path, true),
        PathValue::Relative(path) => (path, false),
        PathValue::CwdRelative => return PathValue::CwdRelative,
    };
    let (right_path, right_rooted) = match right {
        PathValue::Rooted(path) => (path, true),
        PathValue::Relative(path) => (path, false),
        PathValue::CwdRelative => return PathValue::CwdRelative,
    };
    let rooted = left_rooted || (left_path.as_os_str().is_empty() && right_rooted);
    let mut path = left_path.into_os_string();
    path.push(right_path);
    let path = PathBuf::from(path);
    if rooted {
        PathValue::Rooted(path)
    } else {
        PathValue::Relative(path)
    }
}

#[derive(Clone, Copy)]
enum MemberValue<'a> {
    Text(&'a str),
    Path(&'a Path),
}

#[derive(Clone, Copy)]
struct Member<'a> {
    property: &'a str,
    value: MemberValue<'a>,
}

struct PathEval<'a, 's> {
    base: &'s Path,
    semantic: &'s Semantic<'a>,
    bindings: Option<&'s FxHashMap<SymbolId, &'a Expression<'a>>>,
    resolving: FxHashSet<SymbolId>,
    member: Option<Member<'s>>,
    context: PathContext<'s>,
}

/// A path expression with an unknown base and literal trailing segments, such as
/// `join(candidate, "proto")`. The base is the parameter the expression starts
/// from, so callers can substitute a caller-supplied rooted directory.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct RelativePathTail {
    pub(crate) base: SymbolId,
    pub(crate) suffix: PathBuf,
}

/// Extract the unknown-base parameter and literal suffix of a path helper call.
pub(crate) fn relative_path_tail<'a>(
    expression: &'a Expression<'a>,
    semantic: &Semantic<'a>,
) -> Option<RelativePathTail> {
    let mut eval = PathEval::new(Path::new("/"), semantic, PathContext::EMPTY);
    eval.relative_tail(expression)
}

enum PathHelper {
    Dirname,
    Join,
    Resolve,
}

fn path_helper_call<'a>(call: &CallExpression<'a>, semantic: &Semantic<'a>) -> Option<PathHelper> {
    let callee_expression = call_callee(&call.callee);
    let (name, helper) = match callee_expression {
        Expression::Identifier(identifier) => {
            let name = identifier.name.as_str();
            let helper = match name {
                "dirname" => PathHelper::Dirname,
                "join" => PathHelper::Join,
                "resolve" => PathHelper::Resolve,
                _ => return None,
            };
            (name, helper)
        }
        Expression::StaticMemberExpression(member) => {
            let name = member.property.name.as_str();
            let helper = match name {
                "dirname" => PathHelper::Dirname,
                "join" => PathHelper::Join,
                "resolve" => PathHelper::Resolve,
                _ => return None,
            };
            (name, helper)
        }
        _ => return None,
    };
    let receiver_ok = match callee_expression {
        Expression::Identifier(_) => {
            require::named_binding(callee_expression, semantic, name, PATH_MODULES)
        }
        Expression::StaticMemberExpression(member) => {
            is_path_helper_receiver(&member.object, semantic)
        }
        _ => false,
    };
    receiver_ok.then_some(helper)
}

/// Whether `call` invokes the named `path` helper through a proven binding or
/// namespace.
pub(crate) fn is_path_helper_call(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
    expected: &str,
) -> bool {
    matches!(
        (path_helper_call(call, semantic), expected),
        (Some(PathHelper::Dirname), "dirname")
            | (Some(PathHelper::Join), "join")
            | (Some(PathHelper::Resolve), "resolve")
    )
}

fn append_literal_segments(path: &mut PathBuf, literal: &str) -> Option<()> {
    if literal.starts_with('/') || literal.starts_with('\\') {
        return None;
    }
    for component in Path::new(literal).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(())
}

impl<'a, 's> PathEval<'a, 's> {
    fn new(base: &'s Path, semantic: &'s Semantic<'a>, context: PathContext<'s>) -> Self {
        Self {
            base,
            semantic,
            bindings: None,
            resolving: FxHashSet::default(),
            member: None,
            context,
        }
    }

    /// The path an expression evaluates to, including how it is anchored.
    fn path_value(
        &mut self,
        expression: &Expression<'a>,
        importer_url_stable: bool,
    ) -> Option<PathValue> {
        match expression.without_parentheses() {
            Expression::Identifier(identifier) if identifier.name == "__dirname" => {
                Some(PathValue::Rooted(self.base.to_path_buf()))
            }
            Expression::Identifier(identifier) if identifier.name == "__filename" => self
                .context
                .module
                .map(|module| PathValue::Rooted(module.to_path_buf())),
            // `const dir = __dirname + '/plugins'` is as predictable as the inline
            // expression, so follow a binding that is never reassigned.
            Expression::Identifier(identifier) => {
                let symbol = require::referenced_symbol(identifier, self.semantic.scoping())?;
                if !self.resolving.insert(symbol) {
                    return None;
                }
                let value =
                    if let Some(bound) = self.bindings.and_then(|bindings| bindings.get(&symbol)) {
                        self.path_value(bound, importer_url_stable)
                    } else {
                        require::initializer(symbol, self.semantic)
                            .and_then(|init| self.path_value(init, importer_url_stable))
                    };
                self.resolving.remove(&symbol);
                value
            }
            Expression::StringLiteral(literal) => literal.value.as_str().map(PathValue::from_str),
            Expression::TemplateLiteral(template) => {
                let mut value = PathValue::Relative(PathBuf::new());
                for (index, quasi) in template.quasis.iter().enumerate() {
                    let text = quasi.value.cooked.as_ref()?.as_str()?;
                    value = concatenate(value, PathValue::from_str(text));
                    if let Some(expression) = template.expressions.get(index) {
                        let part = self.path_value(expression, importer_url_stable)?;
                        value = concatenate(value, part);
                    }
                }
                Some(value)
            }
            Expression::TaggedTemplateExpression(_) => {
                require::static_string(expression, self.semantic)
                    .map(|value| PathValue::from_str(&value))
            }
            Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
                // String concatenation, so an absolute right operand never resets.
                let left = self.path_value(&binary.left, importer_url_stable)?;
                let right = self.path_value(&binary.right, importer_url_stable)?;
                Some(concatenate(left, right))
            }
            Expression::LogicalExpression(logical)
                if matches!(
                    logical.operator,
                    LogicalOperator::Or | LogicalOperator::Coalesce
                ) =>
            {
                self.path_value(&logical.left, importer_url_stable)
                    .or_else(|| self.path_value(&logical.right, importer_url_stable))
            }
            Expression::ConditionalExpression(conditional) => {
                match self.static_truthiness(&conditional.test) {
                    Some(true) => self.path_value(&conditional.consequent, importer_url_stable),
                    Some(false) => self.path_value(&conditional.alternate, importer_url_stable),
                    None => None,
                }
            }
            Expression::StaticMemberExpression(member_expression) => {
                if member_expression.property.name == "href"
                    && let Expression::NewExpression(url) =
                        member_expression.object.without_parentheses()
                    && let Some(path) = self.url_path(url, importer_url_stable)
                {
                    return Some(PathValue::Rooted(path));
                }
                if let Some(value) = require::static_string(expression, self.semantic) {
                    return Some(PathValue::from_str(&value));
                }
                let member = self.member?;
                if member_expression.property.name != member.property {
                    return None;
                }
                Some(match member.value {
                    MemberValue::Text(value) => PathValue::from_str(value),
                    MemberValue::Path(path) => PathValue::Rooted(path.to_path_buf()),
                })
            }
            Expression::NewExpression(expression) => self
                .url_path(expression, importer_url_stable)
                .map(PathValue::Rooted),
            Expression::CallExpression(call) => self.call_value(call, importer_url_stable),
            _ => None,
        }
    }

    /// The fixed rooted directory before a dynamic final path segment, when
    /// `path.join`/`path.resolve` or a string concatenation builds the path.
    fn directory_prefix(
        &mut self,
        expression: &'a Expression<'a>,
        importer_url_stable: bool,
    ) -> Option<PathBuf> {
        match expression.without_parentheses() {
            Expression::Identifier(identifier) => {
                let symbol = require::referenced_symbol(identifier, self.semantic.scoping())?;
                if !self.resolving.insert(symbol) {
                    return None;
                }
                let value =
                    if let Some(bound) = self.bindings.and_then(|bindings| bindings.get(&symbol)) {
                        self.directory_prefix(bound, importer_url_stable)
                    } else {
                        require::initializer(symbol, self.semantic)
                            .and_then(|init| self.directory_prefix(init, importer_url_stable))
                    };
                self.resolving.remove(&symbol);
                value
            }
            Expression::CallExpression(call) => {
                self.call_directory_prefix(call, importer_url_stable)
            }
            Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
                if self.path_value(&binary.right, false).is_none() {
                    let left = self.path_value(&binary.left, false)?;
                    let PathValue::Rooted(path) = left else {
                        return None;
                    };
                    let text = path.to_string_lossy();
                    return text.ends_with('/').then(|| normalize(&path));
                }
                self.directory_prefix(&binary.left, importer_url_stable)
            }
            _ => None,
        }
    }

    /// Statically known truthiness for simple literals and absent properties of
    /// plain object literals, used only to pick a conditional branch whose path
    /// is provable.
    fn static_truthiness(&self, expression: &Expression<'a>) -> Option<bool> {
        match expression.without_parentheses() {
            Expression::BooleanLiteral(literal) => Some(literal.value),
            Expression::NullLiteral(_) => Some(false),
            Expression::NumericLiteral(literal) => {
                Some(literal.value != 0.0 && !literal.value.is_nan())
            }
            Expression::StringLiteral(literal) => Some(
                literal
                    .value
                    .as_str()
                    .is_some_and(|value| !value.is_empty()),
            ),
            Expression::ObjectExpression(_)
            | Expression::ArrayExpression(_)
            | Expression::FunctionExpression(_)
            | Expression::ArrowFunctionExpression(_) => Some(true),
            Expression::Identifier(identifier)
                if identifier.name == "undefined"
                    && require::referenced_symbol(identifier, self.semantic.scoping())
                        .is_none() =>
            {
                Some(false)
            }
            Expression::UnaryExpression(unary) if unary.operator == UnaryOperator::LogicalNot => {
                self.static_truthiness(&unary.argument).map(|value| !value)
            }
            Expression::StaticMemberExpression(member) => {
                let Expression::ObjectExpression(object) = member.object.without_parentheses()
                else {
                    return None;
                };
                if !require::plain_object_expression(object) {
                    return None;
                }
                let property = object.properties.iter().find_map(|entry| {
                    let ObjectPropertyKind::ObjectProperty(property) = entry else {
                        return None;
                    };
                    (require::property_key(&property.key)? == member.property.name.as_str())
                        .then_some(&property.value)
                });
                property.map_or(Some(false), |value| self.static_truthiness(value))
            }
            _ => None,
        }
    }

    fn call_directory_prefix(
        &mut self,
        call: &CallExpression<'a>,
        importer_url_stable: bool,
    ) -> Option<PathBuf> {
        let helper = path_helper_call(call, self.semantic)?;
        if !matches!(helper, PathHelper::Join | PathHelper::Resolve) {
            return None;
        }
        let (last, prefix) = call.arguments.split_last()?;
        if prefix.is_empty() {
            return None;
        }
        let dynamic = last.as_expression()?.without_parentheses();
        if self.path_value(dynamic, false).is_some() {
            return None;
        }
        let arguments = prefix
            .iter()
            .map(|argument| {
                let expression = argument.as_expression()?.without_parentheses();
                if is_import_meta_dirname(expression) {
                    return importer_url_stable.then(|| PathValue::Rooted(self.base.to_path_buf()));
                }
                self.path_value(expression, false)
            })
            .collect::<Option<Vec<_>>>()?;
        let value = match helper {
            PathHelper::Join => path_util::join(&arguments),
            PathHelper::Resolve => path_util::resolve(&arguments),
            PathHelper::Dirname => return None,
        };
        value.rooted().filter(|path| path.has_root()).map(normalize)
    }

    fn relative_tail(&mut self, expression: &'a Expression<'a>) -> Option<RelativePathTail> {
        match expression.without_parentheses() {
            Expression::Identifier(identifier) => {
                if matches!(identifier.name.as_str(), "__dirname" | "__filename") {
                    return None;
                }
                let symbol = require::referenced_symbol(identifier, self.semantic.scoping())?;
                if !self.resolving.insert(symbol) {
                    return None;
                }
                let result = match self.semantic.symbol_declaration(symbol).kind() {
                    AstKind::VariableDeclarator(declaration) => declaration
                        .init
                        .as_ref()
                        .and_then(|init| self.relative_tail(init)),
                    kind if kind.as_formal_parameter().is_some() => Some(RelativePathTail {
                        base: symbol,
                        suffix: PathBuf::new(),
                    }),
                    _ => None,
                };
                self.resolving.remove(&symbol);
                result
            }
            Expression::CallExpression(call) => {
                let helper = path_helper_call(call, self.semantic)?;
                if !matches!(helper, PathHelper::Join | PathHelper::Resolve) {
                    return None;
                }
                let mut tail: Option<RelativePathTail> = None;
                for argument in &call.arguments {
                    let value = argument.as_expression()?.without_parentheses();
                    if let Some(literal) = literal_string(value, self.semantic) {
                        append_literal_segments(&mut tail.as_mut()?.suffix, literal)?;
                    } else {
                        let inner = self.relative_tail(value)?;
                        if tail.is_some() {
                            return None;
                        }
                        tail = Some(inner);
                    }
                }
                tail
            }
            _ => None,
        }
    }

    fn call_value(
        &mut self,
        call: &CallExpression<'a>,
        importer_url_stable: bool,
    ) -> Option<PathValue> {
        let callee_expression = call_callee(&call.callee);
        if is_local_function_callee(callee_expression, self.semantic) {
            return None;
        }
        if require::named_import(
            callee_expression,
            self.semantic,
            "fileURLToPath",
            &["node:url", "url"],
        ) {
            let [argument] = call.arguments.as_slice() else {
                return None;
            };
            let argument = argument.as_expression()?;
            if !importer_url_stable {
                return None;
            }
            if require::is_import_meta_url(argument) {
                return self
                    .context
                    .module
                    .map(|module| PathValue::Rooted(module.to_path_buf()));
            }
            return self.path_value(argument, importer_url_stable);
        }
        if let Expression::StaticMemberExpression(member) = callee_expression
            && member.property.name == "resolve"
        {
            let runtime_require = require::is_runtime_require(&member.object, self.semantic);
            let chained_create_require = matches!(
                member.object.without_parentheses(),
                Expression::CallExpression(create)
                    if require::is_importer_require_call(create, self.semantic)
            );
            if runtime_require || chained_create_require {
                if chained_create_require && !importer_url_stable {
                    return None;
                }
                let argument = call.arguments.first()?.as_expression()?;
                let specifier = require::static_string(argument, self.semantic)?;
                return self.resolve_specifier_path(&specifier, false);
            }
        }
        if let Some(specifier) = import_meta_resolve_specifier(call, self.semantic) {
            if !importer_url_stable {
                return None;
            }
            return self.resolve_specifier_path(&specifier, true);
        }
        let Some(helper) = path_helper_call(call, self.semantic) else {
            return self.imported_path_call(call);
        };
        if matches!(helper, PathHelper::Dirname) {
            if call.arguments.len() != 1 {
                return None;
            }
            let argument = call.arguments.first()?.as_expression()?;
            let value = self.path_value(argument, importer_url_stable)?;
            return path_util::dirname(&value);
        }
        let arguments = call
            .arguments
            .iter()
            .map(|argument| {
                let expression = argument.as_expression()?.without_parentheses();
                if is_import_meta_dirname(expression) {
                    return importer_url_stable.then(|| PathValue::Rooted(self.base.to_path_buf()));
                }
                self.path_value(expression, importer_url_stable)
            })
            .collect::<Option<Vec<_>>>()?;
        Some(match helper {
            PathHelper::Join => path_util::join(&arguments),
            PathHelper::Resolve => path_util::resolve(&arguments),
            PathHelper::Dirname => return None,
        })
    }

    fn resolve_specifier_path(&self, specifier: &str, is_import: bool) -> Option<PathValue> {
        let resolver = self.context.resolver?;
        let importer = self.base.join("__thinpack_resolve__.js");
        let conditions = Conditions::with_custom(is_import, self.context.custom_conditions);
        resolver
            .resolve_path_with_conditions(specifier, &importer, conditions)
            .ok()
            .map(PathValue::Rooted)
    }

    fn imported_path_call(&self, call: &CallExpression<'a>) -> Option<PathValue> {
        let module = self.context.module?;
        crate::path_calls::imported_call(module, self.semantic, self.context, call)
    }

    /// The local path a `new URL(<relative literal>, <base>)` expression names.
    ///
    /// The constructor has to be the untouched global or the immutable named
    /// import from `url`, and the base has to be this module's `import.meta.url`
    /// or a literal `import.meta.resolve(<package>)` file URL.
    fn url_path(
        &mut self,
        expression: &NewExpression<'a>,
        importer_url_stable: bool,
    ) -> Option<PathBuf> {
        if !importer_url_stable || !require::is_url_constructor(&expression.callee, self.semantic) {
            return None;
        }
        let base_expression = expression.arguments.get(1)?.as_expression()?;
        let base = self.url_base_directory(base_expression, importer_url_stable)?;
        let target = relative_url_literal(&expression.arguments)?;
        relative_path(target, &base)
    }

    fn url_base_directory(
        &mut self,
        expression: &Expression<'a>,
        importer_url_stable: bool,
    ) -> Option<PathBuf> {
        if require::is_import_meta_url(expression) {
            return Some(self.base.to_path_buf());
        }
        match expression.without_parentheses() {
            Expression::CallExpression(call) => {
                let specifier = import_meta_resolve_specifier(call, self.semantic)?;
                if !importer_url_stable {
                    return None;
                }
                let PathValue::Rooted(path) = self.resolve_specifier_path(&specifier, true)? else {
                    return None;
                };
                path.parent().map(Path::to_path_buf)
            }
            Expression::Identifier(identifier) => {
                let symbol = require::referenced_symbol(identifier, self.semantic.scoping())?;
                if !self.resolving.insert(symbol) {
                    return None;
                }
                let directory = require::initializer(symbol, self.semantic)
                    .and_then(|init| self.url_base_directory(init, importer_url_stable));
                self.resolving.remove(&symbol);
                directory
            }
            _ => None,
        }
    }

    /// The local path a literal module URL expression names: a relative
    /// `new URL(<literal>, import.meta.url)`, a `new URL(<literal>,
    /// import.meta.resolve(<package>))`, or `fileURLToPath(...)` around one.
    fn module_url_path(
        &mut self,
        expression: &'a Expression<'a>,
        importer_url_stable: bool,
    ) -> Option<PathBuf> {
        match expression.without_parentheses() {
            Expression::NewExpression(url) => self.url_path(url, importer_url_stable),
            Expression::StaticMemberExpression(member) if member.property.name == "href" => {
                let Expression::NewExpression(url) = member.object.without_parentheses() else {
                    return None;
                };
                self.url_path(url, importer_url_stable)
            }
            Expression::CallExpression(call) => {
                if require::named_import(
                    &call.callee,
                    self.semantic,
                    "fileURLToPath",
                    &["node:url", "url"],
                ) {
                    let [argument] = call.arguments.as_slice() else {
                        return None;
                    };
                    let argument = argument.as_expression()?;
                    if !importer_url_stable {
                        return None;
                    }
                    if require::is_import_meta_url(argument) {
                        return self.context.module.map(Path::to_path_buf);
                    }
                    return self.module_url_path(argument, importer_url_stable);
                }
                let specifier = import_meta_resolve_specifier(call, self.semantic)?;
                if !importer_url_stable {
                    return None;
                }
                match self.resolve_specifier_path(&specifier, true)? {
                    PathValue::Rooted(path) => Some(path),
                    PathValue::Relative(_) | PathValue::CwdRelative => None,
                }
            }
            _ => None,
        }
    }
}

/// The local path a literal module URL expression names: a relative
/// `new URL(<literal>, import.meta.url)` or its `.href` string.
pub(crate) fn module_url_path<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    PathEval::new(base, semantic, context).module_url_path(expression, importer_url_stable)
}

/// The path named by a relative URL literal based at `import.meta.url`.
pub(crate) fn relative_url_path(arguments: &[Argument<'_>], base: &Path) -> Option<PathBuf> {
    if !arguments
        .get(1)
        .and_then(Argument::as_expression)
        .is_some_and(require::is_import_meta_url)
    {
        return None;
    }
    let target = relative_url_literal(arguments)?;
    relative_path(target, base)
}

fn relative_url_literal<'a>(arguments: &[Argument<'a>]) -> Option<&'a str> {
    match arguments.first()?.as_expression()?.without_parentheses() {
        Expression::StringLiteral(literal) => literal.value.as_str(),
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
            template.quasis.first()?.value.cooked?.as_str()
        }
        _ => None,
    }
}

/// The literal specifier of `import.meta.resolve(<literal>)`.
fn import_meta_resolve_specifier(
    call: &CallExpression<'_>,
    semantic: &Semantic<'_>,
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
    require::static_string(argument, semantic)
}

/// The path a module-relative `new URL(<expression>)` names when the URL is built
/// from `import.meta.url`, `path.dirname`/`path.extname` and static bindings.
///
/// This covers worker entries such as npkill's `getWorkerPath()` that wrap the
/// module URL in a template. Callers must already have proven `URL` and
/// `import.meta.url` stable.
pub(crate) fn evaluate_module_url<'a>(
    expression: &'a Expression<'a>,
    module: &Path,
    semantic: &Semantic<'a>,
    importer_url_stable: bool,
) -> Option<PathBuf> {
    let Expression::NewExpression(url) = expression.without_parentheses() else {
        return None;
    };
    if !importer_url_stable || !require::is_url_constructor(&url.callee, semantic) {
        return None;
    }
    let [argument] = url.arguments.as_slice() else {
        return None;
    };
    let argument = argument.as_expression()?;
    let text = module_url_string(argument, module, semantic, &mut FxHashSet::default())?;
    let path = PathBuf::from(text);
    path.has_root().then(|| normalize(&path))
}

fn module_url_string<'a>(
    expression: &'a Expression<'a>,
    module: &Path,
    semantic: &Semantic<'a>,
    visiting: &mut FxHashSet<SymbolId>,
) -> Option<String> {
    match expression.without_parentheses() {
        Expression::StringLiteral(literal) => Some(literal.value.as_str()?.to_owned()),
        Expression::TemplateLiteral(template) => {
            let mut value = String::new();
            for (index, quasi) in template.quasis.iter().enumerate() {
                value.push_str(quasi.value.cooked?.as_str()?);
                if let Some(expression) = template.expressions.get(index) {
                    value.push_str(&module_url_string(expression, module, semantic, visiting)?);
                }
            }
            Some(value)
        }
        Expression::Identifier(identifier) => {
            let symbol = require::referenced_symbol(identifier, semantic.scoping())?;
            if !visiting.insert(symbol) {
                return None;
            }
            let value = require::initializer(symbol, semantic)
                .and_then(|init| module_url_string(init, module, semantic, visiting));
            visiting.remove(&symbol);
            value
        }
        Expression::StaticMemberExpression(_) if require::is_import_meta_url(expression) => {
            Some(module.to_string_lossy().into_owned())
        }
        Expression::CallExpression(call) => {
            if call.arguments.len() != 1 {
                return None;
            }
            let callee = call_callee(&call.callee);
            let Expression::Identifier(identifier) = callee else {
                return None;
            };
            let name = identifier.name.as_str();
            if !matches!(name, "dirname" | "extname")
                || !require::named_import(callee, semantic, name, &["node:path", "path"])
            {
                return None;
            }
            let argument = call.arguments.first()?.as_expression()?;
            let text = module_url_string(argument, module, semantic, visiting)?;
            let path = Path::new(&text);
            match name {
                "dirname" => path
                    .parent()
                    .map(|parent| parent.to_string_lossy().into_owned()),
                "extname" => Some(
                    path.extension()
                        .map_or_default(|extension| format!(".{}", extension.to_string_lossy())),
                ),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The path a relative URL path names from the directory at `base`.
///
/// An absolute URL, an encoded segment, a query, a fragment, or whitespace the
/// parser strips would need URL evaluation the analyzer does not do; a path join
/// reproduces the remaining literals exactly.
fn relative_path(literal: &str, base: &Path) -> Option<PathBuf> {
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
    // A final `.` segment is a directory URL even though `Path` drops it.
    relative.file_name()?;
    if matches!(literal.rsplit('/').next(), Some("." | "..")) {
        return None;
    }
    Some(normalize(&base.join(relative)))
}

fn is_import_meta_dirname(expression: &Expression<'_>) -> bool {
    matches!(expression, Expression::StaticMemberExpression(member)
        if member.property.name == "dirname" && matches!(member.object, Expression::ImportMeta(_)))
}

fn is_path_helper_receiver(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    require::module_source(expression, semantic)
        .is_some_and(|source| PATH_MODULES.contains(&source))
        || is_opaque_module_receiver(expression, semantic)
}

/// Minified bundles call a module loader with numeric module IDs
/// (`o = r(6928)`) instead of a readable `require('path')` expression. Keep
/// following `.join`/`.resolve` on such an opaque module value.
fn is_opaque_module_receiver(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::Identifier(identifier) = expression.without_parentheses() else {
        return false;
    };
    let Some(symbol) = require::referenced_symbol(identifier, semantic.scoping()) else {
        return false;
    };
    let Some(Expression::CallExpression(call)) =
        require::initializer(symbol, semantic).map(Expression::without_parentheses)
    else {
        return false;
    };
    matches!(
        call.arguments
            .first()
            .and_then(|argument| argument.as_expression()),
        Some(Expression::NumericLiteral(_))
    )
}

/// A locally declared function named `join` or `resolve` is not Node's path
/// helper. Imported bindings, `require('path')` namespaces, and callbacks keep
/// their existing handling.
fn is_local_function_callee(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let Expression::Identifier(identifier) = expression else {
        return false;
    };
    let Some(symbol) = require::referenced_symbol(identifier, semantic.scoping()) else {
        return false;
    };
    match semantic.symbol_declaration(symbol).kind() {
        AstKind::Function(_) => true,
        AstKind::VariableDeclarator(declarator) => declarator.init.as_ref().is_some_and(|init| {
            matches!(
                init.without_parentheses(),
                Expression::FunctionExpression(_) | Expression::ArrowFunctionExpression(_)
            )
        }),
        _ => false,
    }
}

/// The static member property names an expression reads through a receiver the
/// evaluator cannot prove. They are candidates for a literal constant lookup.
pub(crate) fn unresolved_member_properties<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
) -> BTreeSet<String> {
    struct Collector<'a, 's> {
        eval: PathEval<'a, 's>,
        properties: BTreeSet<String>,
    }
    impl<'a> VisitJs<'a> for Collector<'a, '_> {
        fn visit_static_member_expression(
            &mut self,
            expression: &oxc_ast::ast::StaticMemberExpression<'a>,
        ) {
            let nodes = self.eval.semantic.nodes();
            match nodes.parent_kind(expression.node_id.get()) {
                AstKind::CallExpression(call) if call.callee.span() == expression.span => {
                    walk_js::walk_static_member_expression(self, expression);
                    return;
                }
                AstKind::NewExpression(call) if call.callee.span() == expression.span => {
                    walk_js::walk_static_member_expression(self, expression);
                    return;
                }
                _ => {}
            }
            if self.eval.path_value(&expression.object, false).is_none() {
                // The outer property is the value being read; its receiver is a
                // namespace, not another constant.
                self.properties
                    .insert(expression.property.name.as_str().to_owned());
            } else {
                walk_js::walk_static_member_expression(self, expression);
            }
        }
    }
    let mut collector = Collector {
        eval: PathEval::new(base, semantic, PathContext::EMPTY),
        properties: BTreeSet::new(),
    };
    collector.visit_expression(expression);
    collector.properties
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_url_paths_reject_literals_the_url_parser_rewrites() {
        let base = Path::new("/app");
        assert_eq!(
            relative_path("./sub/../worker.mjs", base),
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
            assert_eq!(relative_path(literal, base), None, "{literal:?}");
        }
    }
}
