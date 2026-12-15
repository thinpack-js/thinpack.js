use thinpack_engine::{CoreError, EngineBackend, Extension, OpDecl, OpValue};

use crate::support::{
    check_exception, ensure, eval, new_core, register_extension, run_idle_error, run_idle_ok,
    sync_fail,
};

pub(crate) async fn check_structured<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("exceptions").op(OpDecl::sync("fail_sync", sync_fail)),
    )?;

    let script_error = match core.evaluate("throw new SyntaxError('script boom')") {
        Err(error) => error,
        Ok(value) => return Err(format!("script throw must fail, got {value:?}")),
    };
    match &script_error {
        CoreError::Backend(_) => {}
        other => return Err(format!("unexpected script error shape: {other}")),
    }
    check_exception(script_error.exception(), "SyntaxError", "script boom")?;

    let op_error = match core.evaluate("__thinpack.ops.fail_sync()") {
        Err(error) => error,
        Ok(value) => return Err(format!("sync op throw must fail, got {value:?}")),
    };
    match &op_error {
        CoreError::Backend(_) => {}
        other => return Err(format!("unexpected op error shape: {other}")),
    }
    check_exception(op_error.exception(), "TypeError", "bad sync")?;

    let result = eval(
        &mut core,
        "queueMicrotask(() => { throw new RangeError('job boom'); }); 0",
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "queuing a microtask must succeed, got {result:?}"
    );
    let job_error = run_idle_error(&mut core).await?;
    check_exception(job_error.exception(), "RangeError", "job boom")?;
    Ok(())
}

pub(crate) async fn check_unhandled_rejections<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;

    let result = eval(
        &mut core,
        r#"
        const handled = Promise.reject(new Error("handled"));
        handled.catch(() => {});
        0;
        "#,
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected handled rejection script result {result:?}"
    );
    run_idle_ok(&mut core).await?;
    ensure!(
        core.unhandled_rejections()
            .map_err(|error| format!("unhandled rejection snapshot failed: {error}"))?
            .is_empty(),
        "a rejection handled before the loop drains must not be reported"
    );

    let result = eval(
        &mut core,
        "globalThis.later = Promise.reject(new RangeError('later boom')); 0",
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected rejection script result {result:?}"
    );
    let rejections = core
        .unhandled_rejections()
        .map_err(|error| format!("unhandled rejection snapshot failed: {error}"))?;
    ensure!(
        rejections.len() == 1,
        "expected one unhandled rejection, got {rejections:?}"
    );
    check_exception(Some(&rejections[0]), "RangeError", "later boom")?;
    let repeated = core
        .unhandled_rejections()
        .map_err(|error| format!("repeated rejection snapshot failed: {error}"))?;
    ensure!(
        repeated.len() == 1
            && repeated[0].name == "RangeError"
            && repeated[0].message == "later boom",
        "rejection snapshots must be stable and must not clear entries"
    );

    let result = eval(&mut core, "globalThis.later.catch(() => {}); 0")?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected catch script result {result:?}"
    );
    let cleared = core
        .unhandled_rejections()
        .map_err(|error| format!("cleared rejection snapshot failed: {error}"))?;
    ensure!(
        cleared.is_empty(),
        "handling a rejection later must remove it from the snapshot, got {cleared:?}"
    );
    Ok(())
}
