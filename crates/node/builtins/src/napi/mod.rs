use thinpack_engine::{Extension, JsError, OpDecl, rquickjs};

#[expect(
    clippy::unnecessary_wraps,
    reason = "DirectSyncHandler requires returning Result<JSValue, JsError>"
)]
const fn op_napi_available(
    _ctx: &rquickjs::Ctx<'_>,
    _args: &[rquickjs::qjs::JSValue],
) -> Result<rquickjs::qjs::JSValue, JsError> {
    Ok(rquickjs::qjs::JS_TRUE)
}

/// Builds the `napi` builtin extension, enabling Node-API (`.node`) native
/// addon loading in the runtime.
#[must_use]
pub fn init() -> Extension {
    let mut extension = thinpack_engine::napi_extension();
    extension
        .ops
        .to_mut()
        .push(OpDecl::direct_sync("op_napi_available", op_napi_available));
    extension
}
