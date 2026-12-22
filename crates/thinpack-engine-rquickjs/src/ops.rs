use std::cell::RefCell;
use std::rc::Rc;

use rquickjs::function::Rest;
use rquickjs::{Ctx, Function, Object, Value};
use thinpack_engine::{InstalledOp, OpDispatcher, OpError, OpMode, OpOutcome, OpValue, PromiseId};

use crate::BridgeHelpers;
use crate::convert::{
    ToJsHelpers, argument_error_to_js, convert_args_small, convert_args_vec, engine_helpers,
    error_property_arguments, op_value_to_js_with, throw_op_error, write_mutable_views,
};
use crate::timers::js_u32_from_f64;

pub(crate) struct OpHelpers<'js> {
    pub(crate) create_promise: Function<'js>,
    pub(crate) make_error: Function<'js>,
    pub(crate) big_int_to_string: Function<'js>,
    pub(crate) big_int_from_string: Function<'js>,
    pub(crate) array_buffer_view_bytes: Function<'js>,
    pub(crate) write_array_buffer_view_bytes: Function<'js>,
}

impl<'js> OpHelpers<'js> {
    fn load(ctx: &Ctx<'js>) -> rquickjs::Result<Self> {
        let helpers = engine_helpers(ctx)?;
        Ok(Self {
            create_promise: helpers.get("createPromise")?,
            make_error: helpers.get("makeError")?,
            big_int_to_string: helpers.get("bigIntToString")?,
            big_int_from_string: helpers.get("bigIntFromString")?,
            array_buffer_view_bytes: helpers.get("arrayBufferViewBytes")?,
            write_array_buffer_view_bytes: helpers.get("writeArrayBufferViewBytes")?,
        })
    }
}

pub(crate) fn prepare_op_functions<'js>(
    ctx: &Ctx<'js>,
    bindings: &[InstalledOp],
    bridge: &Rc<RefCell<BridgeHelpers>>,
) -> rquickjs::Result<Vec<(&'static str, Function<'js>)>> {
    if bindings.is_empty() {
        return Ok(Vec::new());
    }
    let helpers = Rc::new(OpHelpers::load(ctx)?);
    let mut prepared = Vec::with_capacity(bindings.len());
    for op in bindings {
        let binding = op.clone();
        let mutable_buffer_mask = binding.mutable_buffer_mask();
        let helpers = Rc::clone(&helpers);
        let function = if binding.mode() == OpMode::Sync {
            Function::new(
                ctx.clone(),
                move |call_ctx: Ctx<'js>,
                      raw_args: Rest<Value<'js>>|
                      -> rquickjs::Result<Value<'js>> {
                    let (args, mutable_views) =
                        convert_args_small(raw_args.0, mutable_buffer_mask, &helpers)
                            .map_err(|error| argument_error_to_js(&call_ctx, error))?;
                    let _active = crate::host::ActiveContextGuard::enter(&call_ctx);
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
                            &OpError::new(error.to_string()),
                            &helpers.make_error,
                        ),
                    }
                },
            )?
        } else {
            let bridge = Rc::clone(bridge);
            Function::new(
                ctx.clone(),
                move |call_ctx: Ctx<'js>,
                      raw_args: Rest<Value<'js>>|
                      -> rquickjs::Result<Value<'js>> {
                    let (args, mutable_views) =
                        convert_args_vec(raw_args.0, mutable_buffer_mask, &helpers)
                            .map_err(|error| argument_error_to_js(&call_ctx, error))?;
                    let _active = crate::host::ActiveContextGuard::enter(&call_ctx);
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
                            &OpError::new(error.to_string()),
                            &helpers.make_error,
                        ),
                    }
                },
            )?
        };
        prepared.push((op.name(), function));
    }
    Ok(prepared)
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

pub(crate) fn reject_promise_in_ctx(
    ctx: &Ctx<'_>,
    bridge: &RefCell<BridgeHelpers>,
    promise: PromiseId,
    error: &OpError,
) -> rquickjs::Result<()> {
    if !bridge
        .borrow()
        .pending_js_promises
        .borrow_mut()
        .remove(&promise)
    {
        return Ok(());
    }
    let reject = bridge.borrow().reject_promise(ctx)?;
    let _: bool = reject.call((
        promise.0,
        error.name.as_str(),
        error.message.as_str(),
        error_property_arguments(
            error
                .properties
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str())),
        ),
    ))?;
    Ok(())
}
