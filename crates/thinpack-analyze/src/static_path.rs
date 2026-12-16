//! Evaluation of filesystem paths built from `__dirname` or a module URL.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, BinaryExpression, BinaryOperator, CallExpression, Expression, NewExpression,
};
use oxc_ast_visit::{VisitJs, walk_js};
use oxc_semantic::{Semantic, SymbolId};
use oxc_span::GetSpan;
use thinpack_resolve::{FileSystem, Resolver, normalize};

use crate::require;

/// Resources available while evaluating a static path expression. `EMPTY`
/// keeps path-only callers free of filesystem and module resolution.
#[derive(Clone, Copy)]
pub(crate) struct PathContext<'a> {
    pub(crate) resolver: Option<&'a Resolver<'a>>,
    pub(crate) fs: Option<&'a dyn FileSystem>,
    pub(crate) module: Option<&'a Path>,
}

impl PathContext<'_> {
    pub(crate) const EMPTY: Self = Self {
        resolver: None,
        fs: None,
        module: None,
    };
}

/// Evaluate a path expression rooted at `__dirname` (`path.join`, `path.resolve`,
/// `join`, `resolve`, `__dirname + "..."`, or a relative `new URL`). Only literal
/// segments and bindings assigned once to one of them are accepted, so arbitrary
/// dynamic paths are left alone.
///
/// A relative result is anchored at `base`, the directory of the module that reads
/// the asset.
pub(crate) fn evaluate<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    evaluate_with_bindings(
        expression,
        base,
        semantic,
        &BTreeMap::new(),
        importer_url_stable,
        context,
    )
}

/// [`evaluate`] with one static member read replaced by `value`. The analyzer
/// cannot prove the receiver of `options.BANNER`, but a literal property value
/// collected from this module or a directly required module can stand in for it.
pub(super) fn evaluate_with_member<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    property: &str,
    value: &str,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    evaluate_with_bindings_member(
        expression,
        base,
        semantic,
        &BTreeMap::new(),
        Some(Member { property, value }),
        false,
        context,
    )
}

/// [`evaluate`] with parameter bindings supplied by a call of the same-file
/// function the read belongs to. A bound expression replaces the declaration
/// lookup for its symbol.
pub(crate) fn evaluate_with_bindings<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    bindings: &BTreeMap<SymbolId, &'a Expression<'a>>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    evaluate_with_bindings_member(
        expression,
        base,
        semantic,
        bindings,
        None,
        importer_url_stable,
        context,
    )
}

fn evaluate_with_bindings_member<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    bindings: &BTreeMap<SymbolId, &'a Expression<'a>>,
    member: Option<Member<'_>>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    let value = path_value(
        expression,
        base,
        semantic,
        bindings,
        &mut BTreeSet::new(),
        member,
        importer_url_stable,
        context,
    )?;
    Some(if value.path.is_absolute() {
        normalize(&value.path)
    } else {
        normalize(&base.join(value.path))
    })
}

