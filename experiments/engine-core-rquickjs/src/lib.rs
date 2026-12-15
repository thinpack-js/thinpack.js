//! Native `rquickjs` backend for the engine-agnostic core seam.
//!
//! This crate is an isolated experiment. It implements [`EngineBackend`] on top of
//! `rquickjs` 0.15 with a single runtime/context, an explicit `Deno.core.ops` op
//! installation path, promise stubs keyed by core-allocated [`PromiseId`]s, job
//! draining, and exception reporting.
//!
//! Value mapping at the op boundary:
//!
//! - JS `undefined` maps to [`OpValue::Void`]; booleans, numbers and strings map
//!   directly; `Uint8Array` (including views) maps to [`OpValue::Bytes`]. `null`, plain
//!   objects, symbols, bigints, functions and typed arrays other than `Uint8Array` are
//!   unsupported and throw a `TypeError`.
//! - [`OpValue::Void`], `Bool`, `Number`, `Text` and `Bytes` convert to JavaScript
//!   `undefined`, booleans, numbers, strings and `Uint8Array` respectively.
//!   [`OpValue::Error`] becomes a JavaScript error preserving its name/class and
//!   message: thrown from a sync op call or used to reject an async Promise.
//! - `eval_script` uses the same JS-to-`OpValue` mapping; unsupported script results
//!   surface as [`RQuickJsError::UnsupportedValue`]. JavaScript exceptions from script
//!   evaluation, op callbacks and queued jobs surface as
//!   [`RQuickJsError::JsException`] carrying engine-core [`ExceptionInfo`] with name,
//!   message and stack when available; [`engine_core::CoreError::exception`] exposes the
//!   same structured info through the core error.
//! - Promises allocated by host `RuntimeCore::invoke` calls have no JS-side stub; their
//!   settlements are still observable by the host through
//!   `RuntimeCore::take_promise_result`, and `RuntimeCore::cancel_promise` drops the
//!   driver future and rejects the promise with `AbortError`.
//! - The backend installs rquickjs's host promise rejection tracker and reports the
//!   current unhandled rejections as engine-neutral [`ExceptionInfo`] snapshots through
//!   [`EngineBackend::unhandled_rejections`]. Rejections that are later handled are
//!   removed from the snapshot.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

#[cfg(test)]
mod tests;

use engine_core::{
    EngineBackend, EngineError, ExceptionInfo, InstalledOp, OpError, OpOutcome, OpValue, PromiseId,
};
use rquickjs::function::Rest;
use rquickjs::{Ctx, Exception, Function, Object, Runtime, String as JsString, TypedArray, Value};

const BOOTSTRAP: &str = r#"
(() => {
  const stubs = new Map();
  const builtinErrors = new Map([
    ["Error", Error],
    ["EvalError", EvalError],
    ["RangeError", RangeError],
    ["ReferenceError", ReferenceError],
    ["SyntaxError", SyntaxError],
    ["TypeError", TypeError],
    ["URIError", URIError],
  ]);
  const makeError = (name, message) => {
    const Ctor = builtinErrors.get(name);
    if (Ctor !== undefined) {
      return new Ctor(message);
    }
    const error = new Error(message);
    error.name = name;
    return error;
  };

  globalThis.Deno = { core: { ops: {} } };

  Object.defineProperty(globalThis, "__engineCore", {
    value: {
      createPromise(id) {
        let resolve;
        let reject;
        const promise = new Promise((res, rej) => {
          resolve = res;
          reject = rej;
        });
        stubs.set(id, { resolve, reject });
        return promise;
      },
      resolvePromise(id, value) {
        const stub = stubs.get(id);
        if (stub === undefined) {
          return false;
        }
        stubs.delete(id);
        stub.resolve(value);
        return true;
      },
      rejectPromise(id, name, message) {
        const stub = stubs.get(id);
        if (stub === undefined) {
          return false;
        }
        stubs.delete(id);
        stub.reject(makeError(name, message));
        return true;
      },
      makeError,
    },
    writable: false,
    configurable: false,
    enumerable: false,
  });
})();
"#;

