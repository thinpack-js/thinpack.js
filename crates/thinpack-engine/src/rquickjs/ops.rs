use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void};
use std::ptr::NonNull;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use smallvec::SmallVec;

use super::BridgeHelpers;
#[cfg(test)]
use super::convert::{
    ToJsHelpers, argument_error_to_js, convert_args_small, convert_args_vec, op_value_to_js_with,
    throw_op_error,
};
use super::convert::{
    engine_helpers, js_value_to_op_value, make_js_error_with, make_rejected_promise,
    op_value_to_js, throw_js_error, value_into_raw,
};
use super::error::exception_details;
use super::timers::js_u32_from_f64;
use crate::dispatch::{InstalledOp, OpDispatcher};
use crate::error::JsError;
#[cfg(test)]
use crate::extension::OpMode;
use crate::extension::{
    DirectAsyncHandler, DirectAsyncSharedStateHandler, DirectOpFuture, DirectOpOutput,
    DirectSyncHandler, DirectSyncSharedStateHandler, OpHandler, SharedOpState,
};
use crate::runtime::OpOutcome;
use crate::state::{CoreState, PendingFuture, SettledValue};
use crate::value::{OpValue, PromiseId};
#[cfg(test)]
use rquickjs::function::Rest;
use rquickjs::{Ctx, Exception, Function, Object, Value, qjs};

#[cfg(test)]
pub(crate) struct OpHelpers<'js> {
    pub(crate) make_error: Function<'js>,
    pub(crate) big_int_to_string: Function<'js>,
    pub(crate) big_int_from_string: Function<'js>,
}

#[cfg(test)]
impl<'js> OpHelpers<'js> {
    fn load(ctx: &Ctx<'js>) -> rquickjs::Result<Self> {
        let helpers = engine_helpers(ctx)?;
        Ok(Self {
            make_error: helpers.get("makeError")?,
            big_int_to_string: helpers.get("bigIntToString")?,
            big_int_from_string: helpers.get("bigIntFromString")?,
        })
    }
}

pub(crate) struct PendingJsPromise {
    resolve: qjs::JSValue,
    reject: qjs::JSValue,
}

impl PendingJsPromise {
    pub(crate) unsafe fn free_rt(self, rt: *mut qjs::JSRuntime) {
        // SAFETY: caller guarantees `rt` is live and `self` owns both values.
        unsafe {
            qjs::JS_FreeValueRT(rt, self.resolve);
            qjs::JS_FreeValueRT(rt, self.reject);
        }
    }
}

struct OwnedPending {
    ctx_ptr: *mut qjs::JSContext,
    resolve: qjs::JSValue,
    reject: qjs::JSValue,
}

impl OwnedPending {
    #[expect(
        clippy::needless_pass_by_value,
        reason = "moves ownership of raw QuickJS resolve/reject handles into OwnedPending"
    )]
    const fn new(ctx_ptr: *mut qjs::JSContext, entry: PendingJsPromise) -> Self {
        Self {
            ctx_ptr,
            resolve: entry.resolve,
            reject: entry.reject,
        }
    }

    fn settle(self, is_reject: bool, mut arg_raw: qjs::JSValue) -> rquickjs::Result<()> {
        let ctx_ptr = self.ctx_ptr;
        let settle_fn = if is_reject { self.reject } else { self.resolve };
        // SAFETY: `settle_fn` is the resolve or reject function returned by
        // `JS_NewPromiseCapability`; the caller keeps `arg_raw` live across the call.
        let res =
            unsafe { qjs::JS_Call(ctx_ptr, settle_fn, qjs::JS_UNDEFINED, 1, &raw mut arg_raw) };
        drop(self);
        // SAFETY: `JS_IsException` only inspects the value tag.
        if unsafe { qjs::JS_IsException(res) } {
            return Err(rquickjs::Error::Exception);
        }
        // SAFETY: `res` is an owned JSValue returned by `JS_Call` and discarded.
        unsafe { qjs::JS_FreeValue(ctx_ptr, res) };
        Ok(())
    }
}

impl Drop for OwnedPending {
    fn drop(&mut self) {
        // SAFETY: `self.ctx_ptr` stays live for the scope of `OwnedPending` and
        // both resolving function references are uniquely owned here.
        unsafe {
            qjs::JS_FreeValue(self.ctx_ptr, self.resolve);
            qjs::JS_FreeValue(self.ctx_ptr, self.reject);
        }
    }
}