/// Evaluate a path expression that is rooted in the file system rather than in
/// the process working directory. Unlike [`evaluate`], a relative
/// `path.resolve(...)` is rejected: Node would resolve it against `cwd`, which
/// packing does not know.
pub(super) fn evaluate_rooted<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    context: PathContext<'_>,
) -> Option<PathBuf> {
    let value = path_value(
        expression,
        base,
        semantic,
        &BTreeMap::new(),
        &mut BTreeSet::new(),
        None,
        false,
        context,
    )?;
    (value.rooted && value.path.has_root()).then(|| normalize(&value.path))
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
pub(super) fn module_directory<'a>(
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
        if !prefix.starts_with("./") || !prefix.ends_with('/') {
            return None;
        }
        let directory = normalize(&base.join(prefix));
        if directory == base || !directory.starts_with(base) {
            return None;
        }
        return Some((directory, Some(extension(expression)?)));
    }
    if let Expression::BinaryExpression(binary) = expression {
        return binary_directory(binary, base, semantic, expression);
    }
    let Expression::CallExpression(call) = expression else {
        return None;
    };
    let callee = match call.callee.without_parentheses() {
        Expression::Identifier(identifier) => identifier.name.as_str(),
        Expression::StaticMemberExpression(member) => member.property.name.as_str(),
        _ => return None,
    };
    if callee != "join" && callee != "resolve" {
        return None;
    }
    // Only a final computed segment can select from a fixed directory.
    let (last, prefix) = call.arguments.split_last()?;
    let value = |expression| {
        path_value(
            expression,
            base,
            semantic,
            &BTreeMap::new(),
            &mut BTreeSet::new(),
            None,
            false,
            PathContext::EMPTY,
        )
    };
    let arguments = prefix
        .iter()
        .map(|argument| value(argument.as_expression()?))
        .collect::<Option<Vec<_>>>()?;
    let dynamic = last.as_expression()?;
    if value(dynamic).is_some() {
        return None;
    }
    if !arguments
        .first()
        .is_some_and(|first| first.path == base || first.path.starts_with(base))
    {
        return None;
    }
    let path = if callee == "join" {
        join(&arguments)
    } else {
        resolve(&arguments, base)
    };
    if path.path == base || base.starts_with(&path.path) {
        return None;
    }
    let filter = match candidates(dynamic) {
        Candidates::Modules => None,
        Candidates::Extension(extension) => Some(extension),
        Candidates::BelowDirectory => return None,
    };
    Some((path.path, filter))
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
    if path_value(
        &binary.right,
        base,
        semantic,
        &BTreeMap::new(),
        &mut BTreeSet::new(),
        None,
        false,
        PathContext::EMPTY,
    )
    .is_some()
    {
        // The appended literal is a suffix on the computed segment, so only an
        // extension keeps it inside the directory; `'/index.js'` names a path
        // below it, and a non-extension suffix cannot be a candidate filter.
        let (directory, _) = module_directory(&binary.left, base, semantic)?;
        return Some((directory, Some(extension(expression)?)));
    }
    let value = path_value(
        &binary.left,
        base,
        semantic,
        &BTreeMap::new(),
        &mut BTreeSet::new(),
        None,
        false,
        PathContext::EMPTY,
    )?;
    if !value.rooted && !value.path.starts_with(".") {
        return None;
    }
    // `'./plugins' + name` can name the sibling `plugins-extra`, not just an
    // entry of `./plugins`, so only a prefix that ends with a separator proves
    // the directory.
    if !value.path.to_string_lossy().ends_with('/') {
        return None;
    }
    let directory = normalize(&if value.path.is_absolute() {
        value.path
    } else {
        base.join(value.path)
    });
    if directory == base || !directory.starts_with(base) {
        return None;
    }
    let filter = match candidates(&binary.right) {
        Candidates::Modules => None,
        Candidates::Extension(extension) => Some(extension),
        Candidates::BelowDirectory => return None,
    };
    Some((directory, filter))
}

/// The candidates a computed final path segment's literal suffix leaves.
enum Candidates<'a> {
    /// No literal suffix, so every JavaScript module in the directory matches.
    Modules,
    /// The suffix is this extension, so only files ending with it match.
    Extension(&'a str),
    /// The suffix is not an extension, so it names a path below the directory,
    /// which no filter on the directory itself can bound.
    BelowDirectory,
}

/// The candidates a computed final path segment selects.
fn candidates<'a>(expression: &'a Expression<'a>) -> Candidates<'a> {
    match suffix(expression) {
        None => Candidates::Modules,
        Some(_) => extension(expression).map_or(Candidates::BelowDirectory, Candidates::Extension),
    }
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
    let extension = suffix(expression)?.strip_prefix('.')?;
    (!extension.is_empty()
        && extension.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        }))
    .then_some(extension)
}

/// The path an expression evaluates to, before a relative result is anchored,
/// and whether its first segment is rooted away from the working directory.
struct Value {
    path: PathBuf,
    rooted: bool,
}

#[derive(Clone, Copy)]
struct Member<'a> {
    property: &'a str,
    value: &'a str,
}

