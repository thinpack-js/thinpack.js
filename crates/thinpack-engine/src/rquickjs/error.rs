use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_char;

use rquickjs::{Coerced, Ctx, Exception, FromJs, Object, Symbol, Value, qjs};
use rustc_hash::{FxHashMap, FxHashSet};

use super::{RQuickJsRuntime, notify_unhandled_rejection};
use crate::error::JsError;

/// Error surfaced by the `rquickjs` runtime through [`crate::CoreError::Backend`].
#[derive(Debug, thiserror::Error)]
pub enum RQuickJsError {
    /// An engine-level failure reported by `rquickjs`.
    #[error("quickjs error: {0}")]
    Engine(#[source] rquickjs::Error),
    /// A JavaScript exception with engine-neutral structured details.
    #[error("{0}")]
    JsException(JsError),
    /// A JavaScript value that cannot cross the engine-neutral op boundary.
    #[error("unsupported JavaScript value: {0}")]
    UnsupportedValue(String),
    /// A module specifier that is not present in the registered module store.
    #[error("module `{0}` is not registered")]
    UnknownModule(String),
    /// Test-only injected op installation failure at the given batch index.
    #[cfg(test)]
    #[error("injected op installation failure at index {0}")]
    InstallFailure(usize),
}

impl RQuickJsError {
    /// Returns the structured JavaScript exception carried by this error, if any.
    #[must_use]
    pub const fn exception(&self) -> Option<&JsError> {
        if let Self::JsException(exception) = self {
            Some(exception)
        } else {
            None
        }
    }
}

/// Currently unhandled promise rejections keyed by promise identity.
#[derive(Default)]
pub(crate) struct RejectionState {
    next_seq: u64,
    entries: FxHashMap<u64, (u64, JsError, Option<String>)>,
}

impl RejectionState {
    pub(crate) fn record_unhandled(
        &mut self,
        key: u64,
        exception: JsError,
        formatted: Option<String>,
    ) {
        if let Some((_, existing, existing_formatted)) = self.entries.get_mut(&key) {
            *existing = exception;
            *existing_formatted = formatted;
        } else {
            let seq = self.next_seq;
            self.next_seq += 1;
            self.entries.insert(key, (seq, exception, formatted));
        }
    }

    pub(crate) fn mark_handled(&mut self, key: u64) -> bool {
        self.entries.remove(&key).is_some()
    }

    pub(crate) fn snapshot_with_first_formatted(&self) -> (Vec<JsError>, Option<String>) {
        let mut entries: Vec<_> = self.entries.values().collect();
        entries.sort_unstable_by_key(|(seq, _, _)| *seq);
        let first_formatted = entries
            .first()
            .and_then(|(_, _, formatted)| formatted.clone());
        let exceptions = entries
            .into_iter()
            .map(|(_, exception, _)| exception.clone())
            .collect();
        (exceptions, first_formatted)
    }
}

pub(crate) struct PendingRejection {
    pub(crate) promise: rquickjs::Persistent<Value<'static>>,
    pub(crate) reason: rquickjs::Persistent<Value<'static>>,
}

/// Queue of pending unhandled rejections with O(1) lookup and removal by key.
#[derive(Default)]
pub(crate) struct PendingRejections {
    order: VecDeque<u64>,
    entries: FxHashMap<u64, PendingRejection>,
}

impl PendingRejections {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn contains_key(&self, key: u64) -> bool {
        self.entries.contains_key(&key)
    }

    pub(crate) fn insert(
        &mut self,
        key: u64,
        promise: rquickjs::Persistent<Value<'static>>,
        reason: rquickjs::Persistent<Value<'static>>,
    ) {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.entries.entry(key) {
            entry.insert(PendingRejection { promise, reason });
            self.order.push_back(key);
        }
    }

    pub(crate) fn remove(&mut self, key: u64) -> bool {
        let removed = self.entries.remove(&key).is_some();
        if removed && self.entries.is_empty() {
            self.order.clear();
        }
        removed
    }

    pub(crate) fn pop_front(&mut self) -> Option<(u64, PendingRejection)> {
        while let Some(key) = self.order.pop_front() {
            if let Some(entry) = self.entries.remove(&key) {
                return Some((key, entry));
            }
        }
        None
    }