struct DirectSyncSharedData {
    call: DirectSyncSharedStateHandler,
    op_state: SharedOpState,
}

struct DirectAsyncData {
    call: DirectAsyncHandler,
    state: Rc<RefCell<CoreState>>,
    bridge: Rc<RefCell<BridgeHelpers>>,
}

struct DirectAsyncSharedData {
    call: DirectAsyncSharedStateHandler,
    state: Rc<RefCell<CoreState>>,
    op_state: SharedOpState,
    bridge: Rc<RefCell<BridgeHelpers>>,
}

unsafe extern "C" fn drop_boxed<T>(opaque: *mut c_void) {
    if !opaque.is_null() {
        // SAFETY: `opaque` was created via `Box::into_raw` for `T` in
        // `new_c_closure_boxed` and is finalized once by QuickJS GC.
        drop(unsafe { Box::from_raw(opaque.cast::<T>()) });
    }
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

fn create_pending_js_promise<'js>(
    ctx: &Ctx<'js>,
    bridge: &RefCell<BridgeHelpers>,
    promise_id: PromiseId,
) -> rquickjs::Result<Value<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut resolving = [qjs::JS_UNDEFINED, qjs::JS_UNDEFINED];
    // SAFETY: `ctx_ptr` is live and `resolving` has space for two owned JSValues.
    let promise = unsafe { qjs::JS_NewPromiseCapability(ctx_ptr, resolving.as_mut_ptr()) };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(promise) } {
        return Err(rquickjs::Error::Exception);
    }
    let promise_id_atom = bridge.borrow().promise_id_atom();
    let id_val = qjs::JS_NewFloat64(f64::from(promise_id.0));
    // SAFETY: `promise` is a live object in `ctx`, `promise_id_atom` is owned by
    // `BridgeHelpers` for the runtime lifetime, and `JS_DefinePropertyValue`
    // consumes `id_val`. Flags `0` match `hiddenDescriptor` (non-writable,
    // non-enumerable, non-configurable).
    if unsafe { qjs::JS_DefinePropertyValue(ctx_ptr, promise, promise_id_atom, id_val, 0) } < 0 {
        // SAFETY: `promise` and both `resolving` entries are uniquely owned here.
        unsafe {
            qjs::JS_FreeValue(ctx_ptr, resolving[0]);
            qjs::JS_FreeValue(ctx_ptr, resolving[1]);
            qjs::JS_FreeValue(ctx_ptr, promise);
        }
        return Err(rquickjs::Error::Exception);
    }
    let replaced = bridge.borrow().pending_js_promises.borrow_mut().insert(
        promise_id,
        PendingJsPromise {
            resolve: resolving[0],
            reject: resolving[1],
        },
    );
    if let Some(previous) = replaced {
        drop(OwnedPending::new(ctx_ptr, previous));
    }
    // SAFETY: `promise` is an owned non-exception JSValue created in `ctx`.
    Ok(unsafe { Value::from_raw(ctx.clone(), promise) })
}

fn direct_async_to_js<'js>(
    ctx: &Ctx<'js>,
    state: &RefCell<CoreState>,
    bridge: &RefCell<BridgeHelpers>,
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
        let mut core = state.borrow_mut();
        let promise_id = core.allocate_promise(false);
        core.register_pending_op(promise_id, PendingFuture::Direct(future));
        promise_id
    };
    create_pending_js_promise(ctx, bridge, promise_id)
}

fn throw_direct_error(ctx: &Ctx<'_>, error: &JsError) -> qjs::JSValue {
    if !matches!(throw_js_error(ctx, error), rquickjs::Error::Exception) {
        let _ = Exception::throw_internal(ctx, &error.to_string());
    }
    qjs::JS_EXCEPTION
}

unsafe fn call_args<'a>(arg_count: c_int, arg_values: *mut qjs::JSValue) -> &'a [qjs::JSValue] {
    if arg_count <= 0 || arg_values.is_null() {
        &[]
    } else {
        // SAFETY: QuickJS provides `arg_count` live borrowed JSValues in `arg_values`.
        unsafe { std::slice::from_raw_parts(arg_values, usize::try_from(arg_count).unwrap_or(0)) }
    }
}