/// Backend failure surfaced through the core's backend error variant.
#[derive(Debug)]
pub enum RQuickJsError {
    Engine(rquickjs::Error),
    JsException(ExceptionInfo),
    UnsupportedValue(String),
}

impl fmt::Display for RQuickJsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Engine(error) => write!(f, "quickjs error: {error}"),
            Self::JsException(exception) => write!(f, "{exception}"),
            Self::UnsupportedValue(message) => {
                write!(f, "unsupported JavaScript value: {message}")
            }
        }
    }
}

impl std::error::Error for RQuickJsError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Engine(error) => Some(error),
            _ => None,
        }
    }
}

impl EngineError for RQuickJsError {
    fn exception(&self) -> Option<&ExceptionInfo> {
        match self {
            Self::JsException(exception) => Some(exception),
            Self::Engine(_) | Self::UnsupportedValue(_) => None,
        }
    }
}

/// Currently unhandled promise rejections keyed by promise identity.
#[derive(Default)]
struct RejectionState {
    entries: Vec<(u64, ExceptionInfo)>,
}

impl RejectionState {
    fn record_unhandled(&mut self, key: u64, exception: ExceptionInfo) {
        if let Some((_, existing)) = self.entries.iter_mut().find(|(entry, _)| *entry == key) {
            *existing = exception;
        } else {
            self.entries.push((key, exception));
        }
    }

    fn mark_handled(&mut self, key: u64) {
        self.entries.retain(|(entry, _)| *entry != key);
    }

    fn snapshot(&self) -> Vec<ExceptionInfo> {
        self.entries
            .iter()
            .map(|(_, exception)| exception.clone())
            .collect()
    }
}

/// Engine state owned by [`engine_core::RuntimeCore`].
pub struct RQuickJsRuntime {
    runtime: Runtime,
    context: rquickjs::Context,
    unhandled_rejections: Rc<RefCell<RejectionState>>,
}

/// Native `rquickjs` implementation of [`EngineBackend`].
#[derive(Debug, Default, Clone, Copy)]
pub struct RQuickJsBackend;

impl RQuickJsBackend {
    pub fn new() -> Self {
        Self
    }
}

impl EngineBackend for RQuickJsBackend {
    type Runtime = RQuickJsRuntime;
    type Error = RQuickJsError;

    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error> {
        let runtime = Runtime::new().map_err(RQuickJsError::Engine)?;
        let unhandled_rejections = Rc::new(RefCell::new(RejectionState::default()));
        {
            let tracked = Rc::clone(&unhandled_rejections);
            runtime.set_host_promise_rejection_tracker(Some(Box::new(
                move |_ctx, promise, reason, is_handled| {
                    let key = promise_key(&promise);
                    if is_handled {
                        tracked.borrow_mut().mark_handled(key);
                    } else {
                        let exception = exception_details(&reason);
                        tracked.borrow_mut().record_unhandled(key, exception);
                    }
                },
            )));
        }
        let context = rquickjs::Context::full(&runtime).map_err(RQuickJsError::Engine)?;
        context.with(|ctx| {
            ctx.eval::<(), _>(BOOTSTRAP)
                .map_err(|error| map_engine_error(&ctx, error))
        })?;
        Ok(RQuickJsRuntime {
            runtime,
            context,
            unhandled_rejections,
        })
    }

