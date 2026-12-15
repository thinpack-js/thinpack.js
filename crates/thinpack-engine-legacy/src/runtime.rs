#![expect(
    clippy::needless_pass_by_value,
    reason = "V8 function callbacks receive FunctionCallbackArguments by value"
)]

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::time::Instant;

use deno_core::{JsRuntime, RuntimeOptions, v8};
use thinpack_engine::{
    EngineBackend, ExceptionInfo, InstalledOp, ModuleStatus, OpOutcome, OpValue, PromiseId,
};

use crate::error::LegacyError;
use crate::module::{self, ModuleEvaluation, ModuleStore};
use crate::timer::{TimerKind, TimerStore};
use crate::value::{
    ValueError, bool_arg, exception_info, external_from_usize, external_usize, hidden_property,
    op_value_to_v8, set_property, throw_op_error, throw_type_error, throw_value_error, u32_arg,
    value_to_op_value,
};

const BOOTSTRAP: &str = include_str!("bootstrap.js");

#[derive(Clone)]
struct AdapterState {
    shared: Rc<RefCell<SharedState>>,
}

#[derive(Default)]
struct UnhandledRejections {
    entries: Vec<(v8::Global<v8::Promise>, ExceptionInfo)>,
}

struct SharedState {
    dispatcher: RefCell<Option<thinpack_engine::OpDispatcher>>,
    ops: RefCell<HashMap<u32, InstalledOp>>,
    timers: RefCell<TimerStore>,
    modules: Rc<RefCell<ModuleStore>>,
    rejections: RefCell<UnhandledRejections>,
    pending_exceptions: RefCell<VecDeque<ExceptionInfo>>,
}

struct PendingModule {
    specifier: String,
    promise: v8::Global<v8::Promise>,
}

/// Engine state owned by [`thinpack_engine::RuntimeCore`] for the legacy adapter.
pub struct LegacyRuntime {
    js: JsRuntime,
    shared: Rc<RefCell<SharedState>>,
    module_cache: HashMap<String, v8::Global<v8::Module>>,
    pending_modules: Vec<PendingModule>,
}

impl fmt::Debug for LegacyRuntime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LegacyRuntime")
            .field("pending_modules", &self.pending_modules.len())
            .field("installed_ops", &self.shared.borrow().ops.borrow().len())
            .finish_non_exhaustive()
    }
}

impl Drop for LegacyRuntime {
    fn drop(&mut self) {
        self.pending_modules.clear();
        self.module_cache.clear();
        let shared = self.shared.borrow();
        shared.rejections.borrow_mut().entries.clear();
        shared.ops.borrow_mut().clear();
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

fn shared_from_scope(scope: &v8::PinScope<'_, '_>) -> Rc<RefCell<SharedState>> {
    let op_state = JsRuntime::op_state_from(scope);
    let state = op_state.borrow();
    Rc::clone(&state.borrow::<AdapterState>().shared)
}

fn internal_object<'s>(scope: &v8::PinScope<'s, '_>) -> Option<v8::Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let thinpack = hidden_property(scope, &global, "__thinpack")?;
    let thinpack = v8::Local::<v8::Object>::try_from(thinpack).ok()?;
    let internal = hidden_property(scope, &thinpack, "internal")?;
    v8::Local::<v8::Object>::try_from(internal).ok()
}

fn call_internal<'s>(
    scope: &v8::PinScope<'s, '_>,
    name: &str,
    args: &[v8::Local<'s, v8::Value>],
) -> Option<v8::Local<'s, v8::Value>> {
    let internal = internal_object(scope)?;
    let function = hidden_property(scope, &internal, name)?;
    let function = v8::Local::<v8::Function>::try_from(function).ok()?;
    let receiver: v8::Local<'s, v8::Value> = v8::undefined(scope).into();
    function.call(scope, receiver, args)
}