unsafe extern "C" fn direct_sync_trampoline(
    ctx_ptr: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
    _magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    let Some(ctx_nn) = NonNull::new(ctx_ptr) else {
        return qjs::JS_EXCEPTION;
    };
    // SAFETY: QuickJS holds the runtime lock during C callbacks; `Ctx::from_raw`
    // duplicates the context refcount and drops it when `ctx` leaves scope.
    let ctx = unsafe { Ctx::from_raw(ctx_nn) };
    if opaque.is_null() {
        let _ = Exception::throw_internal(&ctx, "missing op trampoline state");
        return qjs::JS_EXCEPTION;
    }
    // SAFETY: `opaque` was cast from a non-null `DirectSyncHandler` function
    // pointer in `make_direct_sync_function`.
    let call: DirectSyncHandler =
        unsafe { std::mem::transmute::<*mut c_void, DirectSyncHandler>(opaque) };
    // SAFETY: `arg_values` is valid for `arg_count` elements during this call.
    let args = unsafe { call_args(arg_count, arg_values) };
    let _active = super::host::ActiveContextGuard::enter(&ctx);
    match call(&ctx, args) {
        Ok(raw) => raw,
        Err(error) => throw_direct_error(&ctx, &error),
    }
}

unsafe extern "C" fn direct_sync_shared_trampoline(
    ctx_ptr: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
    _magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    let Some(ctx_nn) = NonNull::new(ctx_ptr) else {
        return qjs::JS_EXCEPTION;
    };
    // SAFETY: QuickJS holds the runtime lock during C callbacks.
    let ctx = unsafe { Ctx::from_raw(ctx_nn) };
    if opaque.is_null() {
        let _ = Exception::throw_internal(&ctx, "missing op trampoline state");
        return qjs::JS_EXCEPTION;
    }
    // SAFETY: `opaque` points to a `DirectSyncSharedData` owned by the closure.
    let data = unsafe { &*opaque.cast::<DirectSyncSharedData>() };
    // SAFETY: `arg_values` is valid for `arg_count` elements during this call.
    let args = unsafe { call_args(arg_count, arg_values) };
    let _active = super::host::ActiveContextGuard::enter(&ctx);
    match (data.call)(&ctx, Rc::clone(&data.op_state), args) {
        Ok(raw) => raw,
        Err(error) => throw_direct_error(&ctx, &error),
    }
}

unsafe extern "C" fn direct_async_trampoline(
    ctx_ptr: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
    magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    let Some(ctx_nn) = NonNull::new(ctx_ptr) else {
        return qjs::JS_EXCEPTION;
    };
    // SAFETY: QuickJS holds the runtime lock during C callbacks.
    let ctx = unsafe { Ctx::from_raw(ctx_nn) };
    if opaque.is_null() {
        let _ = Exception::throw_internal(&ctx, "missing op trampoline state");
        return qjs::JS_EXCEPTION;
    }
    // SAFETY: `opaque` points to a `DirectAsyncData` owned by the closure.
    let data = unsafe { &*opaque.cast::<DirectAsyncData>() };
    // SAFETY: `arg_values` is valid for `arg_count` elements during this call.
    let args = unsafe { call_args(arg_count, arg_values) };
    let _active = super::host::ActiveContextGuard::enter(&ctx);
    let outcome = (data.call)(&ctx, args);
    finish_direct_async_js(&ctx, &data.state, &data.bridge, outcome, magic != 0)
}

unsafe extern "C" fn direct_async_shared_trampoline(
    ctx_ptr: *mut qjs::JSContext,
    _this_val: qjs::JSValue,
    arg_count: c_int,
    arg_values: *mut qjs::JSValue,
    magic: c_int,
    opaque: *mut c_void,
) -> qjs::JSValue {
    let Some(ctx_nn) = NonNull::new(ctx_ptr) else {
        return qjs::JS_EXCEPTION;
    };
    // SAFETY: QuickJS holds the runtime lock during C callbacks.
    let ctx = unsafe { Ctx::from_raw(ctx_nn) };
    if opaque.is_null() {
        let _ = Exception::throw_internal(&ctx, "missing op trampoline state");
        return qjs::JS_EXCEPTION;
    }
    // SAFETY: `opaque` points to a `DirectAsyncSharedData` owned by the closure.
    let data = unsafe { &*opaque.cast::<DirectAsyncSharedData>() };
    // SAFETY: `arg_values` is valid for `arg_count` elements during this call.
    let args = unsafe { call_args(arg_count, arg_values) };
    let _active = super::host::ActiveContextGuard::enter(&ctx);
    let outcome = (data.call)(&ctx, Rc::clone(&data.op_state), args);
    finish_direct_async_js(&ctx, &data.state, &data.bridge, outcome, magic != 0)
}