    fn install_op(
        &mut self,
        runtime: &mut Self::Runtime,
        binding: InstalledOp,
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            install_op_in_ctx(&ctx, binding).map_err(|error| map_engine_error(&ctx, error))
        })
    }

    fn eval_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<OpValue, Self::Error> {
        runtime
            .context
            .with(|ctx| match ctx.eval::<Value<'_>, _>(source) {
                Ok(value) => js_value_to_op_value(value).map_err(|error| match error {
                    ConversionError::Unsupported(message) => {
                        RQuickJsError::UnsupportedValue(message)
                    }
                    ConversionError::QuickJs(error) => map_engine_error(&ctx, error),
                }),
                Err(error) => Err(map_engine_error(&ctx, error)),
            })
    }

    fn resolve_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        value: OpValue,
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            resolve_promise_in_ctx(&ctx, promise, value)
                .map_err(|error| map_engine_error(&ctx, error))
        })
    }

    fn reject_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        error: OpError,
    ) -> Result<(), Self::Error> {
        runtime.context.with(|ctx| {
            reject_promise_in_ctx(&ctx, promise, error)
                .map_err(|error| map_engine_error(&ctx, error))
        })
    }

    fn drain_jobs(&mut self, runtime: &mut Self::Runtime) -> Result<usize, Self::Error> {
        let had_jobs = runtime.runtime.is_job_pending();
        runtime.context.with(|ctx| match ctx.drain_jobs() {
            Ok(()) => Ok(usize::from(had_jobs)),
            Err(job_error) => {
                let value = job_error
                    .into_value(&ctx)
                    .map_err(|error| map_engine_error(&ctx, error))?;
                Err(RQuickJsError::JsException(exception_details(&value)))
            }
        })
    }

    fn unhandled_rejections(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<Vec<ExceptionInfo>, Self::Error> {
        Ok(runtime.unhandled_rejections.borrow().snapshot())
    }
}

fn promise_key(promise: &Value<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    promise.hash(&mut hasher);
    hasher.finish()
}

fn install_op_in_ctx<'js>(ctx: &Ctx<'js>, op: InstalledOp) -> rquickjs::Result<()> {
    let deno: Object<'js> = ctx.globals().get("Deno")?;
    let core: Object<'js> = deno.get("core")?;
    let ops: Object<'js> = core.get("ops")?;

    let binding = op.clone();
    let function = Function::new(
        ctx.clone(),
        move |call_ctx: Ctx<'js>, raw_args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
            let args =
                convert_args(raw_args.0).map_err(|error| argument_error_to_js(&call_ctx, error))?;
            match binding.invoke(args) {
                Ok(OpOutcome::Value(OpValue::Error(error))) => throw_op_error(&call_ctx, &error),
                Ok(OpOutcome::Value(value)) => op_value_to_js(&call_ctx, value),
                Ok(OpOutcome::Promise(promise)) => {
                    let helpers = engine_helpers(&call_ctx)?;
                    let create_promise: Function<'js> = helpers.get("createPromise")?;
                    create_promise.call((promise.0,))
                }
                Err(error) => throw_op_error(&call_ctx, &OpError::new(error.to_string())),
            }
        },
    )?;

    ops.set(op.name(), function)
}

enum ConversionError {
    Unsupported(String),
    QuickJs(rquickjs::Error),
}

impl From<rquickjs::Error> for ConversionError {
    fn from(error: rquickjs::Error) -> Self {
        Self::QuickJs(error)
    }
}

fn convert_args<'js>(values: Vec<Value<'js>>) -> Result<Vec<OpValue>, ConversionError> {
    values.into_iter().map(js_value_to_op_value).collect()
}

fn js_value_to_op_value<'js>(value: Value<'js>) -> Result<OpValue, ConversionError> {
    if value.is_undefined() {
        return Ok(OpValue::Void);
    }
    if let Some(value) = value.as_bool() {
        return Ok(OpValue::Bool(value));
    }
    if let Some(value) = value.as_number() {
        return Ok(OpValue::Number(value));
    }
    if let Some(value) = value.as_string() {
        return Ok(OpValue::Text(value.to_string()?));
    }
    if value.is_object()
        && value
            .as_object()
            .is_some_and(|object| object.is_typed_array::<u8>())
    {
        let typed = TypedArray::<u8>::from_value(value)?;
        // SAFETY: the bytes are copied before any further JavaScript runs.
        let bytes = unsafe { typed.as_bytes() }
            .ok_or_else(|| ConversionError::Unsupported("detached Uint8Array".to_owned()))?;
        return Ok(OpValue::Bytes(bytes.to_vec()));
    }

    Err(ConversionError::Unsupported(format!(
        "unsupported op argument type `{}`; expected undefined, boolean, number, \
         string or Uint8Array",
        describe_value_type(&value)
    )))
}

fn argument_error_to_js(ctx: &Ctx<'_>, error: ConversionError) -> rquickjs::Error {
    match error {
        ConversionError::Unsupported(message) => Exception::throw_type(ctx, &message),
        ConversionError::QuickJs(error) => error,
    }
}

