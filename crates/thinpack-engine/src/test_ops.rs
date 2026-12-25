use rquickjs::{Ctx, Value, qjs};

use crate::error::JsError;
use crate::extension::{DirectOpFuture, DirectOpOutput, OpFuture, SharedOpState};
use crate::op_state::OpState;
use crate::qjs_backend::{exception_details, js_value_to_op_value, op_value_to_js, value_into_raw};
use crate::value::OpValue;

fn raw_args_to_op_values(ctx: &Ctx<'_>, args: &[qjs::JSValue]) -> Result<Vec<OpValue>, JsError> {
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut values = Vec::with_capacity(args.len());
    for &raw in args {
        // SAFETY: `args` contains live borrowed JSValues in `ctx`; `JS_DupValue`
        // transfers one owned reference to `Value::from_raw`.
        let value = unsafe { Value::from_raw(ctx.clone(), qjs::JS_DupValue(ctx_ptr, raw)) };
        values.push(js_value_to_op_value(value)?);
    }
    Ok(values)
}

fn map_rquickjs_error(ctx: &Ctx<'_>, error: rquickjs::Error) -> JsError {
    match error {
        rquickjs::Error::Exception => exception_details(&ctx.catch()),
        other => JsError::generic(other.to_string()),
    }
}

fn op_value_to_raw(ctx: &Ctx<'_>, value: OpValue) -> Result<qjs::JSValue, JsError> {
    match value {
        OpValue::Error(error) => Err(*error),
        other => op_value_to_js(ctx, other)
            .map(|js_value| value_into_raw(ctx, js_value))
            .map_err(|error| map_rquickjs_error(ctx, error)),
    }
}

fn value_output(value: OpValue) -> DirectOpOutput {
    Box::new(move |ctx| op_value_to_js(ctx, value))
}

fn wrap_future(future: OpFuture) -> DirectOpFuture {
    Box::pin(async move {
        match future.await {
            OpValue::Error(error) => Err(*error),
            value => Ok(value_output(value)),
        }
    })
}

pub(crate) fn call_sync(
    ctx: &Ctx<'_>,
    args: &[qjs::JSValue],
    handler: fn(&[OpValue]) -> OpValue,
) -> Result<qjs::JSValue, JsError> {
    let values = raw_args_to_op_values(ctx, args)?;
    op_value_to_raw(ctx, handler(&values))
}

pub(crate) fn call_sync_with_state(
    ctx: &Ctx<'_>,
    op_state: &SharedOpState,
    args: &[qjs::JSValue],
    handler: fn(&mut OpState, &[OpValue]) -> OpValue,
) -> Result<qjs::JSValue, JsError> {
    let values = raw_args_to_op_values(ctx, args)?;
    let result = handler(&mut op_state.borrow_mut(), &values);
    op_value_to_raw(ctx, result)
}

pub(crate) fn call_async(
    ctx: &Ctx<'_>,
    args: &[qjs::JSValue],
    handler: fn(Vec<OpValue>) -> OpFuture,
) -> Result<DirectOpFuture, JsError> {
    let values = raw_args_to_op_values(ctx, args)?;
    Ok(wrap_future(handler(values)))
}

pub(crate) fn call_async_with_state(
    ctx: &Ctx<'_>,
    op_state: &SharedOpState,
    args: &[qjs::JSValue],
    handler: fn(&mut OpState, Vec<OpValue>) -> OpFuture,
) -> Result<DirectOpFuture, JsError> {
    let values = raw_args_to_op_values(ctx, args)?;
    let future = handler(&mut op_state.borrow_mut(), values);
    Ok(wrap_future(future))
}

macro_rules! sync {
    ($name:expr, $handler:expr) => {{
        fn __adapter(
            ctx: &$crate::rquickjs::Ctx<'_>,
            args: &[$crate::rquickjs::qjs::JSValue],
        ) -> ::std::result::Result<$crate::rquickjs::qjs::JSValue, $crate::JsError> {
            $crate::test_ops::call_sync(ctx, args, $handler)
        }
        $crate::OpDecl::direct_sync($name, __adapter)
    }};
}

macro_rules! sync_with_state {
    ($name:expr, $handler:expr) => {{
        fn __adapter(
            ctx: &$crate::rquickjs::Ctx<'_>,
            op_state: &$crate::SharedOpState,
            args: &[$crate::rquickjs::qjs::JSValue],
        ) -> ::std::result::Result<$crate::rquickjs::qjs::JSValue, $crate::JsError> {
            $crate::test_ops::call_sync_with_state(ctx, op_state, args, $handler)
        }
        $crate::OpDecl::direct_sync_with_shared_state_ref($name, __adapter)
    }};
}

macro_rules! async_op {
    ($name:expr, $handler:expr) => {{
        fn __adapter(
            ctx: &$crate::rquickjs::Ctx<'_>,
            args: &[$crate::rquickjs::qjs::JSValue],
        ) -> ::std::result::Result<$crate::DirectOpFuture, $crate::JsError> {
            $crate::test_ops::call_async(ctx, args, $handler)
        }
        $crate::OpDecl::direct_async($name, __adapter, false)
    }};
}

macro_rules! async_op_with_state {
    ($name:expr, $handler:expr) => {{
        fn __adapter(
            ctx: &$crate::rquickjs::Ctx<'_>,
            op_state: $crate::SharedOpState,
            args: &[$crate::rquickjs::qjs::JSValue],
        ) -> ::std::result::Result<$crate::DirectOpFuture, $crate::JsError> {
            $crate::test_ops::call_async_with_state(ctx, &op_state, args, $handler)
        }
        $crate::OpDecl::direct_async_with_shared_state($name, __adapter, false)
    }};
}

macro_rules! lazy_async {
    ($name:expr, $handler:expr) => {{
        fn __adapter(
            ctx: &$crate::rquickjs::Ctx<'_>,
            args: &[$crate::rquickjs::qjs::JSValue],
        ) -> ::std::result::Result<$crate::DirectOpFuture, $crate::JsError> {
            $crate::test_ops::call_async(ctx, args, $handler)
        }
        $crate::OpDecl::direct_async($name, __adapter, true)
    }};
}

macro_rules! lazy_async_with_state {
    ($name:expr, $handler:expr) => {{
        fn __adapter(
            ctx: &$crate::rquickjs::Ctx<'_>,
            op_state: $crate::SharedOpState,
            args: &[$crate::rquickjs::qjs::JSValue],
        ) -> ::std::result::Result<$crate::DirectOpFuture, $crate::JsError> {
            $crate::test_ops::call_async_with_state(ctx, &op_state, args, $handler)
        }
        $crate::OpDecl::direct_async_with_shared_state($name, __adapter, true)
    }};
}

pub(crate) use {
    async_op, async_op_with_state, lazy_async, lazy_async_with_state, sync, sync_with_state,
};
