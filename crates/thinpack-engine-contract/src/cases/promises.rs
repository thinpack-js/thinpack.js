use std::time::Duration;

use thinpack_engine::{EngineBackend, Extension, LoopExit, OpDecl, OpValue, PromiseId};

use crate::support::{
    CaseResult, Engine, SHORT_IDLE, delayed_add, delayed_value, ensure, ensure_eq, failing_async,
    install_probe, is_unknown_promise, lazy_ready, never_value, probe_drops, ready_value,
};

pub(crate) async fn promise_settlement_and_rejection<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(
        Extension::new("promises")
            .op(OpDecl::async_op("delayed_add", delayed_add))
            .op(OpDecl::async_op("ready_value", ready_value))
            .op(OpDecl::lazy_async("lazy_ready", lazy_ready))
            .op(OpDecl::async_op("failing_async", failing_async)),
    )?;

    engine.text_is(
        r#"
        globalThis.trace = [];
        const first = __thinpack.ops.delayed_add(4, 6);
        globalThis.firstIsPromise = first instanceof Promise;
        first
          .then((v) => { trace.push(`a:${v}`); return __thinpack.ops.lazy_ready(); })
          .then((v) => { trace.push(`b:${v}`); return __thinpack.ops.ready_value(); })
          .then((v) => { trace.push(`c:${v}`); });
        globalThis.rejection = "";
        __thinpack.ops.failing_async().then(() => { globalThis.rejection = "resolved"; }, (e) => { globalThis.rejection = `${e.name}:${e.message}`; });
        `started|${globalThis.firstIsPromise}|${trace.length}`;
        "#,
        "started|true|0",
    )?;

    engine.idle().await?;
    engine.text_is("globalThis.trace.join('|')", "a:10|b:true|c:ready")?;
    engine.text_is("globalThis.rejection", "RangeError:async boom")?;
    engine.rejections_empty()?;
    Ok(())
}

pub(crate) async fn host_promise_ref_unref_and_cancellation<B: EngineBackend>(
    backend: B,
) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(
        Extension::new("host")
            .op(OpDecl::async_op("never_eager", never_value))
            .op(OpDecl::async_op("delayed_value", delayed_value)),
    )?;
    install_probe();

    let canceled = engine.invoke_promise("never_eager", Vec::new())?;
    ensure_eq!(probe_drops(), 0, "future alive before cancel");
    engine.cancel(canceled)?;
    ensure_eq!(probe_drops(), 1, "cancel drops pending future");
    engine.result_error_is(canceled, "AbortError")?;
    engine.result_none(canceled)?;
    let double_cancel = engine.core.cancel_promise(canceled);
    let double_ok = is_unknown_promise(&double_cancel, canceled);
    ensure!(double_ok, "double cancel: {double_cancel:?}");
    let unknown_cancel = engine.core.cancel_promise(PromiseId(99));
    let unknown_ok = is_unknown_promise(&unknown_cancel, PromiseId(99));
    ensure!(unknown_ok, "unknown cancel: {unknown_cancel:?}");
    engine.idle().await?;

    let delayed = engine.invoke_promise("delayed_value", Vec::new())?;
    engine.result_none(delayed)?;
    engine.set_promise_ref(delayed, false)?;
    engine.idle_within(SHORT_IDLE, "unrefed promise").await?;
    engine.result_none(delayed)?;
    engine.set_promise_ref(delayed, true)?;
    engine.idle().await?;
    engine.result_is(delayed, OpValue::Text("done".into()))?;
    engine.result_none(delayed)?;
    let unref_settled = engine.core.unref_promise(delayed);
    let unref_ok = is_unknown_promise(&unref_settled, delayed);
    ensure!(unref_ok, "unref settled: {unref_settled:?}");
    Ok(())
}

