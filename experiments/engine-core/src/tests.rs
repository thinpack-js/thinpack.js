use std::fmt;
use std::time::Duration;

use crate::{
    CoreError, EngineBackend, Extension, LoopExit, OpDecl, OpError, OpFuture, OpId, OpMode,
    OpOutcome, OpValue, PromiseId, RuntimeCore,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct MockError(&'static str);

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for MockError {}

#[derive(Debug)]
struct MockRuntime {
    evaluated: Vec<String>,
    eval_result: OpValue,
    eval_error: Option<MockError>,
    resolutions: Vec<(PromiseId, OpValue)>,
    rejections: Vec<(PromiseId, OpError)>,
    queued_jobs: usize,
    job_drains: Vec<usize>,
}

impl Default for MockRuntime {
    fn default() -> Self {
        Self {
            evaluated: Vec::new(),
            eval_result: OpValue::Void,
            eval_error: None,
            resolutions: Vec::new(),
            rejections: Vec::new(),
            queued_jobs: 0,
            job_drains: Vec::new(),
        }
    }
}

struct MockBackend;

impl EngineBackend for MockBackend {
    type Runtime = MockRuntime;
    type Error = MockError;

    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error> {
        Ok(MockRuntime::default())
    }

    fn eval_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<OpValue, Self::Error> {
        runtime.evaluated.push(source.to_owned());
        match runtime.eval_error.take() {
            Some(error) => Err(error),
            None => Ok(runtime.eval_result.clone()),
        }
    }

    fn resolve_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        value: OpValue,
    ) -> Result<(), Self::Error> {
        runtime.resolutions.push((promise, value));
        Ok(())
    }

    fn reject_promise(
        &mut self,
        runtime: &mut Self::Runtime,
        promise: PromiseId,
        error: OpError,
    ) -> Result<(), Self::Error> {
        runtime.rejections.push((promise, error));
        Ok(())
    }

    fn drain_jobs(&mut self, runtime: &mut Self::Runtime) -> Result<usize, Self::Error> {
        let drained = runtime.queued_jobs;
        runtime.queued_jobs = 0;
        runtime.job_drains.push(drained);
        Ok(drained)
    }
}

fn test_core() -> RuntimeCore<MockBackend> {
    RuntimeCore::new(MockBackend).expect("mock runtime creation")
}

fn sync_add(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Number(a), OpValue::Number(b)] => OpValue::Number(a + b),
        _ => OpValue::Error(OpError::new("add expects two numbers")),
    }
}

fn delayed_add(args: Vec<OpValue>) -> OpFuture {
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        sync_add(&args)
    })
}

fn ready_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::Text("ready".to_owned()) })
}

fn lazy_ready(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::Bool(true) })
}

fn failing_op(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::task::yield_now().await;
        OpValue::Error(OpError::named("TypeError", "boom"))
    })
}

fn delayed_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::time::sleep(Duration::from_millis(25)).await;
        OpValue::Text("done".to_owned())
    })
}

fn never_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        OpValue::Void
    })
}

#[test]
fn registers_extension_ops_atomically() {
    let mut core = test_core();
    let extension = Extension::new("math")
        .op(OpDecl::sync("add", sync_add))
        .op(OpDecl::async_op("delayed_add", delayed_add))
        .op(OpDecl::lazy_async("lazy_ready", lazy_ready));

    assert_eq!(extension.name(), "math");
    assert_eq!(extension.ops().len(), 3);

    core.register_extension(extension).expect("registration");

    let add_id = core.op_id("add").expect("add registered");
    assert_eq!(add_id, OpId(0));
    assert_eq!(core.op_decl(add_id).expect("decl").name(), "add");
    assert_eq!(core.op_decl(add_id).expect("decl").mode(), OpMode::Sync);
    assert_eq!(
        core.op_decl(core.op_id("delayed_add").expect("id"))
            .expect("decl")
            .mode(),
        OpMode::Async
    );
    assert_eq!(
        core.op_decl(core.op_id("lazy_ready").expect("id"))
            .expect("decl")
            .mode(),
        OpMode::Lazy
    );

    let duplicate = Extension::new("duplicate")
        .op(OpDecl::sync("add", sync_add))
        .op(OpDecl::sync("extra", sync_add));
    let error = core.register_extension(duplicate).unwrap_err();
    assert!(matches!(error, CoreError::DuplicateOp("add")));
    assert!(core.op_id("add") == Some(add_id));
    assert!(core.op_id("extra").is_none());
    assert_eq!(core.op_decl(OpId(99)).map(OpDecl::name), None);
}

#[test]
fn evaluates_scripts_and_surfaces_backend_errors() {
    let mut core = test_core();
    core.runtime_mut().eval_result = OpValue::Text("ok".to_owned());
    assert_eq!(core.evaluate("1 + 1").expect("eval"), OpValue::Text("ok".into()));

    core.runtime_mut().eval_error = Some(MockError("eval failed"));
    let error = core.evaluate("throw").unwrap_err();
    assert!(matches!(error, CoreError::Backend(MockError("eval failed"))));
    assert_eq!(core.runtime().evaluated, ["1 + 1", "throw"]);
}