fn op_value_to_js<'js>(ctx: &Ctx<'js>, value: OpValue) -> rquickjs::Result<Value<'js>> {
    match value {
        OpValue::Void => Ok(Value::new_undefined(ctx.clone())),
        OpValue::Bool(value) => Ok(Value::new_bool(ctx.clone(), value)),
        OpValue::Number(value) => Ok(Value::new_number(ctx.clone(), value)),
        OpValue::Text(text) => Ok(JsString::from_str(ctx.clone(), &text)?.into_value()),
        OpValue::Bytes(bytes) => Ok(TypedArray::<u8>::new_copy(ctx.clone(), bytes)?.into_value()),
        OpValue::Error(error) => make_js_error(ctx, &error),
    }
}

fn engine_helpers<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<Object<'js>> {
    ctx.globals().get("__engineCore")
}

fn make_js_error<'js>(ctx: &Ctx<'js>, error: &OpError) -> rquickjs::Result<Value<'js>> {
    let make_error: Function<'js> = engine_helpers(ctx)?.get("makeError")?;
    make_error.call((error.name.as_str(), error.message.as_str()))
}

fn throw_op_error<'js>(ctx: &Ctx<'js>, error: &OpError) -> rquickjs::Result<Value<'js>> {
    let value = make_js_error(ctx, error)?;
    Err(ctx.throw(value))
}

fn resolve_promise_in_ctx<'js>(
    ctx: &Ctx<'js>,
    promise: PromiseId,
    value: OpValue,
) -> rquickjs::Result<()> {
    if let OpValue::Error(error) = value {
        return reject_promise_in_ctx(ctx, promise, error);
    }
    let js_value = op_value_to_js(ctx, value)?;
    let resolve: Function<'js> = engine_helpers(ctx)?.get("resolvePromise")?;
    // Host-invoked ops have core promise ids but no JS promise stub; settlement
    // returns false for those and is intentionally ignored.
    let _: bool = resolve.call((promise.0, js_value))?;
    Ok(())
}

fn reject_promise_in_ctx<'js>(
    ctx: &Ctx<'js>,
    promise: PromiseId,
    error: OpError,
) -> rquickjs::Result<()> {
    let reject: Function<'js> = engine_helpers(ctx)?.get("rejectPromise")?;
    let _: bool = reject.call((promise.0, error.name.as_str(), error.message.as_str()))?;
    Ok(())
}

fn map_engine_error<'js>(ctx: &Ctx<'js>, error: rquickjs::Error) -> RQuickJsError {
    if matches!(error, rquickjs::Error::Exception) {
        let value = ctx.catch();
        RQuickJsError::JsException(exception_details(&value))
    } else {
        RQuickJsError::Engine(error)
    }
}

fn exception_details(value: &Value<'_>) -> ExceptionInfo {
    if let Some(exception) = value.as_exception() {
        let name = exception
            .get::<_, Option<String>>("name")
            .ok()
            .flatten()
            .unwrap_or_else(|| "Error".to_owned());
        let message = exception.message().unwrap_or_default();
        let stack = exception.stack();
        ExceptionInfo::new(name, message, stack)
    } else {
        ExceptionInfo::new("Error", thrown_value_message(value), None)
    }
}

fn thrown_value_message(value: &Value<'_>) -> String {
    if let Some(value) = value.as_string() {
        return match value.to_string() {
            Ok(value) => value,
            Err(_) => "<invalid UTF-8 string>".to_owned(),
        };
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

fn describe_value_type(value: &Value<'_>) -> &'static str {
    if value.is_undefined() {
        "undefined"
    } else if value.is_null() {
        "null"
    } else if value.is_bool() {
        "boolean"
    } else if value.is_number() {
        "number"
    } else if value.is_string() {
        "string"
    } else if value.is_big_int() {
        "bigint"
    } else if value.is_symbol() {
        "symbol"
    } else if value.is_function() {
        "function"
    } else if value.is_array() {
        "array"
    } else if value.is_promise() {
        "promise"
    } else if value.is_object() {
        "object"
    } else {
        value.type_name()
    }
}