    pub(crate) fn clear(&mut self) {
        self.order.clear();
        self.entries.clear();
    }
}

pub(crate) fn promise_key(promise: &Value<'_>) -> u64 {
    let raw = promise.as_raw();
    // SAFETY: `JS_VALUE_GET_TAG` reads only the tag field of `JSValue`.
    if unsafe { qjs::JS_VALUE_GET_TAG(raw) } == qjs::JS_TAG_OBJECT {
        // SAFETY: object-tagged values store a heap object pointer in their payload.
        let ptr = unsafe { qjs::JS_VALUE_GET_PTR(raw) };
        u64::try_from(ptr.addr()).expect("object pointer fits in u64")
    } else {
        // SAFETY: `JS_VALUE_GET_FLOAT64` reads the raw 64-bit value payload.
        unsafe { qjs::JS_VALUE_GET_FLOAT64(raw) }.to_bits()
    }
}

pub(crate) fn flush_pending_rejections(runtime: &RQuickJsRuntime) -> Result<(), RQuickJsError> {
    loop {
        let (key, entry) = {
            let mut pending = runtime.pending_rejections.borrow_mut();
            let Some(entry) = pending.pop_front() else {
                return Ok(());
            };
            entry
        };
        let result: rquickjs::Result<()> = runtime.context.with(|ctx| {
            let promise = entry.promise.restore(&ctx)?;
            let reason = entry.reason.restore(&ctx)?;
            if notify_unhandled_rejection(&ctx, &runtime.bridge, promise, reason.clone()) {
                runtime.unhandled_rejections.borrow_mut().mark_handled(key);
            } else {
                let (exception, formatted) = exception_details_with_formatted(&reason);
                runtime
                    .unhandled_rejections
                    .borrow_mut()
                    .record_unhandled(key, exception, formatted);
            }
            Ok(())
        });
        result.map_err(RQuickJsError::Engine)?;
    }
}

pub(crate) fn flush_pending_rejections_when_idle(
    runtime: &RQuickJsRuntime,
) -> Result<(), RQuickJsError> {
    if runtime.runtime.is_job_pending() {
        return Ok(());
    }
    flush_pending_rejections(runtime)
}

pub(crate) fn map_engine_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> RQuickJsError {
    if matches!(error, rquickjs::Error::Exception) {
        RQuickJsError::JsException(exception_details(&ctx.catch()))
    } else {
        RQuickJsError::Engine(error)
    }
}

pub(crate) fn map_engine_error_recording(
    ctx: &Ctx<'_>,
    error: rquickjs::Error,
    formatted_slot: &RefCell<Option<String>>,
) -> RQuickJsError {
    if matches!(error, rquickjs::Error::Exception) {
        let (exception, formatted) = exception_details_with_formatted(&ctx.catch());
        *formatted_slot.borrow_mut() = formatted;
        RQuickJsError::JsException(exception)
    } else {
        *formatted_slot.borrow_mut() = None;
        RQuickJsError::Engine(error)
    }
}

/// Extracts structured [`JsError`] details from a caught JavaScript exception value.
#[must_use]
pub fn exception_details(value: &Value<'_>) -> JsError {
    extract_exception_details(value, true).0
}

/// Extracts structured [`JsError`] details alongside a Node-formatted rendering of the
/// live JavaScript value for uncaught exception reporting.
#[must_use]
pub(crate) fn exception_details_with_formatted(value: &Value<'_>) -> (JsError, Option<String>) {
    extract_exception_details(value, true)
}

/// Extracts structured [`JsError`] details without invoking JavaScript formatters
/// or user-visible getters (used while recording pending promise rejections that
/// may still be handled by an `unhandledRejection` listener).
#[must_use]
pub(crate) fn exception_details_unformatted(value: &Value<'_>) -> JsError {
    extract_exception_details(value, false).0
}

fn extract_exception_details(value: &Value<'_>, format_in_js: bool) -> (JsError, Option<String>) {
    let Some(exception) = value.as_exception() else {
        if format_in_js && let Some(rendered) = format_thrown_in_js(value) {
            return (JsError::new("", rendered.clone()), Some(rendered));
        }
        return (JsError::new("", thrown_value_message(value)), None);
    };
    let name = exception
        .get::<_, Option<String>>("name")
        .ok()
        .flatten()
        .unwrap_or_else(|| "Error".to_owned());
    let properties = exception_properties(exception);
    let mut error = JsError::new(name, exception.message().unwrap_or_default());
    if let Some(stack) = exception.stack() {
        error = error.with_stack(clean_internal_stack_frames(stack));
    }
    error = error.with_properties(properties);
    let formatted = format_in_js.then(|| format_thrown_in_js(value)).flatten();
    (error, formatted)
}

fn format_thrown_in_js(value: &Value<'_>) -> Option<String> {
    let ctx = value.ctx();
    let globals = ctx.globals();
    let core: Object<'_> = globals.get("__engineCore").ok()?;
    let format_fn: rquickjs::Function<'_> = core.get("formatThrown").ok()?;
    let Ok(result) = format_fn.call::<_, Value<'_>>((value.clone(),)) else {
        let _ = ctx.catch();
        return None;
    };
    result.as_string().and_then(|text| text.to_string().ok())
}