/// The path an expression evaluates to, before a relative result is anchored.
#[expect(
    clippy::too_many_arguments,
    reason = "path evaluation threads the AST, bindings and resolver context"
)]
fn path_value<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    bindings: &BTreeMap<SymbolId, &'a Expression<'a>>,
    resolving: &mut BTreeSet<SymbolId>,
    member: Option<Member<'_>>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<Value> {
    match expression.without_parentheses() {
        Expression::Identifier(identifier) if identifier.name == "__dirname" => Some(Value {
            path: base.to_path_buf(),
            rooted: true,
        }),
        // `const dir = __dirname + '/plugins'` is as predictable as the inline
        // expression, so follow a binding that is never reassigned.
        Expression::Identifier(identifier) => {
            let symbol = require::referenced_symbol(identifier, semantic.scoping())?;
            if let Some(bound) = bindings.get(&symbol) {
                return path_value(
                    bound,
                    base,
                    semantic,
                    bindings,
                    resolving,
                    member,
                    importer_url_stable,
                    context,
                );
            }
            if !resolving.insert(symbol) {
                return None;
            }
            let value = require::initializer(symbol, semantic).and_then(|init| {
                path_value(
                    init,
                    base,
                    semantic,
                    bindings,
                    resolving,
                    member,
                    importer_url_stable,
                    context,
                )
            });
            resolving.remove(&symbol);
            value
        }
        Expression::StringLiteral(literal) => literal.value.as_str().map(|value| {
            let path = PathBuf::from(value);
            let rooted = path.has_root();
            Value { path, rooted }
        }),
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => {
            // String concatenation, so an absolute right operand never resets.
            let left = path_value(
                &binary.left,
                base,
                semantic,
                bindings,
                resolving,
                member,
                false,
                context,
            )?;
            let right = path_value(
                &binary.right,
                base,
                semantic,
                bindings,
                resolving,
                member,
                false,
                context,
            )?;
            let rooted = left.rooted || (left.path.as_os_str().is_empty() && right.rooted);
            let mut value = left.path.into_os_string();
            value.push(right.path);
            Some(Value {
                path: PathBuf::from(value),
                rooted,
            })
        }
        Expression::StaticMemberExpression(member_expression) => {
            let value = require::static_string(expression, semantic).or_else(|| {
                let member = member?;
                (member_expression.property.name == member.property)
                    .then(|| member.value.to_owned())
            })?;
            let path = PathBuf::from(value);
            let rooted = path.has_root();
            Some(Value { path, rooted })
        }
        Expression::NewExpression(expression) => {
            url_path(expression, base, semantic, importer_url_stable)
                .map(|path| Value { path, rooted: true })
        }
        Expression::CallExpression(call) => call_value(
            call,
            base,
            semantic,
            bindings,
            resolving,
            member,
            importer_url_stable,
            context,
        ),
        _ => None,
    }
}

/// The path a `new URL(<relative literal>, import.meta.url)` expression names.
///
/// The constructor has to be the unmodified global or the immutable named import
/// from `url`, and this module's URL has to stay its own.
fn url_path<'a>(
    expression: &'a NewExpression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    importer_url_stable: bool,
) -> Option<PathBuf> {
    if !importer_url_stable || !require::is_url_constructor(&expression.callee, semantic) {
        return None;
    }
    relative_url_path(&expression.arguments, base)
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
    let target = match arguments.first()?.as_expression()?.without_parentheses() {
        Expression::StringLiteral(literal) => literal.value.as_str()?,
        Expression::TemplateLiteral(template) if template.expressions.is_empty() => {
            template.quasis.first()?.value.cooked?.as_str()?
        }
        _ => return None,
    };
    relative_path(target, base)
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
    let text = module_url_string(argument, module, semantic, &mut BTreeSet::new())?;
    let path = PathBuf::from(text);
    path.has_root().then(|| normalize(&path))
}

fn module_url_string<'a>(
    expression: &'a Expression<'a>,
    module: &Path,
    semantic: &Semantic<'a>,
    visiting: &mut BTreeSet<SymbolId>,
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
            let Expression::Identifier(callee) = call.callee.without_parentheses() else {
                return None;
            };
            let name = callee.name.as_str();
            if !matches!(name, "dirname" | "extname")
                || !require::named_import(&call.callee, semantic, name, &["node:path", "path"])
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
                        .map(|extension| format!(".{}", extension.to_string_lossy()))
                        .unwrap_or_default(),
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

