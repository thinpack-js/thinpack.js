#![expect(
    clippy::needless_pass_by_value,
    reason = "V8 function callbacks receive FunctionCallbackArguments by value"
)]

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use deno_core::v8::{self, Global, Local, Object, PinScope, Promise, Value};
use deno_core::{JsRuntime, RuntimeOptions};
use thinpack_engine::{
    EngineBackend, ExceptionInfo, InstalledOp, ModuleStatus, OpDispatcher, OpError, OpOutcome,
    OpValue, PromiseId,
};

use crate::LegacyError;
use crate::module::{self, ModuleEvaluation, ModuleStore};
use crate::value::{
    bool_arg, caught_or, exception_info, external_from_usize, external_usize, hidden_function,
    hidden_object, op_value_to_v8, simple_exception as exc, throw_op_error, throw_type_error,
    throw_value_error, u32_arg, value_to_op_value,
};

const BOOTSTRAP: &str = include_str!("bootstrap.js");
const BRIDGE_NAMES: &str = "cancelPromise refPromise unrefPromise scheduleTimer clearTimer setTimerRef timerHasRef refreshTimer reportException";

type Result<T> = std::result::Result<T, LegacyError>;

#[derive(Default)]
struct SharedState {
    dispatcher: Option<OpDispatcher>,
    ops: HashMap<u32, InstalledOp>,
    timers: TimerStore,
    rejections: Vec<(Global<Promise>, ExceptionInfo)>,
    pending_exceptions: VecDeque<ExceptionInfo>,
}

struct PendingModule(String, Global<Promise>);

/// Engine state owned by [`thinpack_engine::RuntimeCore`] for the legacy adapter.
pub struct LegacyRuntime {
    js: JsRuntime,
    shared: Rc<RefCell<SharedState>>,
    modules: ModuleStore,
    module_cache: HashMap<String, Global<v8::Module>>,
    pending_modules: Vec<PendingModule>,
}

impl fmt::Debug for LegacyRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LegacyRuntime")
            .field("pending_modules", &self.pending_modules.len())
            .field("installed_ops", &self.shared.borrow().ops.len())
            .finish_non_exhaustive()
    }
}

impl Drop for LegacyRuntime {
    fn drop(&mut self) {
        self.pending_modules.clear();
        self.module_cache.clear();
        self.shared.borrow_mut().rejections.clear();
        self.shared.borrow_mut().ops.clear();
    }
}

/// Legacy `deno_core`/`v8x` implementation of [`EngineBackend`].
#[derive(Debug, Default, Clone, Copy)]
pub struct LegacyBackend {
    #[cfg(test)]
    fail_install_after: Option<usize>,
}

impl LegacyBackend {
    /// Creates a legacy backend instance.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            #[cfg(test)]
            fail_install_after: None,
        }
    }

    #[cfg(test)]
    pub(crate) const fn with_install_failure(index: usize) -> Self {
        Self {
            fail_install_after: Some(index),
        }
    }
}

fn fail(message: impl Into<String>) -> LegacyError {
    LegacyError::UnsupportedValue(message.into())
}

fn shared_from_scope(scope: &PinScope<'_, '_>) -> Rc<RefCell<SharedState>> {
    let op_state = JsRuntime::op_state_from(scope);
    let state = op_state.borrow();
    Rc::clone(state.borrow::<Rc<RefCell<SharedState>>>())
}

fn internal_object<'s>(scope: &PinScope<'s, '_>) -> Option<Local<'s, Object>> {
    let global = scope.get_current_context().global(scope);
    let thinpack = hidden_object(scope, &global, "__thinpack")?;
    hidden_object(scope, &thinpack, "internal")
}

fn call_internal<'s>(
    scope: &PinScope<'s, '_>,
    name: &str,
    args: &[Local<'s, Value>],
) -> Option<Local<'s, Value>> {
    let internal = internal_object(scope)?;
    let function = hidden_function(scope, &internal, name)?;
    let receiver: Local<'s, Value> = v8::undefined(scope).into();
    function.call(scope, receiver, args)
}

fn callback_index(data: Local<'_, Value>) -> Option<usize> {
    external_usize(data).and_then(|raw| raw.checked_sub(1))
}

fn forget_rejection(shared: &Rc<RefCell<SharedState>>, promise: &Global<Promise>) {
    let mut state = shared.borrow_mut();
    state.rejections.retain(|(existing, _)| existing != promise);
}

