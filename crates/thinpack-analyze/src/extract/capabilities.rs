//! Capability extraction from unshadowed global references, `globalThis[key]`,
//! `TextDecoder`/`TextDecoderStream`, `stream/web` compression streams,
//! `process.dlopen`, and `stripTypeScriptTypes`.

use std::borrow::Cow;

use oxc_ast::AstKind;
use oxc_ast::ast::{
    AssignmentOperator, BinaryOperator, ComputedMemberExpression, Expression, IdentifierReference,
    NewExpression, PropertyKey, UnaryOperator,
};
use oxc_semantic::{IsGlobalReference, Semantic};
use oxc_span::GetSpan;

use super::ModuleExtractor;
use crate::eval::value::ModuleIdentity;
use crate::eval::{ParamMode, semantic};
use crate::{CapabilityReason, Warning, ast_util};

pub(super) fn stream_web_compression_name(name: &str) -> Option<&'static str> {
    match name {
        "CompressionStream" => Some("CompressionStream"),
        "DecompressionStream" => Some("DecompressionStream"),
        _ => None,
    }
}

fn text_decoder_global_name(name: &str) -> Option<&'static str> {
    match name {
        "TextDecoder" => Some("TextDecoder"),
        "TextDecoderStream" => Some("TextDecoderStream"),
        _ => None,
    }
}

pub(super) fn is_tracked_global_property(name: &str) -> bool {
    text_decoder_global_name(name).is_some() || thinpack_caps::module_for_global(name).is_some()
}

/// Whether `label` names a built-in `TextDecoder` encoding (`utf-8`,
/// `utf-16le`, `utf-16be`, or `windows-1252`) that needs no legacy
/// `encoding_rs` capability.
fn is_builtin_text_encoding(label: &str) -> bool {
    encoding_rs::Encoding::for_label(label.as_bytes()).is_some_and(|encoding| {
        encoding == encoding_rs::UTF_8
            || encoding == encoding_rs::UTF_16LE
            || encoding == encoding_rs::UTF_16BE
            || encoding == encoding_rs::WINDOWS_1252
    })
}

fn global_object_label(expression: &Expression<'_>) -> &'static str {
    match expression.without_parentheses() {
        Expression::Identifier(ident) if ident.name == "global" => "global",
        Expression::Identifier(ident) if ident.name == "self" => "self",
        _ => "globalThis",
    }
}

fn template_edge<'a>(element: Option<&oxc_ast::ast::TemplateElement<'a>>) -> &'a str {
    element
        .and_then(|el| el.value.cooked)
        .and_then(oxc_str::JSStr::as_str)
        .unwrap_or("")
}

/// Filters noisy non-capability patterns from `--strict` dynamic global indexing
/// warnings (symbols, primitive non-string keys, pure writes/deletes, and
/// namespaced string prefixes/suffixes like `` `__APP_${id}` ``).
fn is_ignored_dynamic_global_access(
    key: &Expression<'_>,
    member: Option<&ComputedMemberExpression<'_>>,
    semantic: &Semantic<'_>,
) -> bool {
    if matches!(
        key.without_parentheses(),
        Expression::NumericLiteral(_)
            | Expression::BigIntLiteral(_)
            | Expression::BooleanLiteral(_)
            | Expression::NullLiteral(_)
            | Expression::RegExpLiteral(_)
    ) || is_symbol_key(key, semantic)
        || member.is_some_and(|m| is_pure_write_or_delete(m, semantic))
    {
        return true;
    }
    let (prefix, suffix) = match key.without_parentheses() {
        Expression::TemplateLiteral(template) => (
            template_edge(template.quasis.first()),
            template_edge(template.quasis.last()),
        ),
        Expression::BinaryExpression(binary) if binary.operator == BinaryOperator::Addition => (
            ast_util::literal_string(&binary.left).unwrap_or(""),
            ast_util::literal_string(&binary.right).unwrap_or(""),
        ),
        _ => return false,
    };
    (!prefix.is_empty() || !suffix.is_empty())
        && !thinpack_caps::MODULES
            .iter()
            .flat_map(|module| module.globals.iter().copied())
            .chain(["TextDecoder", "TextDecoderStream"])
            .any(|global| global.starts_with(prefix) && global.ends_with(suffix))
}

fn is_symbol_key(expression: &Expression<'_>, semantic: &Semantic<'_>) -> bool {
    let expr = match expression.without_parentheses() {
        Expression::Identifier(ident) => semantic::referenced_symbol(ident, semantic.scoping())
            .and_then(|symbol| semantic::initializer(symbol, semantic))
            .unwrap_or(expression),
        other => other,
    };
    let callee_or_member = match expr.without_parentheses() {
        Expression::CallExpression(call) => call.callee.without_parentheses(),
        other => other,
    };
    let root = match callee_or_member {
        Expression::StaticMemberExpression(member) => member.object.without_parentheses(),
        other => other,
    };
    matches!(
        root,
        Expression::Identifier(ident)
            if ident.name == "Symbol" && ident.is_global_reference(semantic.scoping())
    )
}