fn finish_direct_async_js(
    ctx: &Ctx<'_>,
    state: &RefCell<CoreState>,
    bridge: &RefCell<BridgeHelpers>,
    outcome: Result<DirectOpFuture, JsError>,
    lazy: bool,
) -> qjs::JSValue {
    match direct_async_to_js(ctx, state, bridge, outcome, lazy) {
        Ok(value) => value_into_raw(ctx, value),
        Err(rquickjs::Error::Exception) => qjs::JS_EXCEPTION,
        Err(error) => {
            let _ = Exception::throw_internal(ctx, &error.to_string());
            qjs::JS_EXCEPTION
        }
    }
}

fn new_c_closure_boxed<'js, T>(
    ctx: &Ctx<'js>,
    func: qjs::JSCClosure,
    magic: c_int,
    data: T,
) -> rquickjs::Result<Function<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let opaque = Box::into_raw(Box::new(data)).cast::<c_void>();
    // SAFETY: `JS_NewCClosure` MUST keep `name` empty (`c""`); QuickJS-NG skips
    // `JS_NewAtom` when `*name == '\0'`, so the only `JS_EXCEPTION` exits occur
    // before `JS_SetOpaqueInternal`, preventing a double-free with `drop_boxed`.
    let func_val = unsafe {
        qjs::JS_NewCClosure(
            ctx_ptr,
            func,
            c"".as_ptr(),
            Some(drop_boxed::<T>),
            0,
            magic,
            opaque,
        )
    };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(func_val) } {
        // SAFETY: `JS_NewCClosure` failed before storing `opaque` with the finalizer.
        drop(unsafe { Box::from_raw(opaque.cast::<T>()) });
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `func_val` is an owned non-exception JSValue created in `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), func_val) };
    value.into_function().ok_or(rquickjs::Error::Unknown)
}

fn make_direct_sync_function<'js>(
    ctx: &Ctx<'js>,
    call: DirectSyncHandler,
) -> rquickjs::Result<Function<'js>> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let opaque = call as *mut c_void;
    // SAFETY: `ctx_ptr` is live and `call` is a thin `'static` function pointer
    // requiring no heap allocation or finalizer.
    let func_val = unsafe {
        qjs::JS_NewCClosure(
            ctx_ptr,
            Some(direct_sync_trampoline),
            c"".as_ptr(),
            None,
            0,
            0,
            opaque,
        )
    };
    // SAFETY: `JS_IsException` only inspects the value tag.
    if unsafe { qjs::JS_IsException(func_val) } {
        return Err(rquickjs::Error::Exception);
    }
    // SAFETY: `func_val` is an owned non-exception JSValue created in `ctx`.
    let value = unsafe { Value::from_raw(ctx.clone(), func_val) };
    value.into_function().ok_or(rquickjs::Error::Unknown)
}

fn make_direct_op_function<'js>(
    ctx: &Ctx<'js>,
    binding: &InstalledOp,
    bridge: &Rc<RefCell<BridgeHelpers>>,
) -> rquickjs::Result<Function<'js>> {
    match binding.handler() {
        OpHandler::DirectSync(call) => make_direct_sync_function(ctx, call),
        OpHandler::DirectSyncWithSharedState(call) => {
            let state = binding.dispatcher().core_state();
            let op_state = Rc::clone(&state.borrow().op_state);
            new_c_closure_boxed(
                ctx,
                Some(direct_sync_shared_trampoline),
                0,
                DirectSyncSharedData { call, op_state },
            )
        }
        OpHandler::DirectAsync(call, lazy) => {
            let state = binding.dispatcher().core_state();
            new_c_closure_boxed(
                ctx,
                Some(direct_async_trampoline),
                c_int::from(lazy),
                DirectAsyncData {
                    call,
                    state,
                    bridge: Rc::clone(bridge),
                },
            )
        }
        OpHandler::DirectAsyncWithSharedState(call, lazy) => {
            let state = binding.dispatcher().core_state();
            let op_state = Rc::clone(&state.borrow().op_state);
            new_c_closure_boxed(
                ctx,
                Some(direct_async_shared_trampoline),
                c_int::from(lazy),
                DirectAsyncSharedData {
                    call,
                    state,
                    op_state,
                    bridge: Rc::clone(bridge),
                },
            )
        }
        #[cfg(test)]
        OpHandler::Sync(_)
        | OpHandler::SyncWithState(_)
        | OpHandler::SyncWithSharedState(_)
        | OpHandler::Async(_, _)
        | OpHandler::AsyncWithState(_, _)
        | OpHandler::AsyncWithSharedState(_, _) => Err(rquickjs::Error::Unknown),
    }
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
        #[cfg(test)]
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
            .queue_settlement(promise_id, SettledValue::Direct(Err(error))),
    }
    OpOutcome::Promise(promise_id)
}

