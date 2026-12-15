use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::time::Duration;

use crate::{
    CoreError, DispatchError, EngineBackend, EngineError, ExceptionInfo, Extension, InstalledOp,
    LoopExit, ModuleId, ModuleStatus, OpDecl, OpError, OpFuture, OpId, OpMode, OpOutcome, OpValue,
    PromiseId, RuntimeCore, Turn,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct MockError {
    message: &'static str,
    exception: Option<ExceptionInfo>,
}

impl MockError {
    fn new(message: &'static str) -> Self {
        Self {
            message,
            exception: None,
        }
    }

    fn with_exception(exception: ExceptionInfo) -> Self {
        Self {
            message: "structured backend error",
            exception: Some(exception),
        }
    }
}

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.exception {
            Some(exception) => write!(f, "{exception}"),
            None => f.write_str(self.message),
        }
    }
}

impl std::error::Error for MockError {}

impl EngineError for MockError {
    fn exception(&self) -> Option<&ExceptionInfo> {
        self.exception.as_ref()
    }
}

#[derive(Debug)]
struct MockRuntime {
    evaluated: Vec<String>,
    eval_result: OpValue,
    eval_error: Option<MockError>,
    resolutions: Vec<(PromiseId, OpValue)>,
    rejections: Vec<(PromiseId, OpError)>,
    queued_jobs: usize,
    job_drains: Vec<usize>,
    installed: Vec<InstalledOp>,
    callback_dispatch: VecDeque<(String, Vec<OpValue>)>,
    callback_outcomes: Vec<Result<OpOutcome, DispatchError>>,
    resolutions_seen_after_callback: Vec<usize>,
    unhandled_rejections: Vec<ExceptionInfo>,
    module_registrations: Vec<(String, String)>,
    module_evaluations: Vec<String>,
    module_statuses: HashMap<String, ModuleStatus>,
    module_error: Option<MockError>,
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
            installed: Vec::new(),
            callback_dispatch: VecDeque::new(),
            callback_outcomes: Vec::new(),
            resolutions_seen_after_callback: Vec::new(),
            unhandled_rejections: Vec::new(),
            module_registrations: Vec::new(),
            module_evaluations: Vec::new(),
            module_statuses: HashMap::new(),
            module_error: None,
        }
    }
}

impl MockRuntime {
    fn dispatch_callback(&mut self) {
        let Some((name, args)) = self.callback_dispatch.pop_front() else {
            return;
        };
        let op = self
            .installed
            .iter()
            .find(|op| op.name() == name)
            .cloned()
            .unwrap_or_else(|| panic!("op `{name}` was not installed"));
        let outcome = op.invoke(args);
        self.callback_outcomes.push(outcome);
        self.resolutions_seen_after_callback
            .push(self.resolutions.len());
    }
}

struct MockBackend;

impl EngineBackend for MockBackend {
    type Runtime = MockRuntime;
    type Error = MockError;

    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error> {
        Ok(MockRuntime::default())
    }

    fn install_op(
        &mut self,
        runtime: &mut Self::Runtime,
        binding: InstalledOp,
    ) -> Result<(), Self::Error> {
        runtime.installed.push(binding);
        Ok(())
    }

    fn eval_script(
        &mut self,
        runtime: &mut Self::Runtime,
        source: &str,
    ) -> Result<OpValue, Self::Error> {
        runtime.evaluated.push(source.to_owned());
        runtime.dispatch_callback();
        match runtime.eval_error.take() {
            Some(error) => Err(error),
            None => Ok(runtime.eval_result.clone()),
        }
    }

