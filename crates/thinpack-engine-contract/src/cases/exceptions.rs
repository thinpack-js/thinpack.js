use thinpack_engine::{CoreError, EngineBackend, Extension, OpDecl};

use crate::support::{CaseResult, Engine, check_exception, ensure, ensure_eq, sync_fail};

pub(crate) async fn structured_exceptions<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(Extension::new("exceptions").op(OpDecl::sync("fail_sync", sync_fail)))?;

    let script_error = engine.eval_error("throw new SyntaxError('script boom')")?;
    ensure!(
        matches!(&script_error, CoreError::Backend(_)),
        "script error shape: {script_error}"
    );
    check_exception(script_error.exception(), "SyntaxError", "script boom")?;

    let op_error = engine.eval_error("__thinpack.ops.fail_sync()")?;
    ensure!(
        matches!(&op_error, CoreError::Backend(_)),
        "op error shape: {op_error}"
    );
    check_exception(op_error.exception(), "TypeError", "bad sync")?;

    engine.exec("queueMicrotask(() => { throw new RangeError('job boom'); }); 0")?;
    let job_error = engine.idle_error().await?;
    check_exception(job_error.exception(), "RangeError", "job boom")?;
    Ok(())
}

pub(crate) async fn unhandled_rejections_snapshot_and_cleanup<B: EngineBackend>(
    backend: B,
) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine
        .exec("const handled = Promise.reject(new Error('handled')); handled.catch(() => {}); 0")?;
    engine.idle().await?;
    engine.rejections_empty()?;

    engine.exec("globalThis.later = Promise.reject(new RangeError('later boom')); 0")?;
    let rejections = engine.rejections()?;
    ensure_eq!(rejections.len(), 1, "one unhandled rejection");
    check_exception(Some(&rejections[0]), "RangeError", "later boom")?;
    let repeated = engine.rejections()?;
    let stable = repeated.len() == 1
        && repeated[0].name == "RangeError"
        && repeated[0].message == "later boom";
    ensure!(stable, "snapshot changed: {repeated:?}");

    engine.exec("globalThis.later.catch(() => {}); 0")?;
    let cleared = engine.rejections()?;
    ensure!(cleared.is_empty(), "later handling: {cleared:?}");
    Ok(())
}