pub(crate) fn prepare_op_functions<'js>(
    ctx: &Ctx<'js>,
    bindings: &[InstalledOp],
    bridge: &Rc<RefCell<BridgeHelpers>>,
) -> rquickjs::Result<Vec<(&'static str, Function<'js>)>> {
    if bindings.is_empty() {
        return Ok(Vec::new());
    }
    #[cfg(test)]
    let mut helpers: Option<Rc<OpHelpers<'js>>> = None;
    let mut prepared = Vec::with_capacity(bindings.len());
    for op in bindings {
        #[cfg(test)]
        let function = match op.handler() {
            OpHandler::DirectSync(_)
            | OpHandler::DirectSyncWithSharedState(_)
            | OpHandler::DirectAsync(_, _)
            | OpHandler::DirectAsyncWithSharedState(_, _) => {
                make_direct_op_function(ctx, op, bridge)?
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
        #[cfg(not(test))]
        let function = match op.handler() {
            OpHandler::DirectSync(_)
            | OpHandler::DirectSyncWithSharedState(_)
            | OpHandler::DirectAsync(_, _)
            | OpHandler::DirectAsyncWithSharedState(_, _) => {
                make_direct_op_function(ctx, op, bridge)?
            }
        };
        prepared.push((op.name(), function));
    }
    Ok(prepared)
}

#[cfg(test)]
fn make_legacy_op_function<'js>(
    ctx: &Ctx<'js>,
    op: &InstalledOp,
    helpers: Rc<OpHelpers<'js>>,
    bridge: &Rc<RefCell<BridgeHelpers>>,
) -> rquickjs::Result<Function<'js>> {
    let binding = op.clone();
    if binding.mode() == OpMode::Sync {
        Function::new(
            ctx.clone(),
            move |call_ctx: Ctx<'js>, raw_args: Rest<Value<'js>>| -> rquickjs::Result<Value<'js>> {
                let args = convert_args_small(raw_args.0, &helpers)
                    .map_err(|error| argument_error_to_js(&call_ctx, error))?;
                let _active = super::host::ActiveContextGuard::enter(&call_ctx);
                let outcome = binding.invoke_sync(&args);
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
                let args = convert_args_vec(raw_args.0, &helpers)
                    .map_err(|error| argument_error_to_js(&call_ctx, error))?;
                let _active = super::host::ActiveContextGuard::enter(&call_ctx);
                let outcome = binding.invoke(args);
                match outcome {
                    Ok(OpOutcome::Value(OpValue::Error(error))) => {
                        throw_op_error(&call_ctx, &error, &helpers.make_error)
                    }
                    Ok(OpOutcome::Value(value)) => {
                        op_value_to_js_with(&call_ctx, value, ToJsHelpers::Op(helpers.as_ref()))
                    }
                    Ok(OpOutcome::Promise(promise)) => {
                        create_pending_js_promise(&call_ctx, &bridge, promise)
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

struct AtomRollbackGuard {
    ctx_ptr: *mut qjs::JSContext,
    atoms: Vec<qjs::JSAtom>,
}

impl Drop for AtomRollbackGuard {
    fn drop(&mut self) {
        for atom in self.atoms.drain(..) {
            // SAFETY: each atom was returned by `JS_NewAtomLen` on `self.ctx_ptr`.
            unsafe { qjs::JS_FreeAtom(self.ctx_ptr, atom) };
        }
    }
}

struct SnapshotGuard {
    ctx_ptr: *mut qjs::JSContext,
    entries: Vec<(qjs::JSAtom, Option<qjs::JSValue>)>,
}

impl Drop for SnapshotGuard {
    fn drop(&mut self) {
        for (atom, value) in self.entries.drain(..) {
            if let Some(val) = value {
                // SAFETY: `val` is an owned JSValue returned by `JS_GetProperty`.
                unsafe { qjs::JS_FreeValue(self.ctx_ptr, val) };
            }
            // SAFETY: `atom` was returned by `JS_NewAtomLen` on `self.ctx_ptr`.
            unsafe { qjs::JS_FreeAtom(self.ctx_ptr, atom) };
        }
    }
}

fn intern_op_atom(ctx_ptr: *mut qjs::JSContext, name: &str) -> rquickjs::Result<qjs::JSAtom> {
    let len = qjs::size_t::try_from(name.len()).expect("op name length fits QuickJS size_t");
    // SAFETY: `ctx_ptr` is live and `name` stays valid for `JS_NewAtomLen`.
    let atom = unsafe { qjs::JS_NewAtomLen(ctx_ptr, name.as_ptr().cast::<c_char>(), len) };
    if atom == qjs::JS_ATOM_NULL {
        return Err(rquickjs::Error::Exception);
    }
    Ok(atom)
}

fn ops_is_empty(ctx_ptr: *mut qjs::JSContext, ops_raw: qjs::JSValue) -> rquickjs::Result<bool> {
    let flags = c_int::try_from(qjs::JS_GPN_STRING_MASK | qjs::JS_GPN_SYMBOL_MASK)
        .expect("JS_GPN flags fit in c_int");
    let mut tab: *mut qjs::JSPropertyEnum = std::ptr::null_mut();
    let mut len: u32 = 0;
    // SAFETY: `ctx_ptr` and `ops_raw` are live; `JS_GetOwnPropertyNames` initializes
    // `tab` and `len` on success.
    if unsafe { qjs::JS_GetOwnPropertyNames(ctx_ptr, &raw mut tab, &raw mut len, ops_raw, flags) }
        < 0
    {
        return Err(rquickjs::Error::Exception);
    }
    if !tab.is_null() {
        // SAFETY: `tab` and `len` were returned by `JS_GetOwnPropertyNames` on `ctx_ptr`.
        unsafe { qjs::JS_FreePropertyEnum(ctx_ptr, tab, len) };
    }
    Ok(len == 0)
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
    let ctx_ptr = ctx.as_raw().as_ptr();
    let ops_raw = ops.as_raw();

    if ops_is_empty(ctx_ptr, ops_raw)? {
        let mut applied = AtomRollbackGuard {
            ctx_ptr,
            atoms: Vec::with_capacity(prepared.len()),
        };
        for (name, function) in prepared {
            let Ok(atom) = intern_op_atom(ctx_ptr, name) else {
                for prev_atom in applied.atoms.iter().rev() {
                    // SAFETY: `ops_raw` and `prev_atom` are live; best-effort rollback.
                    let _ = unsafe { qjs::JS_DeleteProperty(ctx_ptr, ops_raw, *prev_atom, 0) };
                }
                return Err(rquickjs::Error::Exception);
            };
            let raw = value_into_raw(ctx, function.into_value());
            // SAFETY: `ops_raw` is live, `atom` is borrowed, and `JS_SetProperty`
            // consumes `raw` on both success and failure.
            if unsafe { qjs::JS_SetProperty(ctx_ptr, ops_raw, atom, raw) } < 0 {
                // SAFETY: `atom` is owned here and not yet pushed into `applied`.
                unsafe { qjs::JS_FreeAtom(ctx_ptr, atom) };
                for prev_atom in applied.atoms.iter().rev() {
                    // SAFETY: `ops_raw` and `prev_atom` are live; best-effort rollback.
                    let _ = unsafe { qjs::JS_DeleteProperty(ctx_ptr, ops_raw, *prev_atom, 0) };
                }
                return Err(rquickjs::Error::Exception);
            }
            applied.atoms.push(atom);
        }
        return Ok(());
    }

    let mut snapshot = SnapshotGuard {
        ctx_ptr,
        entries: Vec::with_capacity(prepared.len()),
    };
    for (name, _) in &prepared {
        let atom = intern_op_atom(ctx_ptr, name)?;
        // SAFETY: `ctx_ptr`, `ops_raw`, and `atom` are live.
        let exists = unsafe { qjs::JS_HasProperty(ctx_ptr, ops_raw, atom) };
        if exists < 0 {
            // SAFETY: `atom` is owned here and not yet pushed to `snapshot`.
            unsafe { qjs::JS_FreeAtom(ctx_ptr, atom) };
            return Err(rquickjs::Error::Exception);
        }
        let previous = if exists > 0 {
            // SAFETY: `ctx_ptr`, `ops_raw`, and `atom` are live; `JS_GetProperty`
            // returns an owned JSValue or `JS_EXCEPTION`.
            let value = unsafe { qjs::JS_GetProperty(ctx_ptr, ops_raw, atom) };
            // SAFETY: `JS_IsException` only inspects the value tag.
            if unsafe { qjs::JS_IsException(value) } {
                // SAFETY: `atom` is owned here and not yet pushed to `snapshot`.
                unsafe { qjs::JS_FreeAtom(ctx_ptr, atom) };
                return Err(rquickjs::Error::Exception);
            }
            Some(value)
        } else {
            None
        };
        snapshot.entries.push((atom, previous));
    }

    for (applied, ((_, function), &(atom, _))) in
        prepared.into_iter().zip(&snapshot.entries).enumerate()
    {
        let raw = value_into_raw(ctx, function.into_value());
        // SAFETY: `ops_raw` is live, `atom` is owned by `snapshot`, and
        // `JS_SetProperty` consumes `raw` on both success and failure.
        if unsafe { qjs::JS_SetProperty(ctx_ptr, ops_raw, atom, raw) } < 0 {
            for &(prev_atom, prev_value) in snapshot.entries.iter().take(applied).rev() {
                if let Some(value) = prev_value {
                    // SAFETY: `value` is owned by `snapshot`; duplicate transfers
                    // ownership to `JS_SetProperty` for best-effort rollback.
                    let dup = unsafe { qjs::JS_DupValue(ctx_ptr, value) };
                    // SAFETY: `ops_raw` and `prev_atom` are live; `JS_SetProperty` consumes `dup`.
                    let _ = unsafe { qjs::JS_SetProperty(ctx_ptr, ops_raw, prev_atom, dup) };
                } else {
                    // SAFETY: `ops_raw` and `prev_atom` are live; best-effort rollback.
                    let _ = unsafe { qjs::JS_DeleteProperty(ctx_ptr, ops_raw, prev_atom, 0) };
                }
            }
            return Err(rquickjs::Error::Exception);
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

fn take_pending_promise(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    promise: PromiseId,
) -> Option<OwnedPending> {
    let entry = bridge
        .borrow()
        .pending_js_promises
        .borrow_mut()
        .remove(&promise)?;
    Some(OwnedPending::new(ctx.as_raw().as_ptr(), entry))
}

#[cfg(test)]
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
    let Some(pending) = take_pending_promise(ctx, bridge, promise) else {
        return Ok(());
    };
    let js_value = op_value_to_js_with(ctx, value, ToJsHelpers::Bridge(bridge))?;
    pending.settle(false, js_value.as_raw())
}

pub(crate) fn resolve_direct_promise_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    promise: PromiseId,
    output: Result<DirectOpOutput, JsError>,
) -> rquickjs::Result<()> {
    // Host-invoked or canceled promises have no JS stub; skip invoking the
    // output closure when no JS promise awaits settlement.
    let Some(pending) = take_pending_promise(ctx, bridge, promise) else {
        return Ok(());
    };
    let build = match output {
        Ok(build) => build,
        Err(error) => return reject_pending(ctx, bridge, pending, &error),
    };
    let js_value = match build(ctx) {
        Ok(value) => value,
        Err(rquickjs::Error::Exception) => {
            let thrown = ctx.catch();
            return pending.settle(true, thrown.as_raw());
        }
        Err(error) => return Err(error),
    };
    pending.settle(false, js_value.as_raw())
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

#[cfg(test)]
pub(crate) fn reject_promise_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    promise: PromiseId,
    error: &JsError,
) -> rquickjs::Result<()> {
    let Some(pending) = take_pending_promise(ctx, bridge, promise) else {
        return Ok(());
    };
    reject_pending(ctx, bridge, pending, error)
}

fn reject_pending(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    pending: OwnedPending,
    error: &JsError,
) -> rquickjs::Result<()> {
    let make_error = bridge.borrow().make_error(ctx)?;
    let err_value = make_js_error_with(&make_error, error)?;
    pending.settle(true, err_value.as_raw())
}