fn exception_properties<'js>(exception: &Exception<'js>) -> Vec<(String, String)> {
    let object = exception.as_object();
    let ctx = object.ctx().clone();
    let mut properties = Vec::new();
    let mut seen = FxHashSet::default();
    if let Ok(symbol) = Symbol::new_global(ctx.clone(), "errorAdditionalPropertyKeys") {
        match object.get::<_, Value<'js>>(symbol.as_atom()) {
            Ok(keys_value) => {
                if let Some(keys) = keys_value.as_array() {
                    for index in 0..keys.len() {
                        let Ok(entry) = keys.get::<Value<'js>>(index) else {
                            let _ = ctx.catch();
                            continue;
                        };
                        let Some(key) = entry.as_string().and_then(|key| key.to_string().ok())
                        else {
                            continue;
                        };
                        if seen.contains(&key) {
                            continue;
                        }
                        if let Some(property_value) = own_property_string(&ctx, object, &key) {
                            seen.insert(key.clone());
                            properties.push((key, property_value));
                        }
                    }
                }
            }
            Err(_) => {
                let _ = ctx.catch();
            }
        }
    }
    if !seen.contains("code")
        && let Some(code) = string_property(&ctx, object, "code")
    {
        properties.push(("code".to_owned(), code));
    }
    properties
}

pub(crate) fn owns_string_property(object: &Object<'_>, name: &str) -> bool {
    let ctx = object.ctx();
    let ctx_ptr = ctx.as_raw().as_ptr();
    let Ok(name_len) = qjs::size_t::try_from(name.len()) else {
        return false;
    };
    // SAFETY: `ctx_ptr` is the live context and `name` points to `name_len` valid UTF-8 bytes.
    let atom = unsafe { qjs::JS_NewAtomLen(ctx_ptr, name.as_ptr().cast::<c_char>(), name_len) };
    if atom == qjs::JS_ATOM_NULL {
        let _ = ctx.catch();
        return false;
    }
    // SAFETY: `ctx_ptr`, `object`, and `atom` are live in the same context; passing null
    // for the descriptor pointer queries own-property presence without allocating.
    let rc =
        unsafe { qjs::JS_GetOwnProperty(ctx_ptr, std::ptr::null_mut(), object.as_raw(), atom) };
    // SAFETY: `atom` was allocated by `JS_NewAtomLen` above and is freed once here.
    unsafe {
        qjs::JS_FreeAtom(ctx_ptr, atom);
    }
    if rc < 0 {
        let _ = ctx.catch();
        return false;
    }
    rc > 0
}

fn own_property_value<'js>(ctx: &Ctx<'js>, object: &Object<'js>, name: &str) -> Option<Value<'js>> {
    if !owns_string_property(object, name) {
        return None;
    }
    let Ok(value) = object.get::<_, Value<'js>>(name) else {
        let _ = ctx.catch();
        return None;
    };
    Some(value)
}

fn own_property_string<'js>(ctx: &Ctx<'js>, object: &Object<'js>, name: &str) -> Option<String> {
    let value = own_property_value(ctx, object, name)?;
    if value.is_undefined() || value.is_null() {
        return None;
    }
    let Ok(value) = Coerced::<String>::from_js(ctx, value) else {
        let _ = ctx.catch();
        return None;
    };
    Some(value.0)
}

fn string_property<'js>(ctx: &Ctx<'js>, object: &Object<'js>, name: &str) -> Option<String> {
    let Ok(value) = object.get::<_, Value<'js>>(name) else {
        let _ = ctx.catch();
        return None;
    };
    value.as_string().and_then(|value| value.to_string().ok())
}