fn install_ops_in_scope(
    scope: &PinScope<'_, '_>,
    bindings: &[InstalledOp],
    #[cfg(test)] fail_after: Option<usize>,
) -> Result<()> {
    let global = scope.get_current_context().global(scope);
    let thinpack = hidden_object(scope, &global, "__thinpack")
        .ok_or_else(|| fail("hidden runtime namespace is missing"))?;
    let ops = hidden_object(scope, &thinpack, "ops")
        .ok_or_else(|| fail("hidden ops namespace is missing"))?;

    let mut prepared = Vec::with_capacity(bindings.len());
    for binding in bindings {
        let data = external_from_usize(
            scope,
            usize::try_from(binding.id().0 + 1).expect("op id fits"),
        );
        let function = v8::Function::builder(op_callback)
            .data(data)
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
            .ok_or_else(|| fail("cannot create JavaScript op function"))?;
        let key =
            v8::String::new(scope, binding.name()).ok_or_else(|| fail("op name is too long"))?;
        function.set_name(key);
        prepared.push((key, function));
    }

    for (applied, &(key, function)) in prepared.iter().enumerate() {
        #[cfg(test)]
        let result = if fail_after == Some(applied) {
            Some(false)
        } else {
            ops.set(scope, key.into(), function.into())
        };
        #[cfg(not(test))]
        let result = ops.set(scope, key.into(), function.into());
        if result != Some(true) {
            for &(key, _) in prepared[..applied].iter().rev() {
                let _ = ops.delete(scope, key.into());
            }
            #[cfg(test)]
            if let Some(index) = fail_after {
                return Err(LegacyError::InstallFailure(index));
            }
            return Err(fail("cannot commit op installation"));
        }
    }

    let shared = shared_from_scope(scope);
    let mut state = shared.borrow_mut();
    state
        .ops
        .extend(bindings.iter().map(|b| (b.id().0, b.clone())));
    if let Some(binding) = bindings.first() {
        state.dispatcher = Some(binding.dispatcher().clone());
    }
    Ok(())
}

fn op_callback<'s>(
    scope: &mut PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, Value>,
) {
    let Some(raw_id) = callback_index(args.data()).and_then(|raw| u32::try_from(raw).ok()) else {
        throw_type_error(scope, "invalid op callback data");
        return;
    };
    let shared = shared_from_scope(scope);
    let Some(binding) = shared.borrow().ops.get(&raw_id).cloned() else {
        throw_type_error(scope, "op is not installed");
        return;
    };
    let arguments = (0..args.length())
        .map(|index| value_to_op_value(scope, args.get(index)))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| throw_value_error(scope, &error))
        .ok();
    let Some(arguments) = arguments else {
        return;
    };
    match binding.invoke(arguments) {
        Ok(OpOutcome::Value(OpValue::Error(error))) => {
            let _ = throw_op_error(scope, &error);
        }
        Ok(OpOutcome::Value(value)) => match op_value_to_v8(scope, value) {
            Ok(value) => rv.set(value),
            Err(error) => throw_value_error(scope, &error),
        },
        Ok(OpOutcome::Promise(promise)) => {
            let id = v8::Number::new(scope, f64::from(promise.0)).into();
            if let Some(promise_value) = call_internal(scope, "createPromise", &[id]) {
                rv.set(promise_value);
            }
        }
        Err(error) => throw_type_error(scope, &error.to_string()),
    }
}

fn bridge_callback<'s>(
    scope: &mut PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, Value>,
) {
    let Some(bridge) =
        callback_index(args.data()).and_then(|index| BRIDGE_NAMES.split_whitespace().nth(index))
    else {
        throw_type_error(scope, "invalid bridge callback");
        return;
    };
    let shared = shared_from_scope(scope);
    match bridge {
        "cancelPromise" | "refPromise" | "unrefPromise" => {
            let result = u32_arg(scope, args.get(0)).is_some_and(|id| {
                let dispatcher = shared.borrow().dispatcher.clone();
                let id = PromiseId(id);
                dispatcher.is_some_and(|dispatcher| match bridge {
                    "cancelPromise" => dispatcher.cancel_promise(id),
                    "refPromise" => dispatcher.ref_promise(id),
                    _ => dispatcher.unref_promise(id),
                })
            });
            rv.set_bool(result);
        }
        "scheduleTimer" => {
            let kind = u32_arg(scope, args.get(0)).filter(|kind| *kind <= IMMEDIATE);
            let delay = u32_arg(scope, args.get(1));
            let refed = bool_arg(args.get(2));
            let (Some(kind), Some(delay), Some(refed)) = (kind, delay, refed) else {
                throw_type_error(scope, "invalid timer arguments");
                return;
            };
            let id = shared.borrow_mut().timers.schedule(kind, delay, refed);
            rv.set(v8::Number::new(scope, f64::from(id)).into());
        }
        "clearTimer" => rv.set_bool(
            u32_arg(scope, args.get(0)).is_some_and(|id| shared.borrow_mut().timers.clear(id)),
        ),
        "setTimerRef" => rv.set_bool(match (u32_arg(scope, args.get(0)), bool_arg(args.get(1))) {
            (Some(id), Some(refed)) => shared.borrow_mut().timers.set_refed(id, refed),
            _ => false,
        }),
        "timerHasRef" => rv.set_bool(
            u32_arg(scope, args.get(0)).is_some_and(|id| shared.borrow().timers.has_ref(id)),
        ),
        "refreshTimer" => rv.set_bool(
            u32_arg(scope, args.get(0)).is_some_and(|id| shared.borrow_mut().timers.refresh(id)),
        ),
        "reportException" => {
            let exception = exception_info(scope, args.get(0));
            shared.borrow_mut().pending_exceptions.push_back(exception);
        }
        _ => throw_type_error(scope, "invalid bridge callback"),
    }
}

