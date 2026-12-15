use std::time::Duration;

use thinpack_engine::{
    CoreError, EngineBackend, Extension, LoopExit, OpDecl, OpOutcome, OpValue, PromiseId,
};

use crate::support::{
    self, check_op_error, ensure, eval, eval_text, host_invoke, never_eager, never_lazy,
    never_value, new_core, register_extension, run_idle, run_idle_ok,
};

pub(crate) async fn check_settlement<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("promises")
            .op(OpDecl::async_op("delayed_add", support::delayed_add))
            .op(OpDecl::async_op("ready_value", support::ready_value))
            .op(OpDecl::lazy_async("lazy_ready", support::lazy_ready))
            .op(OpDecl::async_op("failing_async", support::failing_async)),
    )?;

    let result = eval_text(
        &mut core,
        r#"
        globalThis.trace = [];
        const first = __thinpack.ops.delayed_add(4, 6);
        globalThis.firstIsPromise = first instanceof Promise;
        first
          .then((value) => {
            trace.push(`a:${value}`);
            return __thinpack.ops.lazy_ready();
          })
          .then((value) => {
            trace.push(`b:${value}`);
            return __thinpack.ops.ready_value();
          })
          .then((value) => {
            trace.push(`c:${value}`);
          });
        globalThis.beforeJobs = trace.length;
        globalThis.rejection = "";
        __thinpack.ops.failing_async().then(
          () => {
            globalThis.rejection = "resolved";
          },
          (error) => {
            globalThis.rejection = `${error.name}:${error.message}`;
          }
        );
        "started";
        "#,
    )?;
    ensure!(
        result == "started",
        "unexpected promise script result `{result}`"
    );
    ensure!(
        eval(&mut core, "globalThis.firstIsPromise")? == OpValue::Bool(true),
        "async op must return a real JS Promise"
    );
    ensure!(
        eval(&mut core, "globalThis.beforeJobs")? == OpValue::Number(0.0),
        "promise reactions must not run before the event loop drains jobs"
    );

    run_idle_ok(&mut core).await?;
    ensure!(
        eval_text(&mut core, "globalThis.trace.join('|')")? == "a:10|b:true|c:ready",
        "promise chaining did not settle in order"
    );
    ensure!(
        eval_text(&mut core, "globalThis.rejection")? == "RangeError:async boom",
        "rejected op promise must preserve error name and message"
    );
    ensure!(
        core.unhandled_rejections()
            .map_err(|error| format!("unhandled rejection snapshot failed: {error}"))?
            .is_empty(),
        "handled op rejections must not remain unhandled"
    );
    Ok(())
}

