use std::time::{Duration, Instant};

use thinpack_engine::{EngineBackend, LoopExit, OpValue};

use crate::support::{
    check_exception, check_exception_name, ensure, eval, eval_text, new_core, run_idle,
    run_idle_error, run_idle_ok,
};

pub(crate) async fn check_ordering<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    let result = eval(
        &mut core,
        r#"
        globalThis.timerOrder = [];
        setTimeout((a, b) => {
          timerOrder.push(`timeout:${a}:${b}`);
          Promise.resolve().then(() => {
            timerOrder.push("after-timeout");
          });
        }, 25, "x", 2);
        setTimeout(() => {
          timerOrder.push("late");
        }, 50);
        setImmediate((value) => {
          timerOrder.push(`immediate:${value}`);
        }, "one");
        setImmediate((value) => {
          timerOrder.push(`immediate:${value}`);
        }, "two");
        Promise.resolve().then(() => {
          timerOrder.push("promise");
        });
        queueMicrotask(() => {
          timerOrder.push("microtask");
        });
        timerOrder.push("sync");
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected timer scheduling result {result:?}"
    );
    ensure!(
        eval_text(&mut core, "globalThis.timerOrder.join('|')")? == "sync",
        "timer and immediate callbacks must not run during synchronous script evaluation"
    );

    let started = Instant::now();
    run_idle_ok(&mut core).await?;
    ensure!(
        started.elapsed() >= Duration::from_millis(15),
        "a delayed timeout must not run before its delay"
    );
    let order = eval_text(&mut core, "globalThis.timerOrder.join('|')")?;
    ensure!(
        order
            == "sync|promise|microtask|immediate:one|immediate:two|timeout:x:2|after-timeout|late",
        "unexpected timer/immediate ordering `{order}`"
    );
    Ok(())
}

pub(crate) async fn check_clear_and_interval<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    let result = eval(
        &mut core,
        r#"
        globalThis.clearLog = [];
        const canceled = setTimeout(() => {
          clearLog.push("canceled");
        }, 5);
        globalThis.canceledRefBefore = canceled.hasRef();
        clearTimeout(canceled);
        globalThis.canceledRefAfter = canceled.hasRef();
        clearTimeout(canceled);
        clearTimeout(undefined);
        clearTimeout({});
        setTimeout(() => {
          clearLog.push("zero");
        }, 0);
        const kept = setTimeout(() => {
          clearLog.push("kept");
        }, 10);
        globalThis.keptRef = kept.hasRef();
        globalThis.intervalTicks = 0;
        globalThis.intervalHandle = setInterval(() => {
          globalThis.intervalTicks += 1;
          if (globalThis.intervalTicks === 3) {
            clearInterval(globalThis.intervalHandle);
          }
        }, 1);
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected clear scheduling result {result:?}"
    );
    ensure!(
        eval(&mut core, "globalThis.canceledRefBefore")? == OpValue::Bool(true),
        "new timer handles must be refed"
    );
    ensure!(
        eval(&mut core, "globalThis.canceledRefAfter")? == OpValue::Bool(false),
        "cleared timer handles must report hasRef() === false"
    );
    ensure!(
        eval(&mut core, "globalThis.keptRef")? == OpValue::Bool(true),
        "active timer handles must report hasRef() === true"
    );

    run_idle_ok(&mut core).await?;
    ensure!(
        eval_text(&mut core, "globalThis.clearLog.join('|')")? == "zero|kept",
        "clearTimeout must cancel the targeted timer without affecting others"
    );
    ensure!(
        eval(&mut core, "globalThis.intervalTicks")? == OpValue::Number(3.0),
        "setInterval must repeat until cleared from its callback"
    );
    ensure!(
        eval(&mut core, "globalThis.intervalHandle.hasRef()")? == OpValue::Bool(false),
        "cleared interval handles must report hasRef() === false"
    );
    let exit = run_idle(&mut core, Duration::from_millis(100)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "cleared interval must not keep the loop alive, got {exit:?}"
    );
    ensure!(
        eval(&mut core, "globalThis.intervalTicks")? == OpValue::Number(3.0),
        "cleared interval must not fire again"
    );

    match core.evaluate("setTimeout('not a function', 0)") {
        Err(error) => check_exception_name(error.exception(), "TypeError")?,
        Ok(value) => {
            return Err(format!(
                "non-function timer callback must throw, got {value:?}"
            ));
        }
    }
    let exit = run_idle(&mut core, Duration::from_millis(100)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "invalid timer callback must not schedule work, got {exit:?}"
    );
    Ok(())
}

