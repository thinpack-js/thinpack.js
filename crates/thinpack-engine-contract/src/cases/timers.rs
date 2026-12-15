use std::time::{Duration, Instant};

use thinpack_engine::{EngineBackend, OpValue};

use crate::support::{
    CaseResult, Engine, SHORT_IDLE, check_exception, check_exception_name, ensure,
};

pub(crate) async fn timers_and_immediates_ordering<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.text_is(
        r#"
        globalThis.timerOrder = [];
        setTimeout((a, b) => {
          timerOrder.push(`timeout:${a}:${b}`);
          Promise.resolve().then(() => timerOrder.push("after-timeout"));
        }, 25, "x", 2);
        setTimeout(() => timerOrder.push("late"), 50);
        setImmediate((v) => timerOrder.push(`immediate:${v}`), "one");
        setImmediate((v) => timerOrder.push(`immediate:${v}`), "two");
        Promise.resolve().then(() => timerOrder.push("promise"));
        queueMicrotask(() => timerOrder.push("microtask"));
        timerOrder.push("sync");
        timerOrder.join("|");
        "#,
        "sync",
    )?;

    let started = Instant::now();
    engine.idle().await?;
    let delayed = started.elapsed() >= Duration::from_millis(15);
    ensure!(delayed, "timeout ran early");
    engine.text_is(
        "globalThis.timerOrder.join('|')",
        "sync|promise|microtask|immediate:one|immediate:two|timeout:x:2|after-timeout|late",
    )?;
    Ok(())
}

pub(crate) async fn timers_clear_interval_and_validation<B: EngineBackend>(
    backend: B,
) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.text_is(
        r#"
        globalThis.clearLog = [];
        const canceled = setTimeout(() => clearLog.push("canceled"), 5);
        const refBefore = canceled.hasRef();
        clearTimeout(canceled);
        const refAfter = canceled.hasRef();
        clearTimeout(canceled);
        clearTimeout(undefined);
        clearTimeout({});
        setTimeout(() => clearLog.push("zero"), 0);
        const kept = setTimeout(() => clearLog.push("kept"), 10);
        globalThis.intervalTicks = 0;
        globalThis.intervalHandle = setInterval(() => {
          globalThis.intervalTicks += 1;
          if (globalThis.intervalTicks === 3) clearInterval(globalThis.intervalHandle);
        }, 1);
        [refBefore, refAfter, kept.hasRef()].join("|");
        "#,
        "true|false|true",
    )?;

    engine.idle().await?;
    engine.text_is("globalThis.clearLog.join('|')", "zero|kept")?;
    engine.eval_is("globalThis.intervalTicks", &OpValue::Number(3.0))?;
    engine.eval_is("globalThis.intervalHandle.hasRef()", &OpValue::Bool(false))?;
    engine.idle_within(SHORT_IDLE, "cleared interval").await?;
    engine.eval_is("globalThis.intervalTicks", &OpValue::Number(3.0))?;

    let invalid = engine.eval_error("setTimeout('not a function', 0)")?;
    check_exception_name(invalid.exception(), "TypeError")?;
    engine.idle_within(SHORT_IDLE, "invalid timer").await?;
    Ok(())
}

pub(crate) async fn timer_and_immediate_ref_unref_liveness<B: EngineBackend>(
    backend: B,
) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.text_is(
        r#"
        globalThis.livenessEvents = [];
        globalThis.timerHandle = setTimeout(() => livenessEvents.push("timer"), 5);
        globalThis.immediateHandle = setImmediate(() => livenessEvents.push("immediate"));
        [
          timerHandle.unref() === timerHandle, immediateHandle.unref() === immediateHandle,
          timerHandle.hasRef(), immediateHandle.hasRef(), typeof timerHandle.refresh,
        ].join("|");
        "#,
        "true|true|false|false|function",
    )?;
    engine.idle_within(SHORT_IDLE, "unrefed handles").await?;
    engine.text_is("globalThis.livenessEvents.join('|')", "")?;

    engine.text_is(
        r#"[timerHandle.ref() === timerHandle, immediateHandle.ref() === immediateHandle, timerHandle.hasRef(), immediateHandle.hasRef()].join("|")"#,
        "true|true|true|true",
    )?;
    engine.idle().await?;
    engine.text_is(
        "globalThis.livenessEvents.slice().sort().join('|')",
        "immediate|timer",
    )?;
    Ok(())
}

pub(crate) async fn timer_refresh_reschedules<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.exec(
        r#"
        globalThis.refreshOrder = [];
        const later = setTimeout(() => refreshOrder.push("refreshed"), 10);
        setTimeout(() => refreshOrder.push("other"), 12);
        setTimeout(() => {
          refreshOrder.push("refresher");
          globalThis.refreshReturnsHandle = later.refresh() === later;
        }, 5);
        setTimeout(() => refreshOrder.push("short"), 1);
        0;
        "#,
    )?;
    engine.idle().await?;
    engine.text_is(
        r##"[globalThis.refreshReturnsHandle === true, globalThis.refreshOrder.join("|")].join("#")"##,
        "true#short|refresher|other|refreshed",
    )?;
    Ok(())
}

async fn expect_callback_exception<B: EngineBackend>(
    engine: &mut Engine<B>,
    script: &str,
    expected_name: &str,
    expected_message: &str,
    what: &str,
) -> CaseResult {
    engine.exec(script)?;
    let error = engine.idle_error().await?;
    check_exception(error.exception(), expected_name, expected_message)?;
    engine.idle_within(SHORT_IDLE, what).await
}

pub(crate) async fn timer_callback_exceptions<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    let cases = [
        (
            r#"globalThis.exceptionTrace = []; setTimeout(() => { exceptionTrace.push("before"); throw new RangeError("timer boom"); }, 0); 0;"#,
            "RangeError",
            "timer boom",
            "failed timeout",
        ),
        (
            "setImmediate(() => { throw new TypeError('immediate boom'); }); 0",
            "TypeError",
            "immediate boom",
            "failed immediate",
        ),
        (
            r#"globalThis.intervalErrorTicks = 0; setInterval(() => { globalThis.intervalErrorTicks += 1; throw new Error("interval boom"); }, 1); 0;"#,
            "Error",
            "interval boom",
            "failed interval",
        ),
    ];
    for (script, name, message, what) in cases {
        expect_callback_exception(&mut engine, script, name, message, what).await?;
    }
    engine.text_is("globalThis.exceptionTrace.join('|')", "before")?;
    engine.eval_is("globalThis.intervalErrorTicks", &OpValue::Number(1.0))?;
    Ok(())
}