#[expect(
    clippy::too_many_arguments,
    reason = "path evaluation threads the AST, bindings and resolver context"
)]
fn call_value<'a>(
    call: &'a CallExpression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
    bindings: &BTreeMap<SymbolId, &'a Expression<'a>>,
    resolving: &mut BTreeSet<SymbolId>,
    member: Option<Member<'_>>,
    importer_url_stable: bool,
    context: PathContext<'_>,
) -> Option<Value> {
    let callee_expression = call.callee.without_parentheses();
    let callee = match callee_expression {
        Expression::Identifier(identifier) => identifier.name.as_str(),
        Expression::StaticMemberExpression(member) => member.property.name.as_str(),
        _ => return None,
    };
    if let Expression::StaticMemberExpression(member) = callee_expression
        && member.property.name == "resolve"
        && require::is_runtime_require(&member.object, semantic)
    {
        let resolver = context.resolver?;
        let argument = call.arguments.first()?.as_expression()?;
        let specifier = require::static_string(argument, semantic)?;
        let importer = base.join("__thinpack_resolve__.js");
        let path = resolver.resolve_path(&specifier, &importer).ok()?;
        return Some(Value { path, rooted: true });
    }
    if callee == "dirname" {
        if call.arguments.len() != 1 {
            return None;
        }
        let argument = call.arguments.first()?.as_expression()?;
        let value = path_value(
            argument, base, semantic, bindings, resolving, member, false, context,
        )?;
        let path = value.path.parent()?.to_path_buf();
        return Some(Value {
            path,
            rooted: value.rooted,
        });
    }
    if callee != "join" && callee != "resolve" {
        if let (Some(fs), Some(resolver), Some(module)) =
            (context.fs, context.resolver, context.module)
            && let Some(path) =
                crate::path_calls::imported_call(module, semantic, fs, resolver, call)
        {
            return Some(Value { path, rooted: true });
        }
        return None;
    }
    let arguments = call
        .arguments
        .iter()
        .map(|argument| {
            let expression = argument.as_expression()?.without_parentheses();
            if is_import_meta_dirname(expression) {
                return (importer_url_stable
                    && require::named_import(
                        &call.callee,
                        semantic,
                        callee,
                        &["node:path", "path"],
                    ))
                .then(|| Value {
                    path: base.to_path_buf(),
                    rooted: true,
                });
            }
            path_value(
                expression, base, semantic, bindings, resolving, member, false, context,
            )
        })
        .collect::<Option<Vec<_>>>()?;
    Some(if callee == "join" {
        join(&arguments)
    } else {
        resolve(&arguments, base)
    })
}

/// `path.join`: concatenate the arguments, then normalize. A leading separator on a
/// later argument does not reset the path, so `join(__dirname, "/asset")` stays
/// inside `__dirname`.
fn join(arguments: &[Value]) -> Value {
    let mut joined = PathBuf::new();
    let mut rooted = false;
    let mut started = false;
    for argument in arguments
        .iter()
        .filter(|argument| !argument.path.as_os_str().is_empty())
    {
        if !started {
            rooted = argument.rooted;
        }
        for component in argument.path.components() {
            if started && matches!(component, Component::Prefix(_) | Component::RootDir) {
                continue;
            }
            joined.push(component.as_os_str());
        }
        started = true;
    }
    Value {
        path: normalize(&joined),
        rooted,
    }
}

/// `path.resolve`: a rooted argument resets the result, so
/// `resolve(__dirname, "/asset")` leaves the module directory. `base` stands in for
/// the process working directory; the result is rooted only when an argument
/// overrides it.
fn resolve(arguments: &[Value], base: &Path) -> Value {
    let mut resolved = base.to_path_buf();
    for argument in arguments {
        if argument.path.has_root() {
            resolved.clone_from(&argument.path);
        } else {
            resolved.push(&argument.path);
        }
    }
    Value {
        path: normalize(&resolved),
        rooted: arguments.iter().any(|argument| argument.rooted),
    }
}

/// The static member property names an expression reads through a receiver the
/// evaluator cannot prove. They are candidates for a literal constant lookup.
pub(super) fn unresolved_member_properties<'a>(
    expression: &'a Expression<'a>,
    base: &Path,
    semantic: &Semantic<'a>,
) -> BTreeSet<String> {
    struct Collector<'s, 'a> {
        base: &'s Path,
        semantic: &'s Semantic<'a>,
        properties: BTreeSet<String>,
    }
    impl<'a> VisitJs<'a> for Collector<'_, 'a> {
        fn visit_static_member_expression(
            &mut self,
            expression: &oxc_ast::ast::StaticMemberExpression<'a>,
        ) {
            let nodes = self.semantic.nodes();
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
            if path_value(
                &expression.object,
                self.base,
                self.semantic,
                &BTreeMap::new(),
                &mut BTreeSet::new(),
                None,
                false,
                PathContext::EMPTY,
            )
            .is_none()
            {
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
        base,
        semantic,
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