pub(crate) async fn check_host_lifecycle<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("host")
            .op(OpDecl::async_op("never_eager", never_eager))
            .op(OpDecl::async_op("delayed_value", support::delayed_value)),
    )?;
    let probe = support::install_probe();

    let never_id = core.op_id("never_eager").ok_or("never_eager registered")?;
    let outcome = host_invoke(&mut core, never_id, Vec::new())?;
    let OpOutcome::Promise(canceled) = outcome else {
        return Err(format!("expected a promise outcome, got {outcome:?}"));
    };
    ensure!(
        probe.drops() == 0,
        "pending host future must be alive before cancellation"
    );
    core.cancel_promise(canceled)
        .map_err(|error| format!("host promise cancellation failed: {error}"))?;
    ensure!(
        probe.drops() == 1,
        "host promise cancellation must drop the pending future synchronously"
    );
    match core.take_promise_result(canceled) {
        Some(Err(error)) => check_op_error(&error, "AbortError")?,
        Some(Ok(value)) => {
            return Err(format!(
                "canceled host promise resolved unexpectedly with {value:?}"
            ));
        }
        None => return Err("canceled host promise must expose an AbortError result".to_owned()),
    }
    ensure!(
        core.take_promise_result(canceled).is_none(),
        "host promise result must be one-shot"
    );
    match core.cancel_promise(canceled) {
        Err(CoreError::UnknownPromise(id)) => ensure!(
            id == canceled,
            "cancel returned the wrong unknown promise id {id:?}"
        ),
        Err(other) => return Err(format!("unexpected double cancel error: {other}")),
        Ok(()) => return Err("double cancellation must fail".to_owned()),
    }
    match core.cancel_promise(PromiseId(99)) {
        Err(CoreError::UnknownPromise(id)) => ensure!(
            id == PromiseId(99),
            "cancel returned the wrong unknown promise id {id:?}"
        ),
        Err(other) => return Err(format!("unexpected unknown cancel error: {other}")),
        Ok(()) => return Err("canceling an unknown promise must fail".to_owned()),
    }
    run_idle_ok(&mut core).await?;

    let delayed_id = core
        .op_id("delayed_value")
        .ok_or("delayed_value registered")?;
    let outcome = host_invoke(&mut core, delayed_id, Vec::new())?;
    let OpOutcome::Promise(delayed) = outcome else {
        return Err(format!("expected a promise outcome, got {outcome:?}"));
    };
    ensure!(
        core.take_promise_result(delayed).is_none(),
        "pending host promise must not have a result"
    );
    core.unref_promise(delayed)
        .map_err(|error| format!("host promise unref failed: {error}"))?;
    let exit = run_idle(&mut core, Duration::from_millis(100)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "unrefed host promise must not keep the loop alive, got {exit:?}"
    );
    ensure!(
        core.take_promise_result(delayed).is_none(),
        "unrefed host promise must remain pending"
    );
    core.ref_promise(delayed)
        .map_err(|error| format!("host promise ref failed: {error}"))?;
    run_idle_ok(&mut core).await?;
    ensure!(
        core.take_promise_result(delayed) == Some(Ok(OpValue::Text("done".to_owned()))),
        "refed host promise must settle"
    );
    ensure!(
        core.take_promise_result(delayed).is_none(),
        "host promise result must be one-shot"
    );
    match core.unref_promise(delayed) {
        Err(CoreError::UnknownPromise(id)) => ensure!(
            id == delayed,
            "unref returned the wrong settled promise id {id:?}"
        ),
        Err(other) => return Err(format!("unexpected settled unref error: {other}")),
        Ok(()) => return Err("unref after settlement must fail".to_owned()),
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end contract case combining hidden lifecycle controls and JS cancellation assertions"
)]
pub(crate) async fn check_js_cancellation<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("cancel")
            .op(OpDecl::lazy_async("never_lazy", never_lazy))
            .op(OpDecl::async_op("never_eager", never_eager))
            .op(OpDecl::async_op("ready_value", support::ready_value))
            .op(OpDecl::async_op("delayed_value", support::delayed_value)),
    )?;
    let probe = support::install_probe();

    let result = eval(
        &mut core,
        r#"
        globalThis.lifecycle = [];
        const hidden = (name) => {
          const descriptor = Object.getOwnPropertyDescriptor(__thinpack, name);
          return descriptor !== undefined && descriptor.enumerable === false;
        };
        globalThis.lifecycleControls = [
          typeof __thinpack.cancelPromise,
          typeof __thinpack.refPromise,
          typeof __thinpack.unrefPromise,
          hidden("cancelPromise"),
          hidden("refPromise"),
          hidden("unrefPromise"),
        ].join("|");
        const lazy = __thinpack.ops.never_lazy();
        globalThis.lazyCancel = __thinpack.cancelPromise(lazy);
        globalThis.lazyCancelAgain = __thinpack.cancelPromise(lazy);
        lazy.then(
          () => {
            lifecycle.push("lazy:resolved");
          },
          (error) => {
            lifecycle.push(`lazy:${error.name}`);
          }
        );
        const eager = __thinpack.ops.never_eager();
        eager.then(
          () => {
            lifecycle.push("eager:resolved");
          },
          (error) => {
            lifecycle.push(`eager:${error.name}`);
          }
        );
        globalThis.eagerCancel = __thinpack.cancelPromise(eager);
        const ready = __thinpack.ops.ready_value();
        globalThis.readyCancel = __thinpack.cancelPromise(ready);
        const sibling = __thinpack.ops.delayed_value();
        sibling.then((value) => {
          lifecycle.push(`sibling:${value}`);
        });
        globalThis.badCancels = [
          __thinpack.cancelPromise(Promise.resolve()),
          __thinpack.cancelPromise({}),
          __thinpack.cancelPromise(null),
          __thinpack.cancelPromise(undefined),
          __thinpack.cancelPromise(123),
        ].join("|");
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected cancel script result {result:?}"
    );
    ensure!(
        eval_text(&mut core, "globalThis.lifecycleControls")?
            == "function|function|function|true|true|true",
        "promise lifecycle controls must be hidden functions on __thinpack"
    );
    ensure!(
        eval(&mut core, "globalThis.lazyCancel")? == OpValue::Bool(true),
        "canceling a pending lazy promise must return true"
    );
    ensure!(
        eval(&mut core, "globalThis.lazyCancelAgain")? == OpValue::Bool(false),
        "double cancellation must return false"
    );
    ensure!(
        eval(&mut core, "globalThis.eagerCancel")? == OpValue::Bool(true),
        "canceling a pending eager promise must return true"
    );
    ensure!(
        eval(&mut core, "globalThis.readyCancel")? == OpValue::Bool(false),
        "canceling an already-settled promise must return false"
    );
    ensure!(
        eval_text(&mut core, "globalThis.badCancels")? == "false|false|false|false|false",
        "canceling unknown or non-promise values must return false"
    );
    ensure!(
        probe.drops() == 2,
        "JS cancellation must drop lazy and eager pending futures synchronously; got {} drops",
        probe.drops()
    );
    ensure!(
        eval_text(&mut core, "globalThis.lifecycle.join('|')")?.is_empty(),
        "canceled promises must not settle before the loop drains jobs"
    );

    run_idle_ok(&mut core).await?;
    let lifecycle = eval_text(&mut core, "globalThis.lifecycle.join('|')")?;
    ensure!(
        lifecycle == "lazy:AbortError|eager:AbortError|sibling:done",
        "unexpected canceled promise events `{lifecycle}`"
    );
    ensure!(
        core.unhandled_rejections()
            .map_err(|error| format!("unhandled rejection snapshot failed: {error}"))?
            .is_empty(),
        "handled canceled promise rejections must not be reported as unhandled"
    );
    Ok(())
}