fn install_bridges(js: &mut JsRuntime) -> Result<()> {
    let js = &mut *js;
    deno_core::scope!(scope, js);
    let internal =
        internal_object(scope).ok_or_else(|| fail("hidden internal namespace is missing"))?;
    for (index, name) in BRIDGE_NAMES.split_whitespace().enumerate() {
        let function = v8::Function::builder(bridge_callback)
            .data(external_from_usize(scope, index + 1))
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
            .ok_or_else(|| fail("cannot create bridge function"))?;
        let key = v8::String::new(scope, name).ok_or_else(|| fail("bridge name is too long"))?;
        if internal.set(scope, key.into(), function.into()) != Some(true) {
            return Err(fail(format!("cannot install internal bridge `{name}`")));
        }
    }
    Ok(())
}

unsafe extern "C" fn promise_reject_callback(message: v8::PromiseRejectMessage<'_>) {
    v8::callback_scope!(unsafe scope, &message);
    let shared = shared_from_scope(scope);
    let promise = Global::new(scope, message.get_promise());
    match message.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
            let undefined = v8::undefined(scope).into();
            let exception = exception_info(scope, message.get_value().unwrap_or(undefined));
            let mut state = shared.borrow_mut();
            if let Some(index) = state.rejections.iter().position(|(p, _)| p == &promise) {
                state.rejections[index].1 = exception;
            } else {
                state.rejections.push((promise, exception));
            }
        }
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
            forget_rejection(&shared, &promise);
        }
        v8::PromiseRejectEvent::PromiseRejectAfterResolved
        | v8::PromiseRejectEvent::PromiseResolveAfterResolved => {}
    }
}

impl LegacyRuntime {
    fn poll_pending_modules(&mut self) -> bool {
        if self.pending_modules.is_empty() {
            return false;
        }
        let shared = Rc::clone(&self.shared);
        let mut remaining = Vec::new();
        let mut progressed = false;
        {
            deno_core::scope!(scope, &mut self.js);
            for pending in std::mem::take(&mut self.pending_modules) {
                match module::settle_pending_module(scope, &pending.1) {
                    Some(Ok(())) => {
                        self.modules.set_status(&pending.0, ModuleStatus::Evaluated);
                        progressed = true;
                    }
                    Some(Err(exception)) => {
                        self.modules
                            .set_status(&pending.0, ModuleStatus::Rejected(exception));
                        forget_rejection(&shared, &pending.1);
                        progressed = true;
                    }
                    None => remaining.push(pending),
                }
            }
        }
        self.pending_modules = remaining;
        progressed
    }
}

impl EngineBackend for LegacyBackend {
    type Runtime = LegacyRuntime;
    type Error = LegacyError;

    fn create_runtime(&mut self) -> Result<Self::Runtime> {
        let mut js = JsRuntime::try_new(RuntimeOptions::default()).map_err(LegacyError::Engine)?;
        let shared = Rc::new(RefCell::new(SharedState::default()));
        js.op_state().borrow_mut().put(Rc::clone(&shared));
        js.execute_script("<thinpack:bootstrap>", BOOTSTRAP.to_owned())
            .map_err(|error| LegacyError::from_js_error(&error))?;
        install_bridges(&mut js)?;
        js.v8_isolate()
            .set_promise_reject_callback(promise_reject_callback);
        Ok(LegacyRuntime {
            js,
            shared,
            modules: ModuleStore::default(),
            module_cache: HashMap::new(),
            pending_modules: Vec::new(),
        })
    }