fn install_ops_in_scope(
    scope: &v8::PinScope<'_, '_>,
    bindings: &[InstalledOp],
    #[cfg(test)] fail_after: Option<usize>,
) -> Result<(), LegacyError> {
    let global = scope.get_current_context().global(scope);
    let thinpack = hidden_property(scope, &global, "__thinpack")
        .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
        .ok_or_else(|| {
            LegacyError::UnsupportedValue("hidden runtime namespace is missing".to_owned())
        })?;
    let ops = hidden_property(scope, &thinpack, "ops")
        .and_then(|value| v8::Local::<v8::Object>::try_from(value).ok())
        .ok_or_else(|| {
            LegacyError::UnsupportedValue("hidden ops namespace is missing".to_owned())
        })?;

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
            .ok_or_else(|| {
                LegacyError::UnsupportedValue("cannot create JavaScript op function".to_owned())
            })?;
        let name_string = v8::String::new(scope, binding.name())
            .ok_or_else(|| LegacyError::UnsupportedValue("op name is too long".to_owned()))?;
        function.set_name(name_string);
        prepared.push((binding.name(), function.into()));
    }

    let mut previous = Vec::with_capacity(prepared.len());
    for (name, _) in &prepared {
        let key = v8::String::new(scope, name)
            .ok_or_else(|| LegacyError::UnsupportedValue("op name is too long".to_owned()))?;
        let existed = ops.has(scope, key.into()).ok_or_else(|| {
            LegacyError::UnsupportedValue("cannot inspect ops namespace".to_owned())
        })?;
        let previous_value = if existed {
            let value = ops.get(scope, key.into()).ok_or_else(|| {
                LegacyError::UnsupportedValue("cannot read existing op".to_owned())
            })?;
            Some(value)
        } else {
            None
        };
        previous.push((*name, previous_value));
    }

    for (applied, (name, function)) in prepared.into_iter().enumerate() {
        let key = v8::String::new(scope, name)
            .ok_or_else(|| LegacyError::UnsupportedValue("op name is too long".to_owned()))?;
        #[cfg(test)]
        let result = if fail_after == Some(applied) {
            Some(false)
        } else {
            ops.set(scope, key.into(), function)
        };
        #[cfg(not(test))]
        let result = ops.set(scope, key.into(), function);
        if result != Some(true) {
            for (name, value) in previous.into_iter().take(applied).rev() {
                let Some(key) = v8::String::new(scope, name) else {
                    break;
                };
                let _ = value.map_or_else(
                    || ops.delete(scope, key.into()),
                    |value| ops.set(scope, key.into(), value),
                );
            }
            #[cfg(test)]
            if let Some(index) = fail_after {
                return Err(LegacyError::InstallFailure(index));
            }
            return Err(LegacyError::UnsupportedValue(
                "cannot commit op installation".to_owned(),
            ));
        }
    }

    let shared = shared_from_scope(scope);
    {
        let shared = shared.borrow();
        let mut installed = shared.ops.borrow_mut();
        for binding in bindings {
            installed.insert(binding.id().0, binding.clone());
        }
        if let Some(binding) = bindings.first() {
            *shared.dispatcher.borrow_mut() = Some(binding.dispatcher().clone());
        }
    }
    Ok(())
}

fn op_callback<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(raw_id) = external_usize(args.data()) else {
        throw_type_error(scope, "invalid op callback data");
        return;
    };
    let Some(raw_id) = raw_id.checked_sub(1) else {
        throw_type_error(scope, "invalid op callback data");
        return;
    };
    let Ok(raw_id) = u32::try_from(raw_id) else {
        throw_type_error(scope, "invalid op callback data");
        return;
    };
    let shared = shared_from_scope(scope);
    let binding = shared.borrow().ops.borrow().get(&raw_id).cloned();
    let Some(binding) = binding else {
        throw_type_error(scope, "op is not installed");
        return;
    };
    let mut arguments = Vec::with_capacity(usize::try_from(args.length()).unwrap_or(0));
    for index in 0..args.length() {
        match value_to_op_value(scope, args.get(index)) {
            Ok(value) => arguments.push(value),
            Err(error) => {
                throw_value_error(scope, &error);
                return;
            }
        }
    }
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