#[tokio::test]
async fn runs_sync_async_and_lazy_ops() {
    let mut core = test_core();
    let extension = Extension::new("ops")
        .op(OpDecl::sync("add", sync_add))
        .op(OpDecl::async_op("delayed_add", delayed_add))
        .op(OpDecl::async_op("ready_value", ready_value))
        .op(OpDecl::lazy_async("lazy_ready", lazy_ready));
    core.register_extension(extension).expect("registration");

    let add_id = core.op_id("add").expect("add");
    let unit = core
        .invoke(add_id, vec![OpValue::Number(2.0), OpValue::Number(5.0)])
        .expect("sync invoke");
    assert_eq!(unit, OpOutcome::Value(OpValue::Number(7.0)));

    let lazy_id = core.op_id("lazy_ready").expect("lazy_ready");
    let OpOutcome::Promise(lazy_promise) = core.invoke(lazy_id, vec![]).expect("lazy invoke")
    else {
        panic!("lazy op must return a promise");
    };
    assert!(core.runtime().resolutions.is_empty());

    let ready_id = core.op_id("ready_value").expect("ready_value");
    let OpOutcome::Promise(ready_promise) =
        core.invoke(ready_id, vec![]).expect("ready invoke")
    else {
        panic!("async op must return a promise");
    };
    assert_eq!(
        core.runtime().resolutions,
        vec![(ready_promise, OpValue::Text("ready".into()))]
    );

    let delayed_id = core.op_id("delayed_add").expect("delayed_add");
    let OpOutcome::Promise(delayed_promise) = core
        .invoke(
            delayed_id,
            vec![OpValue::Number(4.0), OpValue::Number(6.0)],
        )
        .expect("delayed invoke")
    else {
        panic!("async op must return a promise");
    };
    assert!(
        !core
            .runtime()
            .resolutions
            .iter()
            .any(|(id, _)| *id == delayed_promise)
    );

    assert_eq!(core.run_until_idle().await.expect("loop"), LoopExit::Idle);
    let resolutions = &core.runtime().resolutions;
    assert!(resolutions.contains(&(lazy_promise, OpValue::Bool(true))));
    assert!(resolutions.contains(&(delayed_promise, OpValue::Number(10.0))));
}

#[tokio::test]
async fn rejects_promise_when_async_op_returns_error() {
    let mut core = test_core();
    let extension = Extension::new("errors").op(OpDecl::async_op("fail", failing_op));
    core.register_extension(extension).expect("registration");

    let fail_id = core.op_id("fail").expect("fail");
    let OpOutcome::Promise(promise) = core.invoke(fail_id, vec![]).expect("invoke") else {
        panic!("async op must return a promise");
    };

    assert_eq!(core.run_until_idle().await.expect("loop"), LoopExit::Idle);
    assert!(core.runtime().resolutions.is_empty());
    assert_eq!(
        core.runtime().rejections,
        vec![(promise, OpError::named("TypeError", "boom"))]
    );
}

#[tokio::test]
async fn drains_jobs_and_terminates_when_idle() {
    let mut core = test_core();
    core.runtime_mut().queued_jobs = 3;

    assert_eq!(core.run_until_idle().await.expect("loop"), LoopExit::Idle);
    assert_eq!(core.runtime().job_drains, [3, 0]);

    assert_eq!(core.run_until_idle().await.expect("idle loop"), LoopExit::Idle);
    assert_eq!(core.runtime().job_drains, [3, 0, 0]);
}

#[tokio::test]
async fn unrefed_promises_do_not_keep_loop_alive() {
    let mut core = test_core();
    let extension = Extension::new("delay").op(OpDecl::async_op("delayed", delayed_value));
    core.register_extension(extension).expect("registration");

    let delayed_id = core.op_id("delayed").expect("delayed");
    let OpOutcome::Promise(promise) = core.invoke(delayed_id, vec![]).expect("invoke") else {
        panic!("async op must return a promise");
    };

    core.unref_promise(promise).expect("unref");
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("an unrefed op must not keep the loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert!(core.runtime().resolutions.is_empty());

    core.ref_promise(promise).expect("ref");
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("a refed op must settle")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.runtime().resolutions,
        vec![(promise, OpValue::Text("done".into()))]
    );
    assert!(matches!(
        core.ref_promise(promise),
        Err(CoreError::UnknownPromise(id)) if id == promise
    ));
}

#[tokio::test]
async fn exit_request_terminates_loop_despite_refed_op() {
    let mut core = test_core();
    let extension = Extension::new("slow").op(OpDecl::async_op("never", never_value));
    core.register_extension(extension).expect("registration");

    let never_id = core.op_id("never").expect("never");
    let OpOutcome::Promise(_) = core.invoke(never_id, vec![]).expect("invoke") else {
        panic!("async op must return a promise");
    };

    core.request_exit(7);
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("exit must not wait for a pending op")
        .expect("loop");
    assert_eq!(exit, LoopExit::Exit(7));
    assert!(core.runtime().resolutions.is_empty());
}
