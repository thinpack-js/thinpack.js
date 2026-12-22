use std::cell::RefCell;
use std::ptr::NonNull;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use smallvec::SmallVec;

use super::BridgeHelpers;
use super::convert::{
    ToJsHelpers, argument_error_to_js, convert_args_small, convert_args_vec, engine_helpers,
    error_property_arguments, js_value_to_op_value, make_rejected_promise, op_value_to_js,
    op_value_to_js_with, throw_js_error, throw_op_error, value_into_raw, write_mutable_views,
};
use super::error::exception_details;
use super::timers::js_u32_from_f64;
use crate::dispatch::{InstalledOp, OpDispatcher};
use crate::error::JsError;
use crate::extension::{DirectOpFuture, DirectOpOutput, OpHandler, OpMode, SharedOpState};
use crate::runtime::OpOutcome;
use crate::state::{CoreState, PendingFuture, SettledValue};
use crate::value::{OpValue, PromiseId};
use rquickjs::function::Rest;
use rquickjs::{Ctx, Exception, Function, Object, Value, qjs};

pub(crate) struct OpHelpers<'js> {
    pub(crate) create_promise: Function<'js>,
    pub(crate) make_error: Function<'js>,
    pub(crate) big_int_to_string: Function<'js>,
    pub(crate) big_int_from_string: Function<'js>,
}

impl<'js> OpHelpers<'js> {
    fn load(ctx: &Ctx<'js>) -> rquickjs::Result<Self> {
        let helpers = engine_helpers(ctx)?;
        Ok(Self {
            create_promise: helpers.get("createPromise")?,
            make_error: helpers.get("makeError")?,
            big_int_to_string: helpers.get("bigIntToString")?,
            big_int_from_string: helpers.get("bigIntFromString")?,
        })
    }
}

struct OpTrampoline {
    handler: OpHandler,
    state: Rc<RefCell<CoreState>>,
    op_state: SharedOpState,
    bridge: Rc<RefCell<BridgeHelpers>>,
}

unsafe extern "C" fn op_trampoline_finalizer(_rt: *mut qjs::JSRuntime, val: qjs::JSValue) {
    // SAFETY: `val` is an `OpTrampolineData` object whose opaque pointer was created
    // via `Box::into_raw` in `make_direct_op_function` and is freed only here.
    let ptr = unsafe { qjs::JS_GetOpaque(val, qjs::JS_GetClassID(val)) }.cast::<OpTrampoline>();
    if !ptr.is_null() {
        // SAFETY: `ptr` is non-null and uniquely owned by `val`.
        drop(unsafe { Box::from_raw(ptr) });
    }
}

pub(crate) fn register_trampoline_class(ctx: &Ctx<'_>) -> rquickjs::Result<qjs::JSClassID> {
    // SAFETY: `ctx` is live and belongs to a single `JSRuntime`.
    let rt = unsafe { qjs::JS_GetRuntime(ctx.as_raw().as_ptr()) };
    let mut class_id: qjs::JSClassID = 0;
    // SAFETY: `rt` is live and `class_id` is initialized by `JS_NewClassID`.
    unsafe { qjs::JS_NewClassID(rt, &raw mut class_id) };
    let class_def = qjs::JSClassDef {
        class_name: c"OpTrampolineData".as_ptr(),
        finalizer: Some(op_trampoline_finalizer),
        gc_mark: None,
        call: None,
        exotic: std::ptr::null_mut(),
    };
    // SAFETY: `rt` is live, `class_id` was just allocated, and `class_def.class_name`
    // points to a static NUL-terminated string.
    let rc = unsafe { qjs::JS_NewClass(rt, class_id, &raw const class_def) };
    if rc < 0 {
        return Err(rquickjs::Error::Unknown);
    }
    Ok(class_id)
}

fn finish_direct_async(
    state: &RefCell<CoreState>,
    promise_id: PromiseId,
    mut future: DirectOpFuture,
    lazy: bool,
) {
    if !lazy {
        let mut cx = Context::from_waker(Waker::noop());
        if let Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            state
                .borrow_mut()
                .queue_settlement(promise_id, SettledValue::Direct(result));
            return;
        }
    }
    state
        .borrow_mut()
        .register_pending_op(promise_id, PendingFuture::Direct(future));
}