fn thrown_value_message(value: &Value<'_>) -> String {
    if let Some(value) = value.as_string() {
        return value
            .to_string()
            .unwrap_or_else(|_| "<invalid UTF-8 string>".to_owned());
    }
    if let Some(value) = value.as_number() {
        return value.to_string();
    }
    if let Some(value) = value.as_bool() {
        return value.to_string();
    }
    if value.is_null() {
        return "null".to_owned();
    }
    if value.is_undefined() {
        return "undefined".to_owned();
    }
    format!(
        "thrown JavaScript value of type `{}`",
        describe_value_type(value)
    )
}

pub(crate) fn describe_value_type(value: &Value<'_>) -> &'static str {
    match value.type_name() {
        "bool" => "boolean",
        "int" | "float" => "number",
        "big_int" => "bigint",
        "constructor" | "function" => "function",
        "exception" | "proxy" => "object",
        other => other,
    }
}

const THINPACK_NODE_PREFIX: &str = "thinpack:node/";
const THINPACK_INTERNAL_PREFIX: &str = "node:thinpack/internal/";

fn is_ascii_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn strip_line_col(loc: &str) -> Option<&str> {
    let last_colon = loc.rfind(':')?;
    if last_colon == 0 || !is_ascii_digits(&loc[last_colon + 1..]) {
        return None;
    }
    let before_last = &loc[..last_colon];
    if let Some(prev_colon) = before_last.rfind(':')
        && prev_colon > 0
        && is_ascii_digits(&before_last[prev_colon + 1..])
    {
        return Some(&before_last[..prev_colon]);
    }
    Some(before_last)
}

fn extract_frame_file(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("    at ")?;
    if let Some(without_paren) = rest.strip_suffix(')') {
        let open = without_paren.find(" (")?;
        let inner = &without_paren[open + 2..];
        if inner == "native" {
            return Some("native");
        }
        return strip_line_col(inner);
    }
    strip_line_col(rest)
}

fn is_internal_stack_file(file: Option<&str>) -> bool {
    let Some(file) = file else {
        return false;
    };
    file == "thinpack:loader"
        || file.starts_with("thinpack:loader-")
        || file.starts_with("thinpack:engine/")
        || matches!(file, "<thinpack:main>" | "<thinpack:esm-main>" | "<finish>")
}

fn is_runtime_node_frame(file: Option<&str>) -> bool {
    file.is_some_and(|file| {
        file.starts_with(THINPACK_NODE_PREFIX) || file.starts_with(THINPACK_INTERNAL_PREFIX)
    })
}

fn sanitize_runtime_node_frame(line: &str, file: &str) -> String {
    let suffix = file
        .strip_prefix(THINPACK_NODE_PREFIX)
        .or_else(|| file.strip_prefix(THINPACK_INTERNAL_PREFIX))
        .unwrap_or(file);
    if line.ends_with(')')
        && let Some(open) = line.get(7..).and_then(|rest| rest.find(" ("))
    {
        let prefix_end = 7 + open + 2;
        return format!("{}node:internal/{suffix})", &line[..prefix_end]);
    }
    format!("    at node:internal/{suffix}")
}

fn clean_internal_stack_frames(stack: String) -> String {
    if !stack.contains(THINPACK_NODE_PREFIX) && !stack.contains(THINPACK_INTERNAL_PREFIX) {
        return stack;
    }
    let trimmed = stack.strip_suffix('\n').unwrap_or(&stack);
    let lines: Vec<&str> = trimmed.split('\n').collect();
    let Some(first_frame) = lines.iter().position(|line| line.starts_with("    at ")) else {
        return stack;
    };
    let header = &lines[..first_frame];
    let frame_lines = &lines[first_frame..];

    let mut kept: Vec<&str> = Vec::with_capacity(frame_lines.len());
    let mut fallback: Vec<String> = Vec::new();
    for (index, &line) in frame_lines.iter().enumerate() {
        if matches!(line, "    at call (native)" | "    at apply (native)")
            && let Some(&next) = frame_lines.get(index + 1)
        {
            let next_file = extract_frame_file(next);
            if is_internal_stack_file(next_file) || is_runtime_node_frame(next_file) {
                continue;
            }
        }
        let file = extract_frame_file(line);
        if is_internal_stack_file(file) {
            continue;
        }
        if let Some(file) = file.filter(|file| is_runtime_node_frame(Some(file))) {
            fallback.push(sanitize_runtime_node_frame(line, file));
            continue;
        }
        kept.push(line);
    }

    let mut out = String::with_capacity(stack.len());
    for (index, line) in header.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(line);
    }
    if kept.is_empty() {
        for line in fallback {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line);
        }
    } else {
        for line in kept {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(line);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::clean_internal_stack_frames;

    #[test]
    fn clean_internal_stack_frames_strips_runtime_node_frames_when_user_frames_exist() {
        let raw = "\
TypeError [ERR_INVALID_ARG_TYPE]: bad arg
    at validateString (node:thinpack/internal/validators:1:412)
    at apply (native)
    at getBuiltinModule (thinpack:node/process:3:8130)
    at main (/app/index.js:4:9)
    at call (native)
    at invokeFactory (thinpack:loader:89:12)";
        assert_eq!(
            clean_internal_stack_frames(raw.to_owned()),
            "TypeError [ERR_INVALID_ARG_TYPE]: bad arg\n    at main (/app/index.js:4:9)"
        );

        let message_only =
            "Error: cannot open thinpack:node/process\n    at main (/app/index.js:1:1)";
        assert_eq!(
            clean_internal_stack_frames(message_only.to_owned()),
            message_only
        );
    }

    #[test]
    fn clean_internal_stack_frames_sanitizes_when_only_runtime_frames_exist() {
        let raw = "\
Error: internal boom
    at validateString (node:thinpack/internal/validators:12:45)
    at call (native)
    at getBuiltinModule (thinpack:node/process:3:8130)
    at thinpack:node/timers:7:20
    at <thinpack:main>:1:1";
        assert_eq!(
            clean_internal_stack_frames(raw.to_owned()),
            "\
Error: internal boom
    at validateString (node:internal/validators)
    at getBuiltinModule (node:internal/process)
    at node:internal/timers"
        );
    }

    #[test]
    fn bootstrap_error_stack_hides_or_sanitizes_runtime_node_frames() {
        let mut runtime = crate::RuntimeCore::new().expect("runtime core");
        runtime
            .evaluate_named(
                "node:thinpack/internal/validators",
                "globalThis.__validate = function validateString() { throw new TypeError('bad'); }; undefined;",
            )
            .expect("define validator");
        runtime
            .evaluate_named(
                "thinpack:node/process",
                "globalThis.__getBuiltin = function getBuiltinModule() { return globalThis.__validate.call(null); };\n\
                 globalThis.__captureOnlyInternal = function captureOnly() {\n\
                   const target = { name: 'Error', message: 'captured' };\n\
                   Error.captureStackTrace(target);\n\
                   return target.stack;\n\
                 };\n\
                 undefined;",
            )
            .expect("define process shim");

        let user_stack = match runtime
            .evaluate_named(
                "/app/index.js",
                "(() => { try { globalThis.__getBuiltin(); } catch (e) { return String(e.stack); } })()",
            )
            .expect("run user call")
        {
            crate::OpValue::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        };
        assert!(
            user_stack.contains("/app/index.js"),
            "missing user frame: {user_stack}"
        );
        assert!(
            !user_stack.contains("thinpack:node/"),
            "leaked thinpack:node frame: {user_stack}"
        );
        assert!(
            !user_stack.contains("node:thinpack/internal/"),
            "leaked node:thinpack/internal frame: {user_stack}"
        );
        assert!(
            !user_stack.contains("at call (native)"),
            "leaked native call frame: {user_stack}"
        );

        let internal_only = match runtime
            .evaluate_named(
                "thinpack:node/process",
                "try { globalThis.__getBuiltin(); } catch (e) { String(e.stack) }",
            )
            .expect("run internal-only call")
        {
            crate::OpValue::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        };
        assert!(
            internal_only.contains("    at validateString (node:internal/validators)"),
            "expected sanitized validator frame: {internal_only}"
        );
        assert!(
            internal_only.contains("    at getBuiltinModule (node:internal/process)"),
            "expected sanitized process frame: {internal_only}"
        );
        assert!(
            !internal_only.contains("thinpack:node/")
                && !internal_only.contains("node:thinpack/internal/"),
            "leaked raw runtime frame: {internal_only}"
        );

        let captured_only = match runtime
            .evaluate_named(
                "thinpack:node/process",
                "globalThis.__captureOnlyInternal()",
            )
            .expect("run captureStackTrace")
        {
            crate::OpValue::Text(text) => text,
            other => panic!("expected text, got {other:?}"),
        };
        assert!(
            captured_only.contains("    at captureOnly (node:internal/process)"),
            "expected sanitized captureStackTrace frame: {captured_only}"
        );
    }
}