pub(crate) async fn check_js_liveness<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("liveness").op(OpDecl::async_op("delayed_value", support::delayed_value)),
    )?;

    let result = eval(
        &mut core,
        r#"
        globalThis.refTrace = [];
        const pending = __thinpack.ops.delayed_value();
        globalThis.pendingPromise = pending;
        pending.then((value) => {
          globalThis.refTrace.push(`done:${value}`);
        });
        globalThis.unrefFirst = __thinpack.unrefPromise(pending);
        globalThis.unrefSecond = __thinpack.unrefPromise(pending);
        globalThis.unknownRefs = [
          __thinpack.unrefPromise(Promise.resolve()),
          __thinpack.refPromise({}),
          __thinpack.refPromise(undefined),
          __thinpack.refPromise(123),
        ].join("|");
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected liveness script result {result:?}"
    );
    ensure!(
        eval(&mut core, "globalThis.unrefFirst")? == OpValue::Bool(true),
        "unrefPromise must return true for a pending promise"
    );
    ensure!(
        eval(&mut core, "globalThis.unrefSecond")? == OpValue::Bool(true),
        "unrefPromise must keep returning true while the promise is pending"
    );
    ensure!(
        eval_text(&mut core, "globalThis.unknownRefs")? == "false|false|false|false",
        "ref/unref controls must return false for unknown or non-promise values"
    );

    let exit = run_idle(&mut core, Duration::from_millis(100)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "unrefed JS promise must not keep the loop alive, got {exit:?}"
    );
    ensure!(
        eval_text(&mut core, "globalThis.refTrace.join('|')")?.is_empty(),
        "unrefed JS promise must remain pending until refed"
    );
    ensure!(
        eval(
            &mut core,
            "__thinpack.refPromise(globalThis.pendingPromise)"
        )? == OpValue::Bool(true),
        "refPromise must return true for a pending promise"
    );
    run_idle_ok(&mut core).await?;
    ensure!(
        eval_text(&mut core, "globalThis.refTrace.join('|')")? == "done:done",
        "refed JS promise must settle"
    );
    let settled_controls = eval_text(
        &mut core,
        r#"
        [
          __thinpack.refPromise(globalThis.pendingPromise),
          __thinpack.unrefPromise(globalThis.pendingPromise),
          __thinpack.cancelPromise(globalThis.pendingPromise),
        ].join("|")
        "#,
    )?;
    ensure!(
        settled_controls == "false|false|false",
        "settled promise lifecycle controls must return false, got `{settled_controls}`"
    );
    Ok(())
}

pub(crate) async fn check_exit<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("exit").op(OpDecl::async_op("never_value", never_value)),
    )?;
    let result = eval(&mut core, "void __thinpack.ops.never_value(); 0")?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected exit script result {result:?}"
    );
    core.request_exit(7);
    let exit = run_idle(&mut core, Duration::from_millis(200)).await?;
    ensure!(
        exit == LoopExit::Exit(7),
        "exit request must terminate the loop before pending work, got {exit:?}"
    );
    Ok(())
}