fn make_settled_direct_promise<'js>(
    ctx: &Ctx<'js>,
    output: Result<DirectOpOutput, JsError>,
) -> rquickjs::Result<Value<'js>> {
    let (is_reject, value) = match output {
        Ok(build) => match build(ctx) {
            Ok(value) => (false, value),
            Err(rquickjs::Error::Exception) => (true, ctx.catch()),
            Err(error) => return Err(error),
        },
        Err(error) => return make_rejected_promise(ctx, &error),
    };
    let mut arg_raw = value.as_raw();
    let mut resolving = [qjs::JS_UNDEFINED, qjs::JS_UNDEFINED];
    let ctx_ptr = ctx.as_raw().as_ptr();
    // SAFETY: `ctx_ptr` is live and `resolving` has space for two owned JSValues.
    let promise = unsafe { qjs::JS_NewPromiseCapability(ctx_ptr, resolving.as_mut_ptr()) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(promise) } {
        return Err(rquickjs::Error::Exception);
    }
    let settle_fn = resolving[usize::from(is_reject)];
    // SAFETY: `settle_fn` is the resolve (0) or reject (1) function returned by
    // `JS_NewPromiseCapability`; `value` keeps `arg_raw` alive across the call.
    let res = unsafe { qjs::JS_Call(ctx_ptr, settle_fn, qjs::JS_UNDEFINED, 1, &raw mut arg_raw) };
    // SAFETY: `resolving` entries are owned JSValues returned by `JS_NewPromiseCapability`.
    unsafe {
        qjs::JS_FreeValue(ctx_ptr, resolving[0]);
        qjs::JS_FreeValue(ctx_ptr, resolving[1]);
    }
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(res) } {
        // SAFETY: `promise` is owned by this function.
        unsafe { qjs::JS_FreeValue(ctx_ptr, promise) };
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `res` is owned and discarded; `promise` transfers ownership to `Value`.
    unsafe {
        qjs::JS_FreeValue(ctx_ptr, res);
        Ok(Value::from_raw(ctx.clone(), promise))
    }
}

fn direct_async_to_js<'js>(
    ctx: &Ctx<'js>,
    trampoline: &OpTrampoline,
    result: Result<DirectOpFuture, JsError>,
    lazy: bool,
) -> rquickjs::Result<Value<'js>> {
    let mut future = match result {
        Ok(future) => future,
        Err(error) => return make_rejected_promise(ctx, &error),
    };
    if !lazy {
        let mut cx = Context::from_waker(Waker::noop());
        if let Poll::Ready(settled) = future.as_mut().poll(&mut cx) {
            return make_settled_direct_promise(ctx, settled);
        }
    }
    let promise_id = {
        let mut state = trampoline.state.borrow_mut();
        let promise_id = state.allocate_promise(false);
        state.register_pending_op(promise_id, PendingFuture::Direct(future));
        promise_id
    };
    let create_promise = trampoline.bridge.borrow().create_promise(ctx)?;
    let value: Value<'js> = create_promise.call((promise_id.0,))?;
    trampoline
        .bridge
        .borrow()
        .pending_js_promises
        .borrow_mut()
        .insert(promise_id);
    Ok(value)
}

fn throw_direct_error(ctx: &Ctx<'_>, error: &JsError) -> qjs::JSValue {
    if !matches!(throw_js_error(ctx, error), rquickjs::Error::Exception) {
        let _ = Exception::throw_internal(ctx, &error.to_string());
    }
    qjs::JS_EXCEPTION
}