fn bridge_cancel_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(id) = u32_arg(scope, args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let shared = shared_from_scope(scope);
    let dispatcher = shared.borrow().dispatcher.borrow().clone();
    let canceled = dispatcher.is_some_and(|dispatcher| dispatcher.cancel_promise(PromiseId(id)));
    rv.set_bool(canceled);
}

fn bridge_ref_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(id) = u32_arg(scope, args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let shared = shared_from_scope(scope);
    let dispatcher = shared.borrow().dispatcher.borrow().clone();
    let refed = dispatcher.is_some_and(|dispatcher| dispatcher.ref_promise(PromiseId(id)));
    rv.set_bool(refed);
}

fn bridge_unref_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(id) = u32_arg(scope, args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let shared = shared_from_scope(scope);
    let dispatcher = shared.borrow().dispatcher.borrow().clone();
    let unrefed = dispatcher.is_some_and(|dispatcher| dispatcher.unref_promise(PromiseId(id)));
    rv.set_bool(unrefed);
}

fn bridge_schedule_timer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let Some(kind) = u32_arg(scope, args.get(0)).and_then(TimerKind::from_code) else {
        throw_type_error(scope, "invalid timer kind");
        return;
    };
    let Some(delay_ms) = u32_arg(scope, args.get(1)) else {
        throw_type_error(scope, "invalid timer delay");
        return;
    };
    let Some(refed) = bool_arg(args.get(2)) else {
        throw_type_error(scope, "invalid timer ref flag");
        return;
    };
    let shared = shared_from_scope(scope);
    let id = shared
        .borrow()
        .timers
        .borrow_mut()
        .schedule(kind, delay_ms, refed);
    rv.set(v8::Number::new(scope, f64::from(id)).into());
}

fn bridge_clear_timer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let cleared = u32_arg(scope, args.get(0)).is_some_and(|id| {
        let shared = shared_from_scope(scope);
        shared.borrow().timers.borrow_mut().clear(id)
    });
    rv.set_bool(cleared);
}

fn bridge_set_timer_ref<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let changed = match (u32_arg(scope, args.get(0)), bool_arg(args.get(1))) {
        (Some(id), Some(refed)) => {
            let shared = shared_from_scope(scope);
            shared.borrow().timers.borrow_mut().set_refed(id, refed)
        }
        _ => false,
    };
    rv.set_bool(changed);
}

fn bridge_timer_has_ref<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let has_ref = u32_arg(scope, args.get(0)).is_some_and(|id| {
        let shared = shared_from_scope(scope);
        shared.borrow().timers.borrow().has_ref(id)
    });
    rv.set_bool(has_ref);
}

fn bridge_refresh_timer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    mut rv: v8::ReturnValue<'s, v8::Value>,
) {
    let refreshed = u32_arg(scope, args.get(0)).is_some_and(|id| {
        let shared = shared_from_scope(scope);
        shared.borrow().timers.borrow_mut().refresh(id)
    });
    rv.set_bool(refreshed);
}

fn bridge_report_exception<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: v8::FunctionCallbackArguments<'s>,
    _rv: v8::ReturnValue<'s, v8::Value>,
) {
    let exception = exception_info(scope, args.get(0));
    let shared = shared_from_scope(scope);
    shared
        .borrow()
        .pending_exceptions
        .borrow_mut()
        .push_back(exception);
}

fn install_bridge<'s>(
    scope: &v8::PinScope<'s, '_>,
    internal: v8::Local<'s, v8::Object>,
    name: &str,
    callback: impl v8::MapFnTo<v8::FunctionCallback>,
) -> Result<(), LegacyError> {
    let function = v8::Function::builder(callback)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
        .ok_or_else(|| LegacyError::UnsupportedValue("cannot create bridge function".to_owned()))?;
    let function: v8::Local<'s, v8::Value> = function.into();
    if set_property(scope, &internal, name, function) != Some(true) {
        return Err(LegacyError::UnsupportedValue(format!(
            "cannot install internal bridge `{name}`"
        )));
    }
    Ok(())
}