    fn register_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
        source: &str,
    ) -> Result<(), Self::Error> {
        if let Some(error) = runtime.module_error.take() {
            return Err(error);
        }
        runtime
            .module_registrations
            .push((specifier.to_owned(), source.to_owned()));
        runtime
            .module_statuses
            .insert(specifier.to_owned(), ModuleStatus::Pending);
        Ok(())
    }

    fn evaluate_module(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<(), Self::Error> {
        if let Some(error) = runtime.module_error.take() {
            return Err(error);
        }
        runtime.module_evaluations.push(specifier.to_owned());
        runtime
            .module_statuses
            .insert(specifier.to_owned(), ModuleStatus::Evaluated);
        Ok(())
    }

    fn module_status(
        &mut self,
        runtime: &mut Self::Runtime,
        specifier: &str,
    ) -> Result<ModuleStatus, Self::Error> {
        if let Some(error) = runtime.module_error.take() {
            return Err(error);
        }
        Ok(runtime
            .module_statuses
            .get(specifier)
            .cloned()
            .unwrap_or(ModuleStatus::Pending))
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
        if drained > 0 {
            runtime.dispatch_callback();
        }
        Ok(drained)
    }

    fn unhandled_rejections(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<Vec<ExceptionInfo>, Self::Error> {
        Ok(runtime.unhandled_rejections.clone())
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

thread_local! {
    static DROP_FLAG: RefCell<Option<Rc<Cell<bool>>>> = const { RefCell::new(None) };
}

struct DropGuard(Rc<Cell<bool>>);

impl Drop for DropGuard {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

fn install_drop_flag() -> Rc<Cell<bool>> {
    let flag = Rc::new(Cell::new(false));
    DROP_FLAG.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&flag)));
    flag
}

fn guarded_never(_args: Vec<OpValue>) -> OpFuture {
    let flag = DROP_FLAG.with(|slot| {
        slot.borrow_mut()
            .take()
            .expect("drop flag must be installed before invoking guarded_never")
    });
    let guard = DropGuard(flag);
    Box::pin(async move {
        let _guard = guard;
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
    assert_eq!(core.op_decl(OpId(99)).map(|decl| decl.name()), None);
}

#[test]
fn evaluates_scripts_and_surfaces_backend_errors() {
    let mut core = test_core();
    core.runtime_mut().eval_result = OpValue::Text("ok".to_owned());
    assert_eq!(
        core.evaluate("1 + 1").expect("eval"),
        OpValue::Text("ok".into())
    );

    core.runtime_mut().eval_error = Some(MockError::new("eval failed"));
    let error = core.evaluate("throw").unwrap_err();
    assert!(matches!(
        error,
        CoreError::Backend(MockError {
            message: "eval failed",
            exception: None,
        })
    ));
    assert_eq!(core.runtime().evaluated, ["1 + 1", "throw"]);
}

#[test]
fn exposes_structured_backend_exceptions_and_unhandled_rejections() {
    let mut core = test_core();
    let exception = ExceptionInfo::new("RangeError", "out of range", Some("at demo:1:1".into()));
    core.runtime_mut().eval_error = Some(MockError::with_exception(exception.clone()));

    let error = core
        .evaluate("throw new RangeError('out of range')")
        .unwrap_err();
    assert_eq!(error.exception(), Some(&exception));
    assert_eq!(
        error.to_string(),
        format!("engine backend error: {exception}")
    );

    core.runtime_mut().eval_error = Some(MockError::new("plain"));
    assert_eq!(core.evaluate("throw 1").unwrap_err().exception(), None);

    core.runtime_mut().unhandled_rejections = vec![exception.clone()];
    assert_eq!(
        core.unhandled_rejections().expect("snapshot"),
        vec![exception]
    );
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
    let OpOutcome::Promise(ready_promise) = core.invoke(ready_id, vec![]).expect("ready invoke")
    else {
        panic!("async op must return a promise");
    };
    assert_eq!(
        core.runtime().resolutions,
        vec![(ready_promise, OpValue::Text("ready".into()))]
    );

    let delayed_id = core.op_id("delayed_add").expect("delayed_add");
    let OpOutcome::Promise(delayed_promise) = core
        .invoke(delayed_id, vec![OpValue::Number(4.0), OpValue::Number(6.0)])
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

    assert_eq!(
        core.run_until_idle().await.expect("idle loop"),
        LoopExit::Idle
    );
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

#[test]
fn installs_ops_and_flushes_eager_dispatch_after_backend_call() {
    let mut core = test_core();
    let extension = Extension::new("ops")
        .op(OpDecl::async_op("ready_value", ready_value))
        .op(OpDecl::sync("add", sync_add));
    core.register_extension(extension).expect("registration");

    let installed: Vec<_> = core
        .runtime()
        .installed
        .iter()
        .map(|op| (op.id(), op.name(), op.mode()))
        .collect();
    assert_eq!(
        installed,
        vec![
            (OpId(0), "ready_value", OpMode::Async),
            (OpId(1), "add", OpMode::Sync),
        ]
    );

    core.runtime_mut()
        .callback_dispatch
        .push_back(("ready_value".to_owned(), Vec::new()));
    core.runtime_mut().eval_result = OpValue::Number(42.0);

    let value = core
        .evaluate("__thinpack.ops.ready_value()")
        .expect("evaluation");
    assert_eq!(value, OpValue::Number(42.0));
    assert_eq!(
        core.runtime().callback_outcomes,
        vec![Ok(OpOutcome::Promise(PromiseId(0)))]
    );
    assert_eq!(core.runtime().resolutions_seen_after_callback, [0]);
    assert_eq!(
        core.runtime().resolutions,
        vec![(PromiseId(0), OpValue::Text("ready".to_owned()))]
    );
    assert!(matches!(
        core.unref_promise(PromiseId(0)),
        Err(CoreError::UnknownPromise(id)) if id == PromiseId(0)
    ));
}

#[tokio::test]
async fn flushes_eager_dispatch_after_job_drain() {
    let mut core = test_core();
    let extension = Extension::new("ops").op(OpDecl::async_op("ready_value", ready_value));
    core.register_extension(extension).expect("registration");

    core.runtime_mut().queued_jobs = 1;
    core.runtime_mut()
        .callback_dispatch
        .push_back(("ready_value".to_owned(), Vec::new()));

    assert_eq!(core.turn().await.expect("turn"), Turn::Work);
    assert_eq!(
        core.runtime().callback_outcomes,
        vec![Ok(OpOutcome::Promise(PromiseId(0)))]
    );
    assert_eq!(core.runtime().resolutions_seen_after_callback, [0]);
    assert_eq!(
        core.runtime().resolutions,
        vec![(PromiseId(0), OpValue::Text("ready".to_owned()))]
    );
    assert_eq!(core.turn().await.expect("idle turn"), Turn::Idle);
}

#[tokio::test]
async fn tracks_host_promise_results_without_leaking_js_results() {
    let mut core = test_core();
    let extension = Extension::new("ops")
        .op(OpDecl::async_op("ready_value", ready_value))
        .op(OpDecl::async_op("fail", failing_op));
    core.register_extension(extension).expect("registration");

    let ready_id = core.op_id("ready_value").expect("ready_value");
    let OpOutcome::Promise(ready_promise) = core.invoke(ready_id, Vec::new()).expect("invoke")
    else {
        panic!("async op must return a promise");
    };
    assert_eq!(
        core.take_promise_result(ready_promise),
        Some(Ok(OpValue::Text("ready".into())))
    );
    assert_eq!(core.take_promise_result(ready_promise), None);
    assert!(matches!(
        core.cancel_promise(ready_promise),
        Err(CoreError::UnknownPromise(id)) if id == ready_promise
    ));

    let fail_id = core.op_id("fail").expect("fail");
    let OpOutcome::Promise(fail_promise) = core.invoke(fail_id, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };
    assert_eq!(core.take_promise_result(fail_promise), None);
    assert_eq!(core.run_until_idle().await.expect("loop"), LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(fail_promise),
        Some(Err(OpError::named("TypeError", "boom")))
    );
    assert_eq!(
        core.runtime().rejections,
        vec![(fail_promise, OpError::named("TypeError", "boom"))]
    );

    core.runtime_mut()
        .callback_dispatch
        .push_back(("ready_value".to_owned(), Vec::new()));
    assert_eq!(
        core.evaluate("__thinpack.ops.ready_value()")
            .expect("evaluation"),
        OpValue::Void
    );
    let js_promise = match core.runtime().callback_outcomes.as_slice() {
        [Ok(OpOutcome::Promise(id))] => *id,
        other => panic!("unexpected callback outcomes: {other:?}"),
    };
    assert_eq!(core.take_promise_result(js_promise), None);
    assert!(
        core.runtime()
            .resolutions
            .contains(&(js_promise, OpValue::Text("ready".into())))
    );
}

#[tokio::test]
async fn cancels_pending_op_drops_future_and_keeps_siblings_alive() {
    let mut core = test_core();
    let extension = Extension::new("ops")
        .op(OpDecl::async_op("guarded_never", guarded_never))
        .op(OpDecl::async_op("delayed", delayed_value));
    core.register_extension(extension).expect("registration");

    let flag = install_drop_flag();
    let guarded_id = core.op_id("guarded_never").expect("guarded_never");
    let OpOutcome::Promise(canceled) = core.invoke(guarded_id, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };
    assert!(!flag.get());
    assert_eq!(core.take_promise_result(canceled), None);

    let delayed_id = core.op_id("delayed").expect("delayed");
    let OpOutcome::Promise(sibling) = core.invoke(delayed_id, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };

    core.cancel_promise(canceled).expect("cancel");
    assert!(
        flag.get(),
        "canceling must drop the driver future synchronously"
    );
    let abort = OpError::named("AbortError", "The operation was aborted");
    assert_eq!(core.take_promise_result(canceled), Some(Err(abort.clone())));
    assert_eq!(core.take_promise_result(canceled), None);
    assert_eq!(core.runtime().rejections, vec![(canceled, abort)]);

    assert!(matches!(
        core.cancel_promise(canceled),
        Err(CoreError::UnknownPromise(id)) if id == canceled
    ));
    assert!(matches!(
        core.cancel_promise(PromiseId(99)),
        Err(CoreError::UnknownPromise(id)) if id == PromiseId(99)
    ));

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop must not wait for a canceled promise")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(sibling),
        Some(Ok(OpValue::Text("done".into())))
    );
    assert_eq!(core.take_promise_result(canceled), None);
    assert_eq!(core.runtime().rejections.len(), 1);
    assert_eq!(
        core.runtime().resolutions,
        vec![(sibling, OpValue::Text("done".into()))]
    );
}

#[tokio::test]
async fn cancels_js_promise_without_leaking_host_result() {
    let mut core = test_core();
    let extension = Extension::new("ops").op(OpDecl::async_op("never", never_value));
    core.register_extension(extension).expect("registration");

    core.runtime_mut()
        .callback_dispatch
        .push_back(("never".to_owned(), Vec::new()));
    core.evaluate("__thinpack.ops.never()").expect("evaluation");
    let js_promise = match core.runtime().callback_outcomes.as_slice() {
        [Ok(OpOutcome::Promise(id))] => *id,
        other => panic!("unexpected callback outcomes: {other:?}"),
    };

    core.cancel_promise(js_promise).expect("cancel");
    assert_eq!(
        core.runtime().rejections,
        vec![(
            js_promise,
            OpError::named("AbortError", "The operation was aborted")
        )]
    );
    assert_eq!(core.take_promise_result(js_promise), None);

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("canceled promise must not keep the loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert!(matches!(
        core.cancel_promise(js_promise),
        Err(CoreError::UnknownPromise(id)) if id == js_promise
    ));
}

#[test]
fn registers_modules_idempotently_and_rejects_conflicting_sources() {
    let mut core = test_core();

    let main = core
        .register_module("app/main.js", "export const value = 1;")
        .expect("module registration");
    assert_eq!(main, ModuleId(0));
    assert_eq!(
        core.module_status(main).expect("pending status"),
        ModuleStatus::Pending
    );
    assert_eq!(
        core.runtime().module_registrations,
        vec![(
            "app/main.js".to_owned(),
            "export const value = 1;".to_owned()
        )]
    );

    let repeated = core
        .register_module("app/main.js", "export const value = 1;")
        .expect("idempotent registration");
    assert_eq!(repeated, main);
    assert_eq!(core.runtime().module_registrations.len(), 1);

    let error = core
        .register_module("app/main.js", "export const value = 2;")
        .unwrap_err();
    assert!(matches!(
        &error,
        CoreError::ConflictingModuleSource(specifier) if specifier == "app/main.js"
    ));
    assert_eq!(error.exception(), None);
    assert_eq!(
        error.to_string(),
        "module `app/main.js` is already registered with a different source"
    );
    assert_eq!(core.runtime().module_registrations.len(), 1);
    assert_eq!(
        core.module_status(main).expect("status"),
        ModuleStatus::Pending
    );

    let dependency = core
        .register_module("app/dep.js", "export const dependency = true;")
        .expect("dependency registration");
    assert_eq!(dependency, ModuleId(1));

    assert!(matches!(
        core.module_status(ModuleId(99)),
        Err(CoreError::UnknownModule(id)) if id == ModuleId(99)
    ));
}

#[test]
fn evaluates_modules_once_and_tracks_backend_status() {
    let mut core = test_core();
    let main = core
        .register_module("app/main.js", "export const value = 1;")
        .expect("registration");

    assert!(matches!(
        core.evaluate_module("missing.js"),
        Err(CoreError::UnknownModuleSpecifier(specifier)) if specifier == "missing.js"
    ));

    assert_eq!(
        core.evaluate_module("app/main.js")
            .expect("first evaluation"),
        main
    );
    assert_eq!(core.runtime().module_evaluations, ["app/main.js"]);
    assert_eq!(
        core.module_status(main).expect("evaluated status"),
        ModuleStatus::Evaluated
    );

    assert_eq!(
        core.evaluate_module("app/main.js")
            .expect("cached evaluation"),
        main
    );
    assert_eq!(
        core.runtime().module_evaluations,
        ["app/main.js"],
        "repeated evaluation must not re-enter the backend"
    );

    let exception = ExceptionInfo::new("TypeError", "module rejected", Some("at main:1:1".into()));
    core.runtime_mut().module_statuses.insert(
        "app/main.js".to_owned(),
        ModuleStatus::Rejected(exception.clone()),
    );
    assert_eq!(
        core.module_status(main).expect("rejected status"),
        ModuleStatus::Rejected(exception)
    );
}

#[test]
fn surfaces_module_backend_errors_without_committing_registration() {
    let mut core = test_core();
    core.runtime_mut().module_error = Some(MockError::new("module backend failed"));

    let error = core
        .register_module("app/fail.js", "export const value = 1;")
        .unwrap_err();
    assert!(matches!(
        &error,
        CoreError::Backend(MockError {
            message: "module backend failed",
            exception: None,
        })
    ));
    assert_eq!(error.exception(), None);
    assert!(core.runtime().module_registrations.is_empty());

    let id = core
        .register_module("app/fail.js", "export const value = 1;")
        .expect("registration after backend error");
    assert_eq!(id, ModuleId(0));

    core.runtime_mut().module_error = Some(MockError::new("evaluation failed"));
    assert!(matches!(
        core.evaluate_module("app/fail.js"),
        Err(CoreError::Backend(MockError {
            message: "evaluation failed",
            exception: None,
        }))
    ));
    assert!(core.runtime().module_evaluations.is_empty());
    assert_eq!(
        core.module_status(id).expect("still pending"),
        ModuleStatus::Pending
    );

    assert_eq!(
        core.evaluate_module("app/fail.js")
            .expect("retry evaluation"),
        id
    );
    assert_eq!(core.runtime().module_evaluations, ["app/fail.js"]);
}