unsafe extern "C" fn direct_op_trampoline(
    ctx_ptr: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    arg_count: std::ffi::c_int,
    arg_values: *mut qjs::JSValue,
    _magic: std::ffi::c_int,
    func_data: *mut qjs::JSValue,
) -> qjs::JSValue {
    let Some(ctx_nn) = NonNull::new(ctx_ptr) else {
        return qjs::JS_EXCEPTION;
    };
    // SAFETY: QuickJS holds the runtime lock during C callbacks; `Ctx::from_raw`
    // duplicates the context refcount and drops it when `ctx` leaves scope.
    let ctx = unsafe { Ctx::from_raw(ctx_nn) };
    // SAFETY: `func_data[0]` is the `OpTrampolineData` object created by
    // `make_direct_op_function`; using `JS_GetClassID` avoids `magic` width truncation.
    let data_ptr = unsafe { qjs::JS_GetOpaque(*func_data, qjs::JS_GetClassID(*func_data)) }
        .cast::<OpTrampoline>();
    if data_ptr.is_null() {
        let _ = Exception::throw_internal(&ctx, "missing op trampoline state");
        return qjs::JS_EXCEPTION;
    }
    // SAFETY: `data_ptr` stays alive while QuickJS roots the callee function and its
    // `func_data` on the JS call stack; only shared access to immutable fields is taken.
    let trampoline = unsafe { &*data_ptr };
    let args = if arg_count <= 0 || arg_values.is_null() {
        &[]
    } else {
        // SAFETY: QuickJS provides `arg_count` live borrowed JSValues in `arg_values` for the call.
        unsafe { std::slice::from_raw_parts(arg_values, usize::try_from(arg_count).unwrap_or(0)) }
    };
    let _active = super::host::ActiveContextGuard::enter(&ctx);
    match trampoline.handler {
        OpHandler::DirectSync(call) => match call(&ctx, args) {
            Ok(raw) => raw,
            Err(error) => throw_direct_error(&ctx, &error),
        },
        OpHandler::DirectSyncWithSharedState(call) => {
            match call(&ctx, Rc::clone(&trampoline.op_state), args) {
                Ok(raw) => raw,
                Err(error) => throw_direct_error(&ctx, &error),
            }
        }
        OpHandler::DirectAsync(call, lazy) => {
            let outcome = call(&ctx, args);
            finish_direct_async_js(&ctx, trampoline, outcome, lazy)
        }
        OpHandler::DirectAsyncWithSharedState(call, lazy) => {
            let outcome = call(&ctx, Rc::clone(&trampoline.op_state), args);
            finish_direct_async_js(&ctx, trampoline, outcome, lazy)
        }
        OpHandler::Sync(_)
        | OpHandler::SyncWithState(_)
        | OpHandler::SyncWithSharedState(_)
        | OpHandler::Async(_, _)
        | OpHandler::AsyncWithState(_, _)
        | OpHandler::AsyncWithSharedState(_, _) => {
            let _ = Exception::throw_internal(&ctx, "non-direct op routed to direct trampoline");
            qjs::JS_EXCEPTION
        }
    }
}

fn finish_direct_async_js(
    ctx: &Ctx<'_>,
    trampoline: &OpTrampoline,
    outcome: Result<DirectOpFuture, JsError>,
    lazy: bool,
) -> qjs::JSValue {
    match direct_async_to_js(ctx, trampoline, outcome, lazy) {
        Ok(value) => value_into_raw(ctx, value),
        Err(rquickjs::Error::Exception) => qjs::JS_EXCEPTION,
        Err(error) => {
            let _ = Exception::throw_internal(ctx, &error.to_string());
            qjs::JS_EXCEPTION
        }
    }
}