pub(crate) async fn js_promise_cancel_controls<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(
        Extension::new("cancel")
            .op(OpDecl::lazy_async("never_lazy", never_value))
            .op(OpDecl::async_op("never_eager", never_value))
            .op(OpDecl::async_op("ready_value", ready_value))
            .op(OpDecl::async_op("delayed_value", delayed_value)),
    )?;
    install_probe();

    engine.text_is(
        r#"
        globalThis.lifecycle = [];
        const hidden = (n) => { const d = Object.getOwnPropertyDescriptor(__thinpack, n); return d !== undefined && !d.enumerable; };
        const controls = [
          typeof __thinpack.cancelPromise, typeof __thinpack.refPromise, typeof __thinpack.unrefPromise,
          hidden("cancelPromise"), hidden("refPromise"), hidden("unrefPromise"),
        ].join("|");
        const lazy = __thinpack.ops.never_lazy();
        const lazyFirst = __thinpack.cancelPromise(lazy);
        const lazySecond = __thinpack.cancelPromise(lazy);
        lazy.then(() => lifecycle.push("lazy:resolved"), (e) => lifecycle.push(`lazy:${e.name}`));
        const eager = __thinpack.ops.never_eager();
        eager.then(() => lifecycle.push("eager:resolved"), (e) => lifecycle.push(`eager:${e.name}`));
        const eagerCancel = __thinpack.cancelPromise(eager);
        const ready = __thinpack.ops.ready_value();
        const readyCancel = __thinpack.cancelPromise(ready);
        const sibling = __thinpack.ops.delayed_value();
        sibling.then((v) => lifecycle.push(`sibling:${v}`));
        const cancels = [
          lazyFirst, lazySecond, eagerCancel, readyCancel,
          __thinpack.cancelPromise(Promise.resolve()), __thinpack.cancelPromise({}),
          __thinpack.cancelPromise(null), __thinpack.cancelPromise(undefined), __thinpack.cancelPromise(123),
        ].join("|");
        `${controls}#${cancels}`;
        "#,
        "function|function|function|true|true|true#true|false|true|false|false|false|false|false|false",
    )?;
    ensure_eq!(probe_drops(), 2, "cancelled futures dropped");
    engine.text_is("globalThis.lifecycle.join('|')", "")?;
    engine.idle().await?;
    engine.text_is(
        "globalThis.lifecycle.join('|')",
        "lazy:AbortError|eager:AbortError|sibling:done",
    )?;
    engine.rejections_empty()?;
    Ok(())
}

pub(crate) async fn js_promise_ref_unref_liveness<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    let extension = Extension::new("liveness");
    let extension = extension.op(OpDecl::async_op("delayed_value", delayed_value));
    engine.install(extension)?;

    engine.text_is(
        r#"
        globalThis.refTrace = [];
        const pending = __thinpack.ops.delayed_value();
        globalThis.pendingPromise = pending;
        pending.then((v) => globalThis.refTrace.push(`done:${v}`));
        const unrefFirst = __thinpack.unrefPromise(pending);
        const unrefSecond = __thinpack.unrefPromise(pending);
        [
          unrefFirst, unrefSecond,
          __thinpack.unrefPromise(Promise.resolve()), __thinpack.refPromise({}),
          __thinpack.refPromise(undefined), __thinpack.refPromise(123),
        ].join("|");
        "#,
        "true|true|false|false|false|false",
    )?;
    engine.idle_within(SHORT_IDLE, "unrefed promise").await?;
    engine.text_is("globalThis.refTrace.join('|')", "")?;
    engine.eval_is(
        "__thinpack.refPromise(globalThis.pendingPromise)",
        &OpValue::Bool(true),
    )?;
    engine.idle().await?;
    engine.text_is("globalThis.refTrace.join('|')", "done:done")?;
    engine.text_is(
        r#"[__thinpack.refPromise(globalThis.pendingPromise), __thinpack.unrefPromise(globalThis.pendingPromise), __thinpack.cancelPromise(globalThis.pendingPromise)].join("|")"#,
        "false|false|false",
    )?;
    Ok(())
}

pub(crate) async fn exit_request_terminates_loop<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(Extension::new("exit").op(OpDecl::async_op("never_value", never_value)))?;
    engine.exec("void __thinpack.ops.never_value(); 0")?;
    engine.core.request_exit(7);
    let exit = engine.idle_exit(Duration::from_millis(200)).await?;
    ensure_eq!(exit, LoopExit::Exit(7), "exit request");
    Ok(())
}