pub(crate) async fn check_liveness<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    let result = eval(
        &mut core,
        r#"
        globalThis.livenessEvents = [];
        globalThis.timerHandle = setTimeout(() => {
          livenessEvents.push("timer");
        }, 5);
        globalThis.timerUnrefReturnsHandle = timerHandle.unref() === timerHandle;
        globalThis.timerRefAfterUnref = timerHandle.hasRef();
        globalThis.refreshType = typeof timerHandle.refresh;
        globalThis.immediateHandle = setImmediate(() => {
          livenessEvents.push("immediate");
        });
        globalThis.immediateUnrefReturnsHandle =
          immediateHandle.unref() === immediateHandle;
        globalThis.immediateRefAfterUnref = immediateHandle.hasRef();
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected liveness script result {result:?}"
    );
    ensure!(
        eval(&mut core, "globalThis.timerUnrefReturnsHandle")? == OpValue::Bool(true),
        "timer.unref() must return the handle"
    );
    ensure!(
        eval(&mut core, "globalThis.immediateUnrefReturnsHandle")? == OpValue::Bool(true),
        "immediate.unref() must return the handle"
    );
    ensure!(
        eval(&mut core, "globalThis.timerRefAfterUnref")? == OpValue::Bool(false),
        "unrefed timer must report hasRef() === false"
    );
    ensure!(
        eval(&mut core, "globalThis.immediateRefAfterUnref")? == OpValue::Bool(false),
        "unrefed immediate must report hasRef() === false"
    );
    ensure!(
        eval_text(&mut core, "globalThis.refreshType")? == "function",
        "timer handles must expose refresh()"
    );

    let exit = run_idle(&mut core, Duration::from_millis(100)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "unrefed timer and immediate must not keep the loop alive, got {exit:?}"
    );
    ensure!(
        eval_text(&mut core, "globalThis.livenessEvents.join('|')")?.is_empty(),
        "unrefed timer and immediate must not run while the loop is idle"
    );

    let result = eval(
        &mut core,
        r"
        globalThis.timerRefReturnsHandle = timerHandle.ref() === timerHandle;
        globalThis.immediateRefReturnsHandle = immediateHandle.ref() === immediateHandle;
        0;
        ",
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected ref script result {result:?}"
    );
    ensure!(
        eval(&mut core, "globalThis.timerRefReturnsHandle")? == OpValue::Bool(true),
        "timer.ref() must return the handle"
    );
    ensure!(
        eval(&mut core, "globalThis.immediateRefReturnsHandle")? == OpValue::Bool(true),
        "immediate.ref() must return the handle"
    );
    ensure!(
        eval(&mut core, "globalThis.timerHandle.hasRef()")? == OpValue::Bool(true),
        "refed timer must report hasRef() === true"
    );
    ensure!(
        eval(&mut core, "globalThis.immediateHandle.hasRef()")? == OpValue::Bool(true),
        "refed immediate must report hasRef() === true"
    );
    run_idle_ok(&mut core).await?;
    let events = eval_text(
        &mut core,
        "globalThis.livenessEvents.slice().sort().join('|')",
    )?;
    ensure!(
        events == "immediate|timer",
        "refed timer and immediate must run, got `{events}`"
    );
    Ok(())
}

pub(crate) async fn check_refresh<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    let result = eval(
        &mut core,
        r#"
        globalThis.refreshOrder = [];
        const later = setTimeout(() => {
          refreshOrder.push("refreshed");
        }, 10);
        setTimeout(() => {
          refreshOrder.push("other");
        }, 12);
        setTimeout(() => {
          refreshOrder.push("refresher");
          globalThis.refreshReturnsHandle = later.refresh() === later;
        }, 5);
        setTimeout(() => {
          refreshOrder.push("short");
        }, 1);
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected refresh script result {result:?}"
    );
    run_idle_ok(&mut core).await?;
    ensure!(
        eval(&mut core, "globalThis.refreshReturnsHandle")? == OpValue::Bool(true),
        "timeout.refresh() must return the handle"
    );
    let order = eval_text(&mut core, "globalThis.refreshOrder.join('|')")?;
    ensure!(
        order == "short|refresher|other|refreshed",
        "refresh() must reschedule the timer from refresh time, got `{order}`"
    );
    Ok(())
}

pub(crate) async fn check_callback_exceptions<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    let result = eval(
        &mut core,
        r#"
        globalThis.exceptionTrace = [];
        setTimeout(() => {
          exceptionTrace.push("before");
          throw new RangeError("timer boom");
        }, 0);
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected throwing timeout script result {result:?}"
    );
    let error = run_idle_error(&mut core).await?;
    check_exception(error.exception(), "RangeError", "timer boom")?;
    ensure!(
        eval_text(&mut core, "globalThis.exceptionTrace.join('|')")? == "before",
        "timer callback must run up to its throw"
    );
    let exit = run_idle(&mut core, Duration::from_millis(100)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "failed timeout must be removed, got {exit:?}"
    );

    let result = eval(
        &mut core,
        "setImmediate(() => { throw new TypeError('immediate boom'); }); 0",
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected throwing immediate script result {result:?}"
    );
    let error = run_idle_error(&mut core).await?;
    check_exception(error.exception(), "TypeError", "immediate boom")?;
    let exit = run_idle(&mut core, Duration::from_millis(100)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "failed immediate must be removed, got {exit:?}"
    );

    let result = eval(
        &mut core,
        r#"
        globalThis.intervalErrorTicks = 0;
        setInterval(() => {
          globalThis.intervalErrorTicks += 1;
          throw new Error("interval boom");
        }, 1);
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected throwing interval script result {result:?}"
    );
    let error = run_idle_error(&mut core).await?;
    check_exception(error.exception(), "Error", "interval boom")?;
    let exit = run_idle(&mut core, Duration::from_millis(100)).await?;
    ensure!(
        exit == LoopExit::Idle,
        "failed interval must be removed, got {exit:?}"
    );
    ensure!(
        eval(&mut core, "globalThis.intervalErrorTicks")? == OpValue::Number(1.0),
        "failed interval must not fire again"
    );
    Ok(())
}