fn install_bridges(js: &mut JsRuntime) -> Result<(), LegacyError> {
    let js = &mut *js;
    deno_core::scope!(scope, js);
    let internal = internal_object(scope).ok_or_else(|| {
        LegacyError::UnsupportedValue("hidden internal namespace is missing".to_owned())
    })?;
    install_bridge(scope, internal, "cancelPromise", bridge_cancel_promise)?;
    install_bridge(scope, internal, "refPromise", bridge_ref_promise)?;
    install_bridge(scope, internal, "unrefPromise", bridge_unref_promise)?;
    install_bridge(scope, internal, "scheduleTimer", bridge_schedule_timer)?;
    install_bridge(scope, internal, "clearTimer", bridge_clear_timer)?;
    install_bridge(scope, internal, "setTimerRef", bridge_set_timer_ref)?;
    install_bridge(scope, internal, "timerHasRef", bridge_timer_has_ref)?;
    install_bridge(scope, internal, "refreshTimer", bridge_refresh_timer)?;
    install_bridge(scope, internal, "reportException", bridge_report_exception)?;
    Ok(())
}

unsafe extern "C" fn promise_reject_callback(message: v8::PromiseRejectMessage<'_>) {
    v8::callback_scope!(unsafe scope, &message);
    let shared = shared_from_scope(scope);
    let promise = message.get_promise();
    match message.get_event() {
        v8::PromiseRejectEvent::PromiseRejectWithNoHandler => {
            let value = message
                .get_value()
                .unwrap_or_else(|| v8::undefined(scope).into());
            let exception = exception_info(scope, value);
            let promise = v8::Global::new(scope, promise);
            let shared = shared.borrow();
            let mut rejections = shared.rejections.borrow_mut();
            if rejections
                .entries
                .iter()
                .any(|(existing, _)| existing == &promise)
            {
                for (existing, existing_exception) in &mut rejections.entries {
                    if existing == &promise {
                        *existing_exception = exception;
                        break;
                    }
                }
            } else {
                rejections.entries.push((promise, exception));
            }
        }
        v8::PromiseRejectEvent::PromiseHandlerAddedAfterReject => {
            let shared = shared.borrow();
            let mut rejections = shared.rejections.borrow_mut();
            rejections
                .entries
                .retain(|(existing, _)| existing != &promise);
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
        let modules = Rc::clone(&shared.borrow().modules);
        let mut remaining = Vec::new();
        let mut progressed = false;
        {
            let js = &mut self.js;
            deno_core::scope!(scope, js);
            for pending in std::mem::take(&mut self.pending_modules) {
                match module::settle_pending_module(scope, &pending.promise) {
                    Some(Ok(())) => {
                        modules
                            .borrow_mut()
                            .set_status(&pending.specifier, ModuleStatus::Evaluated);
                        progressed = true;
                    }
                    Some(Err(exception)) => {
                        modules
                            .borrow_mut()
                            .set_status(&pending.specifier, ModuleStatus::Rejected(exception));
                        remove_unhandled_promise(&shared, &pending.promise);
                        progressed = true;
                    }
                    None => remaining.push(pending),
                }
            }
        }
        self.pending_modules = remaining;
        progressed
    }

    fn dequeue_timer(&self, now: Instant) -> Option<(u32, bool)> {
        let shared = self.shared.borrow();
        shared.timers.borrow_mut().take_due_timer(now)
    }
}

fn remove_unhandled_promise(shared: &Rc<RefCell<SharedState>>, promise: &v8::Global<v8::Promise>) {
    let shared = shared.borrow();
    let mut rejections = shared.rejections.borrow_mut();
    rejections
        .entries
        .retain(|(existing, _)| existing != promise);
}

impl EngineBackend for LegacyBackend {
    type Runtime = LegacyRuntime;
    type Error = LegacyError;

    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error> {
        let modules = Rc::new(RefCell::new(ModuleStore::default()));
        let mut js = JsRuntime::try_new(RuntimeOptions {
            extensions: Vec::new(),
            ..Default::default()
        })
        .map_err(LegacyError::Engine)?;
        let shared = Rc::new(RefCell::new(SharedState {
            dispatcher: RefCell::new(None),
            ops: RefCell::new(HashMap::new()),
            timers: RefCell::new(TimerStore::default()),
            modules,
            rejections: RefCell::new(UnhandledRejections::default()),
            pending_exceptions: RefCell::new(VecDeque::new()),
        }));
        js.op_state().borrow_mut().put(AdapterState {
            shared: Rc::clone(&shared),
        });
        js.execute_script("<thinpack:bootstrap>", BOOTSTRAP.to_owned())
            .map_err(|error| LegacyError::from_js_error(&error))?;
        install_bridges(&mut js)?;
        js.v8_isolate()
            .set_promise_reject_callback(promise_reject_callback);
        Ok(LegacyRuntime {
            js,
            shared,
            module_cache: HashMap::new(),
            pending_modules: Vec::new(),
        })
    }

    fn install_ops(
        &mut self,
        runtime: &mut Self::Runtime,
        bindings: &[InstalledOp],
    ) -> Result<(), Self::Error> {
        deno_core::scope!(scope, &mut runtime.js);
        #[cfg(test)]
        let fail_after = self.fail_install_after;
        install_ops_in_scope(
            scope,
            bindings,
            #[cfg(test)]
            fail_after,
        )
    }

    fn eval_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<OpValue, Self::Error> {
        let value = runtime
            .js
            .execute_script("<thinpack:eval>", source.to_owned())
            .map_err(|error| LegacyError::from_js_error(&error))?;
        deno_core::scope!(scope, &mut runtime.js);
        let value = v8::Local::new(scope, value);
        value_to_op_value(scope, value).map_err(|error| match error {
            ValueError::Unsupported(message) | ValueError::InvalidBigInt(message) => {
                LegacyError::UnsupportedValue(message)
            }
        })
    }

    fn register_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
        source: &str,
    ) -> Result<(), Self::Error> {
        runtime
            .shared
            .borrow()
            .modules
            .borrow_mut()
            .register_source(specifier, source);
        Ok(())
    }

    fn evaluate_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<(), Self::Error> {
        let modules = Rc::clone(&runtime.shared.borrow().modules);
        let evaluation = {
            let mut store = modules.borrow_mut();
            store.set_status(specifier, ModuleStatus::Pending);
            let evaluation = module::evaluate_module(
                &mut runtime.js,
                &store,
                &mut runtime.module_cache,
                specifier,
            );
            drop(store);
            evaluation
        };
        match evaluation {
            ModuleEvaluation::Evaluated => {
                modules
                    .borrow_mut()
                    .set_status(specifier, ModuleStatus::Evaluated);
            }
            ModuleEvaluation::Rejected { exception, promise } => {
                modules
                    .borrow_mut()
                    .set_status(specifier, ModuleStatus::Rejected(exception));
                if let Some(promise) = promise {
                    remove_unhandled_promise(&runtime.shared, &promise);
                }
            }
            ModuleEvaluation::Pending(promise) => {
                runtime.pending_modules.push(PendingModule {
                    specifier: specifier.to_owned(),
                    promise,
                });
            }
        }
        Ok(())
    }

    fn module_status(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<ModuleStatus, Self::Error> {
        Ok(runtime.shared.borrow().modules.borrow().status(specifier))
    }

    fn resolve_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        value: OpValue,
    ) -> Result<(), Self::Error> {
        if let OpValue::Error(error) = value {
            return self.reject_promise(runtime, promise, error);
        }
        deno_core::scope!(scope, &mut runtime.js);
        v8::tc_scope!(let scope, scope);
        let value = op_value_to_v8(scope, value)
            .map_err(|error| LegacyError::UnsupportedValue(error.message().to_owned()))?;
        let id = v8::Number::new(scope, f64::from(promise.0)).into();
        if call_internal(scope, "resolvePromise", &[id, value]).is_none() {
            let exception = scope.exception().map_or_else(
                || ExceptionInfo::new("Error", "resolve failed", None),
                |value| exception_info(scope, value),
            );
            return Err(LegacyError::JsException(exception));
        }
        Ok(())
    }

    fn reject_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        error: thinpack_engine::OpError,
    ) -> Result<(), Self::Error> {
        deno_core::scope!(scope, &mut runtime.js);
        v8::tc_scope!(let scope, scope);
        let id = v8::Number::new(scope, f64::from(promise.0)).into();
        let name = v8::String::new(scope, &error.name)
            .ok_or_else(|| LegacyError::UnsupportedValue("error name is too long".to_owned()))?
            .into();
        let message = v8::String::new(scope, &error.message)
            .ok_or_else(|| LegacyError::UnsupportedValue("error message is too long".to_owned()))?
            .into();
        if call_internal(scope, "rejectPromise", &[id, name, message]).is_none() {
            let exception = scope.exception().map_or_else(
                || ExceptionInfo::new("Error", "reject failed", None),
                |value| exception_info(scope, value),
            );
            return Err(LegacyError::JsException(exception));
        }
        Ok(())
    }

    fn drain_jobs(&mut self, runtime: &mut Self::Runtime) -> Result<usize, Self::Error> {
        let job_exception = {
            let js = &mut runtime.js;
            deno_core::scope!(scope, js);
            v8::tc_scope!(let scope, scope);
            scope.perform_microtask_checkpoint();
            scope.exception().map(|value| exception_info(scope, value))
        };
        if let Some(exception) = job_exception {
            return Err(LegacyError::JsException(exception));
        }
        if let Some(exception) = runtime
            .shared
            .borrow()
            .pending_exceptions
            .borrow_mut()
            .pop_front()
        {
            return Err(LegacyError::JsException(exception));
        }
        let progressed = runtime.poll_pending_modules();
        let pending = !runtime.pending_modules.is_empty();
        Ok(usize::from(progressed || pending))
    }

    fn next_timer_deadline(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<Option<Instant>, Self::Error> {
        Ok(runtime.shared.borrow().timers.borrow().next_deadline())
    }

    fn has_refed_timers_or_immediates(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<bool, Self::Error> {
        Ok(runtime.shared.borrow().timers.borrow().has_refed())
    }

    fn run_due_timer(
        &mut self,
        runtime: &mut Self::Runtime,
        now: Instant,
    ) -> Result<bool, Self::Error> {
        let Some((id, repeating)) = runtime.dequeue_timer(now) else {
            return Ok(false);
        };
        fire_timer(runtime, id, repeating)
    }

    fn run_immediate(&mut self, runtime: &mut Self::Runtime) -> Result<bool, Self::Error> {
        let Some(id) = runtime.shared.borrow().timers.borrow_mut().take_immediate() else {
            return Ok(false);
        };
        fire_timer(runtime, id, false)
    }

    fn unhandled_rejections(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<Vec<ExceptionInfo>, Self::Error> {
        Ok(runtime
            .shared
            .borrow()
            .rejections
            .borrow()
            .entries
            .iter()
            .map(|(_, exception)| exception.clone())
            .collect())
    }
}

fn fire_timer(runtime: &mut LegacyRuntime, id: u32, repeating: bool) -> Result<bool, LegacyError> {
    let result = {
        deno_core::scope!(scope, &mut runtime.js);
        v8::tc_scope!(let scope, scope);
        let args = [
            v8::Number::new(scope, f64::from(id)).into(),
            v8::Boolean::new(scope, repeating).into(),
        ];
        call_internal(scope, "invokeTimer", &args).map_or_else(
            || {
                let exception = scope.exception().map_or_else(
                    || ExceptionInfo::new("Error", "timer callback failed", None),
                    |value| exception_info(scope, value),
                );
                Err(LegacyError::JsException(exception))
            },
            |value| Ok(value.is_true()),
        )
    };
    match result {
        Ok(true) => Ok(true),
        Ok(false) => {
            runtime.shared.borrow().timers.borrow_mut().clear(id);
            Ok(false)
        }
        Err(error) => {
            runtime.shared.borrow().timers.borrow_mut().clear(id);
            Err(error)
        }
    }
}
