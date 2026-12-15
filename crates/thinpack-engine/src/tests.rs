use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::{
    CoreError, DispatchError, EngineBackend, EngineError, ExceptionInfo, Extension, InstalledOp,
    LoopExit, ModuleId, ModuleStatus, OpDecl, OpError, OpFuture, OpId, OpMode, OpOutcome, OpState,
    OpValue, PromiseId, ResourceId, RuntimeCore, Turn,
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

#[derive(Debug, Clone)]
struct MockTimer {
    label: &'static str,
    deadline: Instant,
    refed: bool,
    jobs_after: usize,
}

#[derive(Debug, Clone)]
struct MockImmediate {
    label: &'static str,
    refed: bool,
    jobs_after: usize,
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
    install_failure: Option<(usize, MockError)>,
    timers: Vec<MockTimer>,
    immediates: VecDeque<MockImmediate>,
    callback_events: Vec<&'static str>,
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
            install_failure: None,
            timers: Vec::new(),
            immediates: VecDeque::new(),
            callback_events: Vec::new(),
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

    fn install_ops(
        &mut self,
        runtime: &mut Self::Runtime,
        bindings: &[InstalledOp],
    ) -> Result<(), Self::Error> {
        if let Some((index, _)) = &runtime.install_failure
            && *index < bindings.len()
        {
            let (_, error) = runtime.install_failure.take().expect("failure configured");
            return Err(error);
        }
        runtime.installed.extend_from_slice(bindings);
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

    fn next_timer_deadline(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<Option<Instant>, Self::Error> {
        Ok(runtime.timers.iter().map(|timer| timer.deadline).min())
    }

    fn has_refed_timers_or_immediates(
        &mut self,
        runtime: &mut Self::Runtime,
    ) -> Result<bool, Self::Error> {
        Ok(runtime.timers.iter().any(|timer| timer.refed)
            || runtime.immediates.iter().any(|immediate| immediate.refed))
    }

    fn run_due_timer(
        &mut self,
        runtime: &mut Self::Runtime,
        now: Instant,
    ) -> Result<bool, Self::Error> {
        let Some(index) = runtime
            .timers
            .iter()
            .enumerate()
            .filter(|(_, timer)| timer.deadline <= now)
            .min_by_key(|(index, timer)| (timer.deadline, *index))
            .map(|(index, _)| index)
        else {
            return Ok(false);
        };
        let timer = runtime.timers.remove(index);
        runtime.callback_events.push(timer.label);
        runtime.queued_jobs += timer.jobs_after;
        Ok(true)
    }

    fn run_immediate(&mut self, runtime: &mut Self::Runtime) -> Result<bool, Self::Error> {
        let Some(immediate) = runtime.immediates.pop_front() else {
            return Ok(false);
        };
        runtime.callback_events.push(immediate.label);
        runtime.queued_jobs += immediate.jobs_after;
        Ok(true)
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
    assert_eq!(core.op_id("add"), Some(add_id));
    assert!(core.op_id("extra").is_none());
    assert_eq!(core.op_decl(OpId(99)).map(|decl| decl.name()), None);
}

#[test]
fn rolls_back_extension_metadata_when_backend_install_fails_mid_batch() {
    let mut core = test_core();
    core.register_extension(Extension::new("base").op(OpDecl::sync("base_add", sync_add)))
        .expect("base registration");

    core.runtime_mut().install_failure = Some((1, MockError::new("install failed mid-batch")));
    let failing = Extension::new("failing")
        .op(OpDecl::sync("first", sync_add))
        .op(OpDecl::sync("second", sync_add))
        .op(OpDecl::sync("third", sync_add));
    let error = core.register_extension(failing.clone()).unwrap_err();
    assert!(matches!(
        &error,
        CoreError::Backend(MockError {
            message: "install failed mid-batch",
            exception: None,
        })
    ));
    assert_eq!(error.exception(), None);

    assert_eq!(core.op_id("base_add"), Some(OpId(0)));
    for name in ["first", "second", "third"] {
        assert_eq!(core.op_id(name), None, "{name} must not be registered");
    }
    assert_eq!(core.op_decl(OpId(1)).map(|decl| decl.name()), None);
    assert_eq!(core.op_decl(OpId(2)).map(|decl| decl.name()), None);
    assert_eq!(core.op_decl(OpId(3)).map(|decl| decl.name()), None);
    assert!(matches!(
        core.invoke(OpId(1), vec![OpValue::Number(1.0), OpValue::Number(2.0)]),
        Err(CoreError::UnknownOp(OpId(1)))
    ));
    assert!(matches!(
        core.invoke(OpId(0), vec![OpValue::Number(2.0), OpValue::Number(3.0)])
            .expect("base op still dispatchable"),
        OpOutcome::Value(OpValue::Number(5.0))
    ));
    assert_eq!(
        core.runtime()
            .installed
            .iter()
            .map(InstalledOp::name)
            .collect::<Vec<_>>(),
        vec!["base_add"]
    );

    let duplicate = Extension::new("duplicate")
        .op(OpDecl::sync("first", sync_add))
        .op(OpDecl::sync("base_add", sync_add));
    let error = core.register_extension(duplicate).unwrap_err();
    assert!(matches!(error, CoreError::DuplicateOp("base_add")));
    assert_eq!(core.op_id("first"), None);
    assert_eq!(core.runtime().installed.len(), 1);

    core.register_extension(failing)
        .expect("retry registration");
    assert_eq!(core.op_id("first"), Some(OpId(1)));
    assert_eq!(core.op_id("second"), Some(OpId(2)));
    assert_eq!(core.op_id("third"), Some(OpId(3)));
    assert_eq!(
        core.invoke(OpId(2), vec![OpValue::Number(4.0), OpValue::Number(6.0)])
            .expect("retried op dispatch"),
        OpOutcome::Value(OpValue::Number(10.0))
    );
    assert_eq!(
        core.runtime()
            .installed
            .iter()
            .map(InstalledOp::name)
            .collect::<Vec<_>>(),
        vec!["base_add", "first", "second", "third"]
    );
}

#[tokio::test]
async fn dispatcher_lifecycle_methods_update_shared_core_state() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("ops")
            .op(OpDecl::async_op("delayed", delayed_value))
            .op(OpDecl::async_op("guarded_never", guarded_never)),
    )
    .expect("registration");
    let dispatcher = core
        .runtime()
        .installed
        .first()
        .expect("installed op")
        .dispatcher()
        .clone();

    assert!(!dispatcher.cancel_promise(PromiseId(99)));
    assert!(!dispatcher.ref_promise(PromiseId(99)));
    assert!(!dispatcher.unref_promise(PromiseId(99)));

    let delayed_id = core.op_id("delayed").expect("delayed");
    let OpOutcome::Promise(delayed) = core.invoke(delayed_id, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };
    assert!(dispatcher.unref_promise(delayed));
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("an unrefed promise must not keep the loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(core.take_promise_result(delayed), None);
    assert!(dispatcher.ref_promise(delayed));
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("a refed promise must settle")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(delayed),
        Some(Ok(OpValue::Text("done".into())))
    );
    assert!(!dispatcher.ref_promise(delayed));
    assert!(!dispatcher.unref_promise(delayed));

    let flag = install_drop_flag();
    let guarded_id = core.op_id("guarded_never").expect("guarded_never");
    let OpOutcome::Promise(canceled) = core.invoke(guarded_id, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };
    assert!(dispatcher.cancel_promise(canceled));
    assert!(flag.get(), "dispatcher cancellation must drop the future");
    assert!(!dispatcher.cancel_promise(canceled));
    assert_eq!(
        core.runtime().rejections.len(),
        0,
        "dispatcher cancellation queues settlement until the core flushes backend calls"
    );

    core.runtime_mut().eval_result = OpValue::Void;
    core.evaluate("0").expect("backend call flush");
    let abort = OpError::named("AbortError", "The operation was aborted");
    assert_eq!(core.take_promise_result(canceled), Some(Err(abort.clone())));
    assert_eq!(core.runtime().rejections, vec![(canceled, abort)]);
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
    assert_eq!(core.runtime().resolutions.len(), 0);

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
    assert_eq!(core.runtime().resolutions.len(), 0);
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
    assert_eq!(core.runtime().resolutions.len(), 0);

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
    assert_eq!(core.runtime().resolutions.len(), 0);
}

#[tokio::test]
async fn runs_due_timers_and_immediates_and_drains_jobs_between_callbacks() {
    let mut core = test_core();
    let now = Instant::now();
    core.runtime_mut().timers.push(MockTimer {
        label: "timer:first",
        deadline: now,
        refed: true,
        jobs_after: 1,
    });
    core.runtime_mut().timers.push(MockTimer {
        label: "timer:second",
        deadline: now,
        refed: true,
        jobs_after: 2,
    });
    core.runtime_mut().immediates.push_back(MockImmediate {
        label: "immediate:first",
        refed: true,
        jobs_after: 0,
    });

    assert_eq!(core.turn().await.expect("first timer turn"), Turn::Work);
    assert_eq!(core.runtime().callback_events, ["timer:first"]);
    assert_eq!(core.runtime().job_drains, [0, 1]);

    assert_eq!(core.turn().await.expect("second timer turn"), Turn::Work);
    assert_eq!(
        core.runtime().callback_events,
        ["timer:first", "timer:second"]
    );
    assert_eq!(core.runtime().job_drains, [0, 1, 0, 2]);

    assert_eq!(core.turn().await.expect("immediate turn"), Turn::Work);
    assert_eq!(
        core.runtime().callback_events,
        ["timer:first", "timer:second", "immediate:first"]
    );
    assert_eq!(core.runtime().job_drains, [0, 1, 0, 2, 0, 0]);

    assert_eq!(core.turn().await.expect("idle turn"), Turn::Idle);
    assert_eq!(core.runtime().job_drains, [0, 1, 0, 2, 0, 0, 0]);
}

#[tokio::test]
async fn waits_for_next_timer_deadline_before_running_callback() {
    let mut core = test_core();
    core.runtime_mut().timers.push(MockTimer {
        label: "timer:later",
        deadline: Instant::now() + Duration::from_millis(30),
        refed: true,
        jobs_after: 0,
    });

    assert!(
        tokio::time::timeout(Duration::from_millis(5), core.turn())
            .await
            .is_err(),
        "a refed future timer must keep the turn waiting instead of reporting idle"
    );
    assert_eq!(core.runtime().callback_events.len(), 0);
    assert_eq!(
        core.runtime().job_drains,
        [0],
        "the cancelled turn drained jobs once before waiting"
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("timer wait timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(core.runtime().callback_events, ["timer:later"]);
}

#[tokio::test]
async fn unrefed_timers_and_immediates_do_not_hold_loop_open() {
    let mut core = test_core();
    let now = Instant::now();
    core.runtime_mut().timers.push(MockTimer {
        label: "timer:unrefed",
        deadline: now,
        refed: false,
        jobs_after: 1,
    });
    core.runtime_mut().immediates.push_back(MockImmediate {
        label: "immediate:unrefed",
        refed: false,
        jobs_after: 0,
    });

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("unrefed handles must not keep the loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(core.runtime().callback_events.len(), 0);

    core.runtime_mut().timers[0].refed = true;
    assert_eq!(core.turn().await.expect("refed timer turn"), Turn::Work);
    assert_eq!(core.runtime().callback_events, ["timer:unrefed"]);

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("unrefed immediate must not keep the loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(core.runtime().callback_events, ["timer:unrefed"]);

    core.runtime_mut().immediates[0].refed = true;
    assert_eq!(core.turn().await.expect("refed immediate turn"), Turn::Work);
    assert_eq!(
        core.runtime().callback_events,
        ["timer:unrefed", "immediate:unrefed"]
    );
    assert_eq!(core.turn().await.expect("idle turn"), Turn::Idle);
}

#[tokio::test]
async fn runs_due_unrefed_timer_while_refed_promise_waits_and_races_deadlines() {
    let mut core = test_core();
    core.register_extension(Extension::new("ops").op(OpDecl::async_op("delayed", delayed_value)))
        .expect("registration");
    let delayed_id = core.op_id("delayed").expect("delayed");
    let OpOutcome::Promise(promise) = core.invoke(delayed_id, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };

    let now = Instant::now();
    core.runtime_mut().timers.push(MockTimer {
        label: "timer:due_unrefed",
        deadline: now,
        refed: false,
        jobs_after: 0,
    });
    core.runtime_mut().timers.push(MockTimer {
        label: "timer:later_unrefed",
        deadline: now + Duration::from_millis(5),
        refed: false,
        jobs_after: 0,
    });

    assert_eq!(core.turn().await.expect("due timer turn"), Turn::Work);
    assert_eq!(core.runtime().callback_events, ["timer:due_unrefed"]);
    assert_eq!(core.runtime().resolutions.len(), 0);

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.runtime().callback_events,
        ["timer:due_unrefed", "timer:later_unrefed"]
    );
    assert_eq!(
        core.runtime().resolutions,
        vec![(promise, OpValue::Text("done".into()))]
    );
}

#[tokio::test]
async fn pending_op_settlement_wins_race_with_later_refed_timer() {
    let mut core = test_core();
    core.register_extension(Extension::new("ops").op(OpDecl::async_op("delayed_add", delayed_add)))
        .expect("registration");
    let delayed_id = core.op_id("delayed_add").expect("delayed_add");
    let OpOutcome::Promise(promise) = core
        .invoke(delayed_id, vec![OpValue::Number(2.0), OpValue::Number(3.0)])
        .expect("invoke")
    else {
        panic!("async op must return a promise");
    };
    core.runtime_mut().timers.push(MockTimer {
        label: "timer:later",
        deadline: Instant::now() + Duration::from_millis(15),
        refed: true,
        jobs_after: 0,
    });

    assert_eq!(core.turn().await.expect("op settlement turn"), Turn::Work);
    assert_eq!(
        core.runtime().resolutions,
        vec![(promise, OpValue::Number(5.0))]
    );
    assert_eq!(core.runtime().callback_events.len(), 0);

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(core.runtime().callback_events, ["timer:later"]);
}

#[tokio::test]
async fn exit_request_precedes_due_timers_and_immediates() {
    let mut core = test_core();
    core.runtime_mut().timers.push(MockTimer {
        label: "timer:never",
        deadline: Instant::now(),
        refed: true,
        jobs_after: 0,
    });
    core.runtime_mut().immediates.push_back(MockImmediate {
        label: "immediate:never",
        refed: true,
        jobs_after: 0,
    });
    core.runtime_mut().queued_jobs = 1;
    core.request_exit(9);

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("exit must not wait for due callbacks")
        .expect("loop");
    assert_eq!(exit, LoopExit::Exit(9));
    assert_eq!(core.runtime().callback_events.len(), 0);
    assert_eq!(core.runtime().job_drains.len(), 0);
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
    assert_eq!(core.runtime().module_registrations.len(), 0);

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
    assert_eq!(core.runtime().module_evaluations.len(), 0);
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

#[derive(Debug, PartialEq)]
struct Counter {
    value: u32,
}

#[derive(Debug)]
struct TestResources {
    tracked: ResourceId,
    lazy: ResourceId,
}

#[derive(Debug)]
struct TrackedResource {
    value: u32,
    drop_flag: Rc<Cell<bool>>,
}

impl Drop for TrackedResource {
    fn drop(&mut self) {
        self.drop_flag.set(true);
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the test op accepts small non-negative integer deltas"
)]
fn state_sync_increment(state: &mut OpState, args: &[OpValue]) -> OpValue {
    let Some(ResourceId(counter_id)) = state.get::<ResourceId>().copied() else {
        return OpValue::Error(OpError::new("counter id is not configured"));
    };
    let Some(counter) = state.get_resource_mut::<Counter>(ResourceId(counter_id)) else {
        return OpValue::Error(OpError::new("counter resource is missing"));
    };
    let delta = match args {
        [OpValue::Number(delta)] => *delta,
        _ => return OpValue::Error(OpError::named("TypeError", "expected one number")),
    };
    counter.value += delta as u32;
    OpValue::Number(f64::from(counter.value))
}

fn state_async_take_tracked(state: &mut OpState, _args: Vec<OpValue>) -> OpFuture {
    let tracked_id = state
        .get::<TestResources>()
        .map(|resources| resources.tracked)
        .expect("test resources must be configured");
    let tracked = state
        .take_resource::<TrackedResource>(tracked_id)
        .expect("tracked resource must be present");
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let value = tracked.value;
        drop(tracked);
        OpValue::Number(f64::from(value))
    })
}

fn state_lazy_take_resource(state: &mut OpState, _args: Vec<OpValue>) -> OpFuture {
    let lazy_id = state
        .get::<TestResources>()
        .map(|resources| resources.lazy)
        .expect("test resources must be configured");
    let resource = state
        .take_resource::<TrackedResource>(lazy_id)
        .expect("lazy resource must be present");
    Box::pin(async move {
        let value = resource.value;
        drop(resource);
        OpValue::Number(f64::from(value))
    })
}

fn state_async_never_with_state(state: &mut OpState, _args: Vec<OpValue>) -> OpFuture {
    let tracked_id = state
        .get::<TestResources>()
        .map(|resources| resources.tracked)
        .expect("test resources must be configured");
    let tracked = state
        .take_resource::<TrackedResource>(tracked_id)
        .expect("tracked resource must be present");
    Box::pin(async move {
        let _tracked = tracked;
        tokio::time::sleep(Duration::from_secs(60)).await;
        OpValue::Void
    })
}

fn echo_rich_value(args: &[OpValue]) -> OpValue {
    match args {
        [
            value @ (OpValue::Null
            | OpValue::BigInt(_)
            | OpValue::ArrayBuffer(_)
            | OpValue::Bytes(_)),
        ] => value.clone(),
        _ => OpValue::Error(OpError::named("TypeError", "unexpected value")),
    }
}

fn ready_array_buffer(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::ArrayBuffer(vec![1, 2, 3, 4]) })
}

#[test]
fn host_accesses_op_state_resources_and_extension_data() {
    let mut core = test_core();
    let counter_id = core.op_state_mut().insert_resource(Counter { value: 4 });
    assert_eq!(counter_id, ResourceId(0));
    core.op_state_mut().put(counter_id);
    core.op_state_mut().put("metadata".to_owned());

    {
        let mut state = core.op_state_mut();
        assert_eq!(
            state.get_resource::<Counter>(counter_id).map(|c| c.value),
            Some(4)
        );
        state
            .get_resource_mut::<Counter>(counter_id)
            .expect("counter")
            .value = 9;
        assert!(state.contains_resource(counter_id));
    }
    {
        let state = core.op_state();
        assert_eq!(
            state.get_resource::<Counter>(counter_id).map(|c| c.value),
            Some(9)
        );
        assert_eq!(state.get::<String>().map(String::as_str), Some("metadata"));
        assert_eq!(state.get::<ResourceId>(), Some(&counter_id));
        assert!(!state.contains_resource(ResourceId(99)));
    }
    assert_eq!(
        core.op_state_mut().take_resource::<Counter>(ResourceId(99)),
        None
    );
    assert_eq!(
        core.op_state_mut()
            .take_resource::<Counter>(counter_id)
            .map(|c| c.value),
        Some(9)
    );
    assert!(!core.op_state().contains_resource(counter_id));
    assert_eq!(
        core.op_state_mut().take::<String>().as_deref(),
        Some("metadata")
    );
    assert!(core.op_state().get::<String>().is_none());
    assert_eq!(core.op_state_mut().take::<ResourceId>(), Some(counter_id));
}

#[test]
fn dispatches_state_aware_sync_op_from_host_and_callback() {
    let mut core = test_core();
    let extension = Extension::new("state")
        .op(OpDecl::sync_with_state("increment", state_sync_increment))
        .op(OpDecl::async_op_with_state(
            "take_tracked",
            state_async_take_tracked,
        ))
        .op(OpDecl::lazy_async_with_state(
            "take_lazy",
            state_lazy_take_resource,
        ));
    core.register_extension(extension).expect("registration");

    let increment_id = core.op_id("increment").expect("increment");
    assert_eq!(
        core.op_decl(increment_id).expect("decl").mode(),
        OpMode::Sync
    );
    assert_eq!(
        core.op_decl(core.op_id("take_tracked").expect("id"))
            .expect("decl")
            .mode(),
        OpMode::Async
    );
    assert_eq!(
        core.op_decl(core.op_id("take_lazy").expect("id"))
            .expect("decl")
            .mode(),
        OpMode::Lazy
    );

    let counter_id = core.op_state_mut().insert_resource(Counter { value: 10 });
    core.op_state_mut().put(counter_id);

    assert_eq!(
        core.invoke(increment_id, vec![OpValue::Number(5.0)])
            .expect("host invoke"),
        OpOutcome::Value(OpValue::Number(15.0))
    );
    assert_eq!(
        core.op_state()
            .get_resource::<Counter>(counter_id)
            .map(|counter| counter.value),
        Some(15)
    );

    core.runtime_mut()
        .callback_dispatch
        .push_back(("increment".to_owned(), vec![OpValue::Number(3.0)]));
    core.runtime_mut().eval_result = OpValue::Number(18.0);
    assert_eq!(
        core.evaluate("__thinpack.ops.increment(3)").expect("eval"),
        OpValue::Number(18.0)
    );
    assert_eq!(
        core.runtime().callback_outcomes,
        vec![Ok(OpOutcome::Value(OpValue::Number(18.0)))]
    );
    assert_eq!(
        core.op_state()
            .get_resource::<Counter>(counter_id)
            .map(|counter| counter.value),
        Some(18)
    );
}

#[tokio::test]
async fn state_aware_async_and_lazy_ops_move_resources_into_futures() {
    let mut core = test_core();
    let extension = Extension::new("state")
        .op(OpDecl::async_op_with_state(
            "take_tracked",
            state_async_take_tracked,
        ))
        .op(OpDecl::lazy_async_with_state(
            "take_lazy",
            state_lazy_take_resource,
        ));
    core.register_extension(extension).expect("registration");

    let tracked_flag = Rc::new(Cell::new(false));
    let lazy_flag = Rc::new(Cell::new(false));
    let tracked_id = core.op_state_mut().insert_resource(TrackedResource {
        value: 42,
        drop_flag: Rc::clone(&tracked_flag),
    });
    let lazy_id = core.op_state_mut().insert_resource(TrackedResource {
        value: 7,
        drop_flag: Rc::clone(&lazy_flag),
    });
    core.op_state_mut().put(TestResources {
        tracked: tracked_id,
        lazy: lazy_id,
    });

    let tracked_op = core.op_id("take_tracked").expect("take_tracked");
    let OpOutcome::Promise(tracked_promise) = core.invoke(tracked_op, Vec::new()).expect("invoke")
    else {
        panic!("state-aware async op must return a promise");
    };
    assert!(
        !core.op_state().contains_resource(tracked_id),
        "resource must move out of op state when the future starts"
    );
    assert!(!tracked_flag.get());

    let lazy_op = core.op_id("take_lazy").expect("take_lazy");
    let OpOutcome::Promise(lazy_promise) = core.invoke(lazy_op, Vec::new()).expect("invoke") else {
        panic!("state-aware lazy op must return a promise");
    };
    assert!(
        !core.op_state().contains_resource(lazy_id),
        "resource must move out of op state when the lazy future is created"
    );
    assert!(
        !lazy_flag.get(),
        "lazy future must not be polled during dispatch"
    );
    assert_eq!(core.runtime().resolutions.len(), 0);

    assert_eq!(core.run_until_idle().await.expect("loop"), LoopExit::Idle);
    assert!(tracked_flag.get());
    assert!(lazy_flag.get());
    assert_eq!(
        core.take_promise_result(tracked_promise),
        Some(Ok(OpValue::Number(42.0)))
    );
    assert_eq!(
        core.take_promise_result(lazy_promise),
        Some(Ok(OpValue::Number(7.0)))
    );
    assert_eq!(core.op_state().resource_table().len(), 0);
}

#[tokio::test]
async fn canceling_state_aware_op_drops_moved_resource() {
    let mut core = test_core();
    let extension = Extension::new("state").op(OpDecl::async_op_with_state(
        "never",
        state_async_never_with_state,
    ));
    core.register_extension(extension).expect("registration");

    let flag = Rc::new(Cell::new(false));
    let tracked_id = core.op_state_mut().insert_resource(TrackedResource {
        value: 1,
        drop_flag: Rc::clone(&flag),
    });
    core.op_state_mut().put(TestResources {
        tracked: tracked_id,
        lazy: tracked_id,
    });

    let never_id = core.op_id("never").expect("never");
    let OpOutcome::Promise(promise) = core.invoke(never_id, Vec::new()).expect("invoke") else {
        panic!("state-aware async op must return a promise");
    };
    assert!(!flag.get());
    assert!(!core.op_state().contains_resource(tracked_id));

    core.cancel_promise(promise).expect("cancel");
    assert!(
        flag.get(),
        "canceling must drop the resource moved into the future"
    );
    assert_eq!(
        core.take_promise_result(promise),
        Some(Err(OpError::named(
            "AbortError",
            "The operation was aborted"
        )))
    );
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("canceled promise must not keep loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
}

#[tokio::test]
async fn carries_null_bigint_and_array_buffer_values() {
    assert_ne!(OpValue::Null, OpValue::Void);
    let mut core = test_core();
    let extension = Extension::new("rich")
        .op(OpDecl::sync("echo_rich", echo_rich_value))
        .op(OpDecl::async_op("ready_array_buffer", ready_array_buffer));
    core.register_extension(extension).expect("registration");

    let echo_id = core.op_id("echo_rich").expect("echo_rich");
    for value in [
        OpValue::Null,
        OpValue::BigInt("123456789012345678901234567890".to_owned()),
        OpValue::BigInt("-999999999999999999999999999999".to_owned()),
        OpValue::ArrayBuffer(vec![1, 2, 3]),
        OpValue::Bytes(vec![4, 5]),
    ] {
        assert_eq!(
            core.invoke(echo_id, vec![value.clone()]).expect("invoke"),
            OpOutcome::Value(value)
        );
    }

    core.runtime_mut().eval_result = OpValue::Null;
    assert_eq!(core.evaluate("null").expect("eval null"), OpValue::Null);
    core.runtime_mut().eval_result =
        OpValue::BigInt("340282366920938463463374607431768211456".into());
    assert_eq!(
        core.evaluate("2n ** 128n").expect("eval bigint"),
        OpValue::BigInt("340282366920938463463374607431768211456".into())
    );
    core.runtime_mut().eval_result = OpValue::ArrayBuffer(vec![9, 8]);
    assert_eq!(
        core.evaluate("new ArrayBuffer(2)").expect("eval buffer"),
        OpValue::ArrayBuffer(vec![9, 8])
    );

    let ready_id = core.op_id("ready_array_buffer").expect("ready");
    let OpOutcome::Promise(promise) = core.invoke(ready_id, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };
    assert_eq!(core.run_until_idle().await.expect("loop"), LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(promise),
        Some(Ok(OpValue::ArrayBuffer(vec![1, 2, 3, 4])))
    );
}