    fn install_ops(&mut self, rt: &mut LegacyRuntime, ops: &[InstalledOp]) -> Result<()> {
        deno_core::scope!(scope, &mut rt.js);
        install_ops_in_scope(
            scope,
            ops,
            #[cfg(test)]
            self.fail_install_after,
        )
    }

    fn eval_script(&mut self, rt: &mut LegacyRuntime, source: &str) -> Result<OpValue> {
        let value = rt
            .js
            .execute_script("<thinpack:eval>", source.to_owned())
            .map_err(|e| LegacyError::from_js_error(&e))?;
        deno_core::scope!(scope, &mut rt.js);
        let value = Local::new(scope, value);
        value_to_op_value(scope, value).map_err(LegacyError::from)
    }

    fn register_module(&mut self, rt: &mut LegacyRuntime, spec: &str, src: &str) -> Result<()> {
        rt.modules.register_source(spec, src);
        Ok(())
    }

    fn evaluate_module(&mut self, rt: &mut LegacyRuntime, spec: &str) -> Result<()> {
        rt.modules.set_status(spec, ModuleStatus::Pending);
        let evaluation =
            module::evaluate_module(&mut rt.js, &rt.modules, &mut rt.module_cache, spec);
        match evaluation {
            ModuleEvaluation::Evaluated => rt.modules.set_status(spec, ModuleStatus::Evaluated),
            ModuleEvaluation::Rejected { exception, promise } => {
                rt.modules
                    .set_status(spec, ModuleStatus::Rejected(exception));
                if let Some(promise) = promise {
                    forget_rejection(&rt.shared, &promise);
                }
            }
            ModuleEvaluation::Pending(promise) => {
                rt.pending_modules
                    .push(PendingModule(spec.to_owned(), promise));
            }
        }
        Ok(())
    }

    fn module_status(&mut self, rt: &mut LegacyRuntime, spec: &str) -> Result<ModuleStatus> {
        Ok(rt.modules.status(spec))
    }

    fn resolve_promise(&mut self, rt: &mut LegacyRuntime, id: PromiseId, v: OpValue) -> Result<()> {
        if let OpValue::Error(error) = v {
            return self.reject_promise(rt, id, error);
        }
        deno_core::scope!(scope, &mut rt.js);
        v8::tc_scope!(let scope, scope);
        let value = op_value_to_v8(scope, v).map_err(LegacyError::from)?;
        let id = v8::Number::new(scope, f64::from(id.0)).into();
        if call_internal(scope, "resolvePromise", &[id, value]).is_none() {
            let error = caught_or(scope, scope.exception(), exc("Error", "resolve failed"));
            return Err(LegacyError::JsException(error));
        }
        Ok(())
    }

    fn reject_promise(&mut self, rt: &mut LegacyRuntime, id: PromiseId, e: OpError) -> Result<()> {
        deno_core::scope!(scope, &mut rt.js);
        v8::tc_scope!(let scope, scope);
        let id = v8::Number::new(scope, f64::from(id.0)).into();
        let name = v8::String::new(scope, &e.name).ok_or_else(|| fail("error name is too long"))?;
        let message =
            v8::String::new(scope, &e.message).ok_or_else(|| fail("error message is too long"))?;
        if call_internal(scope, "rejectPromise", &[id, name.into(), message.into()]).is_none() {
            let error = caught_or(scope, scope.exception(), exc("Error", "reject failed"));
            return Err(LegacyError::JsException(error));
        }
        Ok(())
    }

    fn drain_jobs(&mut self, rt: &mut LegacyRuntime) -> Result<usize> {
        let job_exception = {
            let js = &mut rt.js;
            deno_core::scope!(scope, js);
            v8::tc_scope!(let scope, scope);
            scope.perform_microtask_checkpoint();
            scope.exception().map(|value| exception_info(scope, value))
        };
        let exception =
            job_exception.or_else(|| rt.shared.borrow_mut().pending_exceptions.pop_front());
        if let Some(exception) = exception {
            return Err(LegacyError::JsException(exception));
        }
        let progressed = rt.poll_pending_modules();
        Ok(usize::from(progressed || !rt.pending_modules.is_empty()))
    }

    fn next_timer_deadline(&mut self, rt: &mut LegacyRuntime) -> Result<Option<Instant>> {
        Ok(rt.shared.borrow().timers.next_deadline())
    }