fn make_direct_op_function<'js>(
    ctx: &Ctx<'js>,
    class_id: qjs::JSClassID,
    binding: &InstalledOp,
    bridge: &Rc<RefCell<BridgeHelpers>>,
) -> rquickjs::Result<Function<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let state = binding.dispatcher().core_state();
    let op_state = Rc::clone(&state.borrow().op_state);
    // SAFETY: `ctx_ptr` is live and `class_id` was registered on its runtime.
    let mut data_val = unsafe { qjs::JS_NewObjectClass(ctx_ptr, class_id) };
    // SAFETY: `JS_IsException` only inspects the tag of `data_val`.
    if unsafe { qjs::JS_IsException(data_val) } {
        return Err(rquickjs::Error::Exception);
    }
    let trampoline = Box::into_raw(Box::new(OpTrampoline {
        handler: binding.handler(),
        state,
        op_state,
        bridge: Rc::clone(bridge),
    }));
    // SAFETY: `data_val` is a newly created instance of `class_id`; transferring
    // `trampoline` ensures `op_trampoline_finalizer` frees it once on GC.
    if unsafe { qjs::JS_SetOpaque(data_val, trampoline.cast()) } < 0 {
        // SAFETY: `JS_SetOpaque` failed so `data_val` does not own `trampoline`.
        drop(unsafe { Box::from_raw(trampoline) });
        // SAFETY: `data_val` is owned here.
        unsafe { qjs::JS_FreeValue(ctx_ptr, data_val) };
        return Err(rquickjs::Error::Unknown);
    }
    // SAFETY: `ctx_ptr` is live; `JS_NewCFunctionData` duplicates `data_val` on success.
    let func_val = unsafe {
        qjs::JS_NewCFunctionData(
            ctx_ptr,
            Some(direct_op_trampoline),
            0,
            0,
            1,
            &raw mut data_val,
        )
    };
    // SAFETY: `JS_NewCFunctionData` duplicated `data_val` (or failed without taking it);
    // freeing our temporary drops `OpTrampoline` automatically on failure.
    unsafe { qjs::JS_FreeValue(ctx_ptr, data_val) };
    // SAFETY: `JS_IsException` only inspects the tag of `func_val`.
    if unsafe { qjs::JS_IsException(func_val) } {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `func_val` is an owned non-exception JSValue created in `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), func_val) };
    value.into_function().ok_or(rquickjs::Error::Unknown)
}

pub(crate) fn invoke_direct_host_in_ctx(
    ctx: &Ctx<'_>,
    state: &RefCell<CoreState>,
    handler: OpHandler,
    args: Vec<OpValue>,
) -> rquickjs::Result<OpOutcome> {
    let mut values = SmallVec::<[Value<'_>; 4]>::with_capacity(args.len());
    let mut raw_args = SmallVec::<[qjs::JSValue; 4]>::with_capacity(args.len());
    for arg in args {
        let value = op_value_to_js(ctx, arg)?;
        raw_args.push(value.as_raw());
        values.push(value);
    }
    let _active = super::host::ActiveContextGuard::enter(ctx);
    let outcome = match handler {
        OpHandler::DirectSync(call) => direct_sync_host_result(ctx, call(ctx, &raw_args)),
        OpHandler::DirectSyncWithSharedState(call) => {
            let op_state = Rc::clone(&state.borrow().op_state);
            direct_sync_host_result(ctx, call(ctx, op_state, &raw_args))
        }
        OpHandler::DirectAsync(call, lazy) => {
            direct_async_host_result(state, call(ctx, &raw_args), lazy)
        }
        OpHandler::DirectAsyncWithSharedState(call, lazy) => {
            let op_state = Rc::clone(&state.borrow().op_state);
            direct_async_host_result(state, call(ctx, op_state, &raw_args), lazy)
        }
        OpHandler::Sync(_)
        | OpHandler::SyncWithState(_)
        | OpHandler::SyncWithSharedState(_)
        | OpHandler::Async(_, _)
        | OpHandler::AsyncWithState(_, _)
        | OpHandler::AsyncWithSharedState(_, _) => {
            return Err(rquickjs::Error::Unknown);
        }
    };
    drop(values);
    Ok(outcome)
}

fn direct_sync_host_result(ctx: &Ctx<'_>, result: Result<qjs::JSValue, JsError>) -> OpOutcome {
    match result {
        Ok(raw) => {
            // SAFETY: direct sync handlers return an owned non-exception JSValue in `ctx`.
            let value = unsafe { Value::from_raw(ctx.clone(), raw) };
            let converted = js_value_to_op_value(value).unwrap_or_else(OpValue::error);
            OpOutcome::Value(converted)
        }
        Err(error) => OpOutcome::Value(OpValue::error(error)),
    }
}

fn direct_async_host_result(
    state: &RefCell<CoreState>,
    result: Result<DirectOpFuture, JsError>,
    lazy: bool,
) -> OpOutcome {
    let promise_id = state.borrow_mut().allocate_promise(true);
    match result {
        Ok(future) => finish_direct_async(state, promise_id, future, lazy),
        Err(error) => state
            .borrow_mut()
            .queue_settlement(promise_id, SettledValue::Value(OpValue::error(error))),
    }
    OpOutcome::Promise(promise_id)
}

pub(crate) fn prepare_op_functions<'js>(
    ctx: &Ctx<'js>,
    class_id: qjs::JSClassID,
    bindings: &[InstalledOp],
    bridge: &Rc<RefCell<BridgeHelpers>>,
) -> rquickjs::Result<Vec<(&'static str, Function<'js>)>> {
    if bindings.is_empty() {
        return Ok(Vec::new());
    }
    let mut helpers: Option<Rc<OpHelpers<'js>>> = None;
    let mut prepared = Vec::with_capacity(bindings.len());
    for op in bindings {
        let function = match op.handler() {
            OpHandler::DirectSync(_)
            | OpHandler::DirectSyncWithSharedState(_)
            | OpHandler::DirectAsync(_, _)
            | OpHandler::DirectAsyncWithSharedState(_, _) => {
                make_direct_op_function(ctx, class_id, op, bridge)?
            }
            _ => {
                let helpers = if let Some(helpers) = &helpers {
                    Rc::clone(helpers)
                } else {
                    let loaded = Rc::new(OpHelpers::load(ctx)?);
                    helpers = Some(Rc::clone(&loaded));
                    loaded
                };
                make_legacy_op_function(ctx, op, helpers, bridge)?
            }
        };
        prepared.push((op.name(), function));
    }
    Ok(prepared)
}

fn make_legacy_op_function<'js>(
    ctx: &Ctx<'js>,
    op: &InstalledOp,
    helpers: Rc<OpHelpers<'js>>,
    bridge: &Rc<RefCell<BridgeHelpers>>,
) -> rquickjs::Result<Function<'js>> {
    let binding = op.clone();
    let mutable_buffer_mask = binding.mutable_buffer_mask();
    if binding.mode() == OpMode::Sync {
        Function::new(
            ctx.clone(),
            move |call_ctx: Ctx<'js>, raw_args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
                let (args, mutable_views) =
                    convert_args_small(raw_args.0, mutable_buffer_mask, &helpers)
                        .map_err(|error| argument_error_to_js(&call_ctx, error))?;
                let _active = super::host::ActiveContextGuard::enter(&call_ctx);
                let outcome = binding.invoke_sync(&args);
                write_mutable_views(&call_ctx, mutable_views, &helpers)?;
                match outcome {
                    Ok(OpValue::Error(error)) => {
                        throw_op_error(&call_ctx, &error, &helpers.make_error)
                    }
                    Ok(value) => {
                        op_value_to_js_with(&call_ctx, value, ToJsHelpers::Op(helpers.as_ref()))
                    }
                    Err(error) => throw_op_error(
                        &call_ctx,
                        &JsError::generic(error.to_string()),
                        &helpers.make_error,
                    ),
                }
            },
        )
    } else {
        let bridge = Rc::clone(bridge);
        Function::new(
            ctx.clone(),
            move |call_ctx: Ctx<'js>, raw_args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
                let (args, mutable_views) =
                    convert_args_vec(raw_args.0, mutable_buffer_mask, &helpers)
                        .map_err(|error| argument_error_to_js(&call_ctx, error))?;
                let _active = super::host::ActiveContextGuard::enter(&call_ctx);
                let outcome = binding.invoke(args);
                write_mutable_views(&call_ctx, mutable_views, &helpers)?;
                match outcome {
                    Ok(OpOutcome::Value(OpValue::Error(error))) => {
                        throw_op_error(&call_ctx, &error, &helpers.make_error)
                    }
                    Ok(OpOutcome::Value(value)) => {
                        op_value_to_js_with(&call_ctx, value, ToJsHelpers::Op(helpers.as_ref()))
                    }
                    Ok(OpOutcome::Promise(promise)) => {
                        let value: Value<'js> = helpers.create_promise.call((promise.0,))?;
                        bridge
                            .borrow()
                            .pending_js_promises
                            .borrow_mut()
                            .insert(promise);
                        Ok(value)
                    }
                    Err(error) => throw_op_error(
                        &call_ctx,
                        &JsError::generic(error.to_string()),
                        &helpers.make_error,
                    ),
                }
            },
        )
    }
}

pub(crate) fn commit_op_functions<'js>(
    ctx: &Ctx<'js>,
    prepared: Vec<(&'static str, Function<'js>)>,
) -> rquickjs::Result<()> {
    if prepared.is_empty() {
        return Ok(());
    }
    let runtime: Object<'js> = ctx.globals().get("__thinpack")?;
    let ops: Object<'js> = runtime.get("ops")?;

    let mut previous = Vec::with_capacity(prepared.len());
    for (name, _) in &prepared {
        let existed = ops.contains_key(*name)?;
        let value = existed
            .then(|| ops.get::<_, Value<'js>>(*name))
            .transpose()?;
        previous.push((*name, existed, value));
    }

    for (applied, (name, function)) in prepared.into_iter().enumerate() {
        if let Err(error) = ops.set(name, function) {
            for (name, existed, value) in previous.into_iter().take(applied).rev() {
                let _ = if existed {
                    ops.set(name, value.expect("captured existing property"))
                } else {
                    ops.remove(name)
                };
            }
            return Err(error);
        }
    }
    Ok(())
}

type PromiseControl = fn(&OpDispatcher, PromiseId) -> bool;

fn promise_control<'js>(
    ctx: &Ctx<'js>,
    dispatcher: &Rc<RefCell<Option<OpDispatcher>>>,
    control: PromiseControl,
) -> rquickjs::Result<Function<'js>> {
    let dispatcher = Rc::clone(dispatcher);
    Function::new(ctx.clone(), move |promise_id: f64| -> bool {
        let Some(dispatcher) = dispatcher.borrow().clone() else {
            return false;
        };
        js_u32_from_f64(promise_id).is_some_and(|id| control(&dispatcher, PromiseId(id)))
    })
}

pub(crate) fn install_promise_bridge(
    ctx: &Ctx<'_>,
    dispatcher: &Rc<RefCell<Option<OpDispatcher>>>,
) -> rquickjs::Result<()> {
    let helpers = engine_helpers(ctx)?;
    let controls: [(&str, PromiseControl); 3] = [
        ("cancelPromise", OpDispatcher::cancel_promise),
        ("refPromise", OpDispatcher::ref_promise),
        ("unrefPromise", OpDispatcher::unref_promise),
    ];
    for (name, control) in controls {
        helpers.set(name, promise_control(ctx, dispatcher, control)?)?;
    }
    Ok(())
}

pub(crate) fn resolve_promise_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    promise: PromiseId,
    value: OpValue,
) -> rquickjs::Result<()> {
    if let OpValue::Error(error) = value {
        return reject_promise_in_ctx(ctx, bridge, promise, &error);
    }
    // Host-invoked ops have core promise ids but no JS promise stub; skip
    // converting the value to JS when no JS promise awaits settlement.
    if !bridge
        .borrow()
        .pending_js_promises
        .borrow_mut()
        .remove(&promise)
    {
        return Ok(());
    }
    let resolve = bridge.borrow().resolve_promise(ctx)?;
    let js_value = op_value_to_js_with(ctx, value, ToJsHelpers::Bridge(bridge))?;
    let _: bool = resolve.call((promise.0, js_value))?;
    Ok(())
}

pub(crate) fn resolve_direct_promise_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    promise: PromiseId,
    output: Result<DirectOpOutput, JsError>,
) -> rquickjs::Result<()> {
    // Host-invoked or canceled promises have no JS stub; skip invoking the
    // output closure when no JS promise awaits settlement.
    if !bridge
        .borrow()
        .pending_js_promises
        .borrow_mut()
        .remove(&promise)
    {
        return Ok(());
    }
    let build = match output {
        Ok(build) => build,
        Err(error) => return send_rejection(ctx, bridge, promise, &error),
    };
    let js_value = match build(ctx) {
        Ok(value) => value,
        Err(rquickjs::Error::Exception) => {
            let details = exception_details(&ctx.catch());
            return send_rejection(ctx, bridge, promise, &details);
        }
        Err(error) => return Err(error),
    };
    let resolve = bridge.borrow().resolve_promise(ctx)?;
    let _: bool = resolve.call((promise.0, js_value))?;
    Ok(())
}

pub(crate) fn resolve_direct_host_output_in_ctx(
    ctx: &Ctx<'_>,
    output: Result<DirectOpOutput, JsError>,
) -> Result<OpValue, JsError> {
    let build = output?;
    match build(ctx) {
        Ok(value) => js_value_to_op_value(value),
        Err(rquickjs::Error::Exception) => Err(exception_details(&ctx.catch())),
        Err(error) => Err(JsError::generic(error.to_string())),
    }
}

pub(crate) fn reject_promise_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    promise: PromiseId,
    error: &JsError,
) -> rquickjs::Result<()> {
    if !bridge
        .borrow()
        .pending_js_promises
        .borrow_mut()
        .remove(&promise)
    {
        return Ok(());
    }
    send_rejection(ctx, bridge, promise, error)
}

fn send_rejection(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    promise: PromiseId,
    error: &JsError,
) -> rquickjs::Result<()> {
    let reject = bridge.borrow().reject_promise(ctx)?;
    let _: bool = reject.call((
        promise.0,
        error.name.as_str(),
        error.message.as_str(),
        error_property_arguments(error),
    ))?;
    Ok(())
}