fn is_pure_write_or_delete(member: &ComputedMemberExpression<'_>, semantic: &Semantic<'_>) -> bool {
    for ancestor in semantic.nodes().ancestors(member.node_id.get()) {
        match ancestor.kind() {
            AstKind::ParenthesizedExpression(_) => {}
            AstKind::ComputedMemberExpression(m) if m.span == member.span => {}
            AstKind::AssignmentExpression(assignment) => {
                return assignment.operator == AssignmentOperator::Assign
                    && assignment.left.span().contains_inclusive(member.span);
            }
            AstKind::UnaryExpression(unary) => return unary.operator == UnaryOperator::Delete,
            _ => return false,
        }
    }
    false
}

impl<'a> ModuleExtractor<'a, '_> {
    pub(super) fn select_capability(&mut self, module: &str, reason: CapabilityReason) {
        self.global_modules.insert(module.to_owned());
        self.capability_reasons
            .entry(module.to_owned())
            .or_default()
            .entry(reason)
            .or_default()
            .insert(self.path.to_path_buf());
    }

    pub(super) fn select_ts_strip(&mut self) {
        self.select_capability("ts_strip", CapabilityReason::StripTypeScriptTypes);
    }

    pub(super) fn select_encoding(&mut self) {
        self.select_capability("encoding", CapabilityReason::LegacyEncoding);
    }

    pub(super) fn select_napi(&mut self) {
        self.select_capability("napi", CapabilityReason::NativeAddon);
    }

    pub(super) fn select_stream_web_compression(&mut self, name: &'static str) {
        self.select_capability("zlib", CapabilityReason::StreamWebCompression(name));
        self.add_builtins(&["zlib"]);
    }

    pub(super) fn add_builtins(&mut self, builtins: &[&str]) {
        for builtin in builtins {
            self.add_specifier((*builtin).to_owned(), false);
        }
    }

    pub(super) fn add_global(&mut self, name: &str) {
        if let Some(module) = thinpack_caps::module_for_global(name) {
            self.select_capability(module.name, CapabilityReason::Global(name.to_owned()));
            self.add_builtins(module.builtins);
        }
    }

    pub(super) fn record_global_property_access(&mut self, name: &str) {
        if text_decoder_global_name(name).is_some() {
            self.select_encoding();
        }
        self.add_global(name);
    }

    pub(super) fn add_global_reference(&mut self, identifier: &IdentifierReference<'a>) {
        if identifier.name == "stripTypeScriptTypes" {
            self.select_ts_strip();
        }
        if identifier.is_global_reference(self.eval.semantic().scoping()) {
            self.record_global_property_access(identifier.name.as_str());
        }
    }

    pub(super) fn record_global_property_key(
        &mut self,
        object: &Expression<'a>,
        key: &PropertyKey<'a>,
    ) {
        if key.is_computed() {
            if let Some(expr) = key.as_expression() {
                self.record_global_computed_access(object, expr, None);
            }
        } else if let Some(name) = ast_util::property_key(key) {
            self.record_global_property_access(name);
        }
    }

    pub(super) fn record_global_computed_access(
        &mut self,
        object: &Expression<'a>,
        key_expr: &Expression<'a>,
        member: Option<&ComputedMemberExpression<'a>>,
    ) {
        let value = self.eval.eval_with_mode(key_expr, ParamMode::None);
        let (keys, complete) = value.collect_strings();
        for key in &keys {
            self.record_global_property_access(key);
        }
        if !complete && !is_ignored_dynamic_global_access(key_expr, member, self.eval.semantic()) {
            let label = global_object_label(object);
            self.warnings.push(Warning::new(
                format!(
                    "{}: dynamic property access on `{label}` cannot be analyzed for global capabilities",
                    self.path.display()
                ),
                true,
            ));
        }
    }

    pub(super) fn record_member_capability(&mut self, object: &Expression<'a>, key: &str) {
        if key == "dlopen" && self.eval.is_process_object(object) {
            self.select_napi();
        }
        if let Some(name) = stream_web_compression_name(key)
            && matches!(
                self.eval.eval_module_ref(object),
                Some(ModuleIdentity::Builtin(ref builtin)) if builtin == "stream/web"
            )
        {
            self.select_stream_web_compression(name);
        }
    }

    pub(super) fn text_decoder_callee(
        &mut self,
        expression: &Expression<'a>,
    ) -> Option<&'static str> {
        let name: Cow<'_, str> = match expression.without_parentheses() {
            Expression::Identifier(id)
                if id.is_global_reference(self.eval.semantic().scoping()) =>
            {
                Cow::Borrowed(id.name.as_str())
            }
            Expression::StaticMemberExpression(member)
                if self.eval.is_global_object(&member.object) =>
            {
                Cow::Borrowed(member.property.name.as_str())
            }
            Expression::ComputedMemberExpression(member)
                if self.eval.is_global_object(&member.object) =>
            {
                let key = self
                    .eval
                    .eval_with_mode(&member.expression, ParamMode::None)
                    .exact_string()?
                    .to_owned();
                Cow::Owned(key)
            }
            _ => return None,
        };
        text_decoder_global_name(&name)
    }

    pub(super) fn is_builtin_text_decoder_call(&mut self, expression: &NewExpression<'a>) -> bool {
        let Some(first) = expression.arguments.first() else {
            return true;
        };
        let Some(arg) = first.as_expression() else {
            return false;
        };
        if semantic::is_undefined(arg, self.eval.semantic()) {
            return true;
        }
        let label = self
            .eval
            .eval_with_mode(arg, ParamMode::None)
            .exact_string()
            .map(str::to_owned);
        label.is_some_and(|label| is_builtin_text_encoding(&label))
    }
}