    fn has_refed_timers_or_immediates(&mut self, rt: &mut LegacyRuntime) -> Result<bool> {
        Ok(rt.shared.borrow().timers.has_refed())
    }

    fn run_due_timer(&mut self, rt: &mut LegacyRuntime, now: Instant) -> Result<bool> {
        let timer = rt.shared.borrow_mut().timers.take_due_timer(now);
        timer.map_or(Ok(false), |(id, repeating)| fire_timer(rt, id, repeating))
    }

    fn run_immediate(&mut self, rt: &mut LegacyRuntime) -> Result<bool> {
        let id = rt.shared.borrow_mut().timers.take_immediate();
        id.map_or(Ok(false), |id| fire_timer(rt, id, false))
    }

    fn unhandled_rejections(&mut self, rt: &mut LegacyRuntime) -> Result<Vec<ExceptionInfo>> {
        let state = rt.shared.borrow();
        Ok(state.rejections.iter().map(|(_, e)| e.clone()).collect())
    }
}

fn fire_timer(rt: &mut LegacyRuntime, id: u32, repeating: bool) -> Result<bool> {
    let result = {
        deno_core::scope!(scope, &mut rt.js);
        v8::tc_scope!(let scope, scope);
        let args = [
            v8::Number::new(scope, f64::from(id)).into(),
            v8::Boolean::new(scope, repeating).into(),
        ];
        let invoked = call_internal(scope, "invokeTimer", &args);
        invoked.map_or_else(
            || {
                let error = caught_or(
                    scope,
                    scope.exception(),
                    exc("Error", "timer callback failed"),
                );
                Err(LegacyError::JsException(error))
            },
            |value| Ok(value.is_true()),
        )
    };
    if !matches!(&result, Ok(true)) {
        rt.shared.borrow_mut().timers.clear(id);
    }
    result
}

const INTERVAL: u32 = 1;
const IMMEDIATE: u32 = 2;

struct TimerEntry(u32, Duration, Option<Instant>, bool);

#[derive(Default)]
struct TimerStore {
    next_id: u32,
    timers: HashMap<u32, TimerEntry>,
}

impl TimerStore {
    fn schedule(&mut self, kind: u32, delay_ms: u32, refed: bool) -> u32 {
        let id = self.next_id;
        self.next_id = id.checked_add(1).expect("timer id space exhausted");
        let delay = if kind == IMMEDIATE {
            Duration::ZERO
        } else {
            Duration::from_millis(u64::from(delay_ms))
        };
        let due = (kind != IMMEDIATE).then(|| Instant::now() + delay);
        let entry = TimerEntry(kind, delay, due, refed);
        self.timers.insert(id, entry);
        id
    }

    fn clear(&mut self, id: u32) -> bool {
        self.timers.remove(&id).is_some()
    }

    fn set_refed(&mut self, id: u32, refed: bool) -> bool {
        self.timers.get_mut(&id).is_some_and(|entry| {
            entry.3 = refed;
            true
        })
    }

    fn has_ref(&self, id: u32) -> bool {
        self.timers.get(&id).is_some_and(|entry| entry.3)
    }

    fn refresh(&mut self, id: u32) -> bool {
        let Some(entry) = self
            .timers
            .get_mut(&id)
            .filter(|entry| entry.0 != IMMEDIATE)
        else {
            return false;
        };
        entry.2 = Some(Instant::now() + entry.1);
        true
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.timers.values().filter_map(|entry| entry.2).min()
    }

    fn has_refed(&self) -> bool {
        self.timers.values().any(|entry| entry.3)
    }

    fn take_due_timer(&mut self, now: Instant) -> Option<(u32, bool)> {
        let (id, _) = self
            .timers
            .iter()
            .filter_map(|(id, entry)| {
                let due = entry.2?;
                (due <= now).then_some((*id, due))
            })
            .min_by_key(|(id, due)| (*due, *id))?;
        let kind = self.timers.get(&id)?.0;
        if kind == IMMEDIATE {
            return None;
        }
        let repeating = kind == INTERVAL;
        if repeating {
            let entry = self.timers.get_mut(&id)?;
            entry.2 = Some(Instant::now().max(now) + entry.1);
        } else {
            self.timers.remove(&id);
        }
        Some((id, repeating))
    }

    fn take_immediate(&mut self) -> Option<u32> {
        let id = self
            .timers
            .iter()
            .filter(|(_, entry)| entry.0 == IMMEDIATE)
            .map(|(&id, _)| id)
            .min()?;
        self.timers.remove(&id);
        Some(id)
    }
}
