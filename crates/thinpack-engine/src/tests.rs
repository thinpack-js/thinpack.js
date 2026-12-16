use std::cell::Cell;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crate::OpValue::{Array, ArrayBuffer, BigInt, Bool, Bytes, Null, Number, Object, Text, Void};
use crate::{
    CoreError, DispatchError, EngineBackend, EngineError, ExceptionInfo, Extension, InstalledOp,
    LoopExit, ModuleError, ModuleId, ModuleLoader, ModuleSource, ModuleStatus, OpDecl, OpError,
    OpFuture, OpId, OpMode, OpOutcome, OpState, OpValue, PromiseId, ResolvedModule, ResourceId,
    ResourceTable, RuntimeCore, Turn,
};

type MockCore = RuntimeCore<MockBackend>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct MockError(&'static str, Option<Box<ExceptionInfo>>);

impl fmt::Display for MockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.1 {
            Some(exception) => write!(f, "{exception}"),
            None => f.write_str(self.0),
        }
    }
}

impl std::error::Error for MockError {}

impl EngineError for MockError {
    fn exception(&self) -> Option<&ExceptionInfo> {
        self.1.as_deref()
    }
}

#[derive(Debug, Clone)]
struct MockTimer(&'static str, Instant, bool, usize);

#[derive(Debug, Clone)]
struct MockImmediate(&'static str, bool, usize);

#[derive(Debug, Default)]
struct MockRuntime {
    evaluated: Vec<String>,
    eval_result: Option<OpValue>,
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
    module_loader_installed: bool,
    module_error: Option<MockError>,
    install_failure: Option<(usize, MockError)>,
    timers: Vec<MockTimer>,
    immediates: VecDeque<MockImmediate>,
    callback_events: Vec<&'static str>,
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
            .expect("op must be installed");
        self.callback_outcomes.push(op.invoke(args));
        self.resolutions_seen_after_callback
            .push(self.resolutions.len());
    }
}

struct MockBackend;

fn injected_error(slot: &mut Option<MockError>) -> Result<(), MockError> {
    slot.take().map_or(Ok(()), Err)
}

fn is_backend_error(error: &CoreError<MockError>, expected: &str) -> bool {
    match error {
        CoreError::Backend(MockError(message, None)) => *message == expected,
        _ => false,
    }
}

// Keep the repetitive mock backend plumbing compact; method bodies remain readable.
#[rustfmt::skip]
impl EngineBackend for MockBackend {
    type Runtime = MockRuntime;
    type Error = MockError;
    fn create_runtime(&mut self) -> Result<Self::Runtime, Self::Error> { Ok(MockRuntime::default()) }
    fn install_ops(&mut self, runtime: &mut Self::Runtime, bindings: &[InstalledOp]) -> Result<(), Self::Error> {
        if let Some((index, _)) = &runtime.install_failure && *index < bindings.len() {
            let (_, error) = runtime.install_failure.take().expect("failure configured");
            return Err(error);
        }
        runtime.installed.extend_from_slice(bindings);
        Ok(())
    }
    fn eval_script(&mut self, runtime: &mut Self::Runtime, source: &str) -> Result<OpValue, Self::Error> {
        runtime.evaluated.push(source.to_owned());
        runtime.dispatch_callback();
        injected_error(&mut runtime.eval_error)?;
        Ok(runtime.eval_result.clone().unwrap_or(Void))
    }
    fn register_module(&mut self, runtime: &mut Self::Runtime, specifier: &str, source: &str) -> Result<(), Self::Error> {
        injected_error(&mut runtime.module_error)?;
        runtime.module_registrations.push((specifier.to_owned(), source.to_owned()));
        runtime.module_statuses.insert(specifier.to_owned(), ModuleStatus::Pending);
        Ok(())
    }
    fn evaluate_module(&mut self, runtime: &mut Self::Runtime, specifier: &str) -> Result<(), Self::Error> {
        injected_error(&mut runtime.module_error)?;
        runtime.module_evaluations.push(specifier.to_owned());
        runtime.module_statuses.insert(specifier.to_owned(), ModuleStatus::Evaluated);
        Ok(())
    }
    fn module_status(&mut self, runtime: &mut Self::Runtime, specifier: &str) -> Result<ModuleStatus, Self::Error> {
        injected_error(&mut runtime.module_error)?;
        Ok(runtime.module_statuses.get(specifier).cloned().unwrap_or(ModuleStatus::Pending))
    }
    fn set_module_loader(&mut self, runtime: &mut Self::Runtime, _loader: Rc<dyn crate::ModuleLoader>) -> Result<(), Self::Error> {
        runtime.module_loader_installed = true;
        Ok(())
    }
    fn resolve_promise(&mut self, runtime: &mut Self::Runtime, promise: PromiseId, value: OpValue) -> Result<(), Self::Error> {
        runtime.resolutions.push((promise, value));
        Ok(())
    }
    fn reject_promise(&mut self, runtime: &mut Self::Runtime, promise: PromiseId, error: OpError) -> Result<(), Self::Error> {
        runtime.rejections.push((promise, error));
        Ok(())
    }
    fn drain_jobs(&mut self, runtime: &mut Self::Runtime) -> Result<usize, Self::Error> {
        let drained = std::mem::take(&mut runtime.queued_jobs);
        runtime.job_drains.push(drained);
        if drained > 0 { runtime.dispatch_callback(); }
        Ok(drained)
    }
    fn next_timer_deadline(&mut self, runtime: &mut Self::Runtime) -> Result<Option<Instant>, Self::Error> {
        Ok(runtime.timers.iter().map(|timer| timer.1).min())
    }
    fn has_refed_timers_or_immediates(&mut self, runtime: &mut Self::Runtime) -> Result<bool, Self::Error> {
        Ok(runtime.timers.iter().any(|timer| timer.2) || runtime.immediates.iter().any(|i| i.1))
    }
    fn run_due_timer(&mut self, runtime: &mut Self::Runtime, now: Instant) -> Result<bool, Self::Error> {
        let due = runtime.timers.iter().enumerate().filter(|(_, timer)| timer.1 <= now);
        let due = due.min_by_key(|(index, timer)| (timer.1, *index)).map(|(index, _)| index);
        let Some(index) = due else { return Ok(false); };
        let MockTimer(label, _, _, jobs) = runtime.timers.remove(index);
        runtime.callback_events.push(label);
        runtime.queued_jobs += jobs;
        Ok(true)
    }
    fn run_immediate(&mut self, runtime: &mut Self::Runtime) -> Result<bool, Self::Error> {
        let Some(MockImmediate(label, _, jobs)) = runtime.immediates.pop_front() else { return Ok(false); };
        runtime.callback_events.push(label);
        runtime.queued_jobs += jobs;
        Ok(true)
    }
    fn unhandled_rejections(&mut self, runtime: &mut Self::Runtime) -> Result<Vec<ExceptionInfo>, Self::Error> {
        Ok(runtime.unhandled_rejections.clone())
    }
}

fn test_core() -> MockCore {
    RuntimeCore::new(MockBackend).expect("mock runtime")
}

fn op_id(core: &MockCore, name: &str) -> OpId {
    core.op_id(name).expect("op is registered")
}

fn promise(outcome: &OpOutcome) -> PromiseId {
    let OpOutcome::Promise(id) = outcome else {
        panic!("expected promise, got {outcome:?}");
    };
    *id
}

fn invoke_promise(core: &mut MockCore, name: &str, args: Vec<OpValue>) -> PromiseId {
    promise(&core.invoke(op_id(core, name), args).expect("invoke"))
}

fn abort_error() -> OpError {
    OpError::named("AbortError", "The operation was aborted")
}

async fn idle(core: &mut MockCore) -> LoopExit {
    idle_within(core, Duration::from_secs(1)).await
}

async fn idle_within(core: &mut MockCore, limit: Duration) -> LoopExit {
    tokio::time::timeout(limit, core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop failed")
}

fn dispatch(core: &mut MockCore, name: &str, args: Vec<OpValue>) {
    core.runtime_mut()
        .callback_dispatch
        .push_back((name.to_owned(), args));
}

fn sync_add(args: &[OpValue]) -> OpValue {
    match args {
        [Number(a), Number(b)] => Number(a + b),
        _ => OpValue::error(OpError::new("add expects two numbers")),
    }
}

fn echo_one(args: &[OpValue]) -> OpValue {
    match args {
        [value] => value.clone(),
        _ => OpValue::error(OpError::named("TypeError", "expected one value")),
    }
}

fn delayed_add(args: Vec<OpValue>) -> OpFuture {
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        sync_add(&args)
    })
}

fn ready_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { Text("ready".into()) })
}

fn failing_op(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::task::yield_now().await;
        OpValue::error(OpError::named("TypeError", "boom"))
    })
}

fn delayed_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::time::sleep(Duration::from_millis(25)).await;
        Text("done".into())
    })
}

fn never_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Void
    })
}

#[derive(Debug, PartialEq)]
struct Counter {
    value: f64,
}

struct TrackedResource(u32, Rc<Cell<bool>>);

impl Drop for TrackedResource {
    fn drop(&mut self) {
        self.1.set(true);
    }
}

fn state_take(state: &mut OpState, _args: Vec<OpValue>) -> OpFuture {
    let id = *state.get::<ResourceId>().expect("tracked id");
    let tracked = state.take_resource::<TrackedResource>(id).expect("tracked");
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        let resource = tracked;
        Number(f64::from(resource.0))
    })
}

#[test]
fn registers_ops_atomically_and_rolls_back_backend_failures() {
    let mut core = test_core();
    let ext = Extension::new("math")
        .op(OpDecl::sync("add", sync_add))
        .op(OpDecl::async_op("delayed_add", delayed_add))
        .op(OpDecl::lazy_async("lazy_ready", ready_value));
    core.register_extension(ext).expect("register");
    let modes = [
        ("add", OpMode::Sync),
        ("delayed_add", OpMode::Async),
        ("lazy_ready", OpMode::Lazy),
    ];
    for (name, mode) in modes {
        assert_eq!(core.op_decl(op_id(&core, name)).expect("d").mode(), mode);
    }
    assert!(core.op_decl(OpId(99)).is_none());
    let duplicate = Extension::new("dup").op(OpDecl::sync("add", sync_add));
    let error = core.register_extension(duplicate).unwrap_err();
    assert!(matches!(error, CoreError::DuplicateOp("add")));
    core.runtime_mut().install_failure = Some((1, MockError("install failed", None)));
    let failing = || {
        Extension::new("fail")
            .op(OpDecl::sync("a", sync_add))
            .op(OpDecl::sync("b", sync_add))
            .op(OpDecl::sync("c", sync_add))
    };
    let error = core.register_extension(failing()).unwrap_err();
    assert_eq!(error.exception(), None);
    assert!(is_backend_error(&error, "install failed"));
    for name in ["a", "b", "c"] {
        assert!(core.op_id(name).is_none());
    }
    assert_eq!(core.runtime().installed.len(), 3);
    let unknown = core.invoke(OpId(3), vec![]);
    assert!(matches!(unknown, Err(CoreError::UnknownOp(OpId(3)))));
    core.register_extension(failing()).expect("retry");
    let ids = ["a", "b", "c"].map(|name| op_id(&core, name));
    assert_eq!(ids, [OpId(3), OpId(4), OpId(5)]);
    assert_eq!(core.runtime().installed.len(), 6);
}

#[test]
fn registers_extension_state_and_startup_scripts() {
    let mut core = test_core();
    let extension = Extension::new("startup")
        .op(OpDecl::sync("add", sync_add))
        .js_file(crate::ExtensionFileSource::new(
            "first.js",
            "globalThis.first = 1;",
        ))
        .js_file(crate::ExtensionFileSource::new_computed(
            "second.js",
            std::sync::Arc::from("globalThis.second = 2;"),
        ))
        .init_state(|state| {
            state.put(7_u32);
        });
    core.register_extension(extension).expect("register");
    assert_eq!(
        core.runtime().evaluated,
        ["globalThis.first = 1;", "globalThis.second = 2;"]
    );
    assert_eq!(*core.op_state().borrow::<u32>(), 7);
    assert_eq!(core.op_id("add"), Some(OpId(0)));
}

#[test]
fn rejects_undecodable_extension_sources_before_side_effects() {
    let mut core = test_core();
    let extension = Extension::new("broken")
        .op(OpDecl::sync("broken", sync_add))
        .js_file(crate::ExtensionFileSource::new_compressed(
            "broken.js",
            &[0, 1, 2, 3],
        ));
    assert!(matches!(
        core.register_extension(extension),
        Err(CoreError::Source(_))
    ));
    assert_eq!(core.op_id("broken"), None);
    assert_eq!(core.runtime().evaluated.len(), 0);
    assert_eq!(core.runtime().installed.len(), 0);
}

#[test]
fn evaluates_scripts_exceptions_and_unhandled_rejections() {
    let mut core = test_core();
    core.runtime_mut().eval_result = Some(Text("ok".into()));
    assert_eq!(core.evaluate("1+1").expect("eval"), Text("ok".into()));
    let ex = ExceptionInfo::new("RangeError", "out of range", Some("at demo:1:1".into()));
    core.runtime_mut().eval_error = Some(MockError(
        "structured backend error",
        Some(Box::new(ex.clone())),
    ));
    let error = core.evaluate("throw").unwrap_err();
    assert_eq!(error.exception(), Some(&ex));
    let rendered = format!("engine backend error: {ex}");
    assert_eq!(error.to_string(), rendered);
    core.runtime_mut().eval_error = Some(MockError("plain", None));
    let error = core.evaluate("throw 1").unwrap_err();
    assert!(is_backend_error(&error, "plain"));
    core.runtime_mut().unhandled_rejections = vec![ex.clone()];
    assert_eq!(core.unhandled_rejections().expect("snap"), [ex]);
    assert_eq!(core.runtime().evaluated.len(), 3);
}

#[tokio::test]
async fn dispatches_sync_async_lazy_and_tracks_host_results() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("ops")
            .op(OpDecl::sync("add", sync_add))
            .op(OpDecl::async_op("ready", ready_value))
            .op(OpDecl::lazy_async("lazy", ready_value))
            .op(OpDecl::async_op("delayed", delayed_add))
            .op(OpDecl::async_op("fail", failing_op)),
    )
    .expect("register");
    let sum = core
        .invoke(op_id(&core, "add"), vec![Number(2.0), Number(5.0)])
        .expect("sync");
    assert_eq!(sum, OpOutcome::Value(Number(7.0)));
    let lazy = invoke_promise(&mut core, "lazy", vec![]);
    let ready = invoke_promise(&mut core, "ready", vec![]);
    let text = Text("ready".into());
    assert_eq!(core.runtime().resolutions, [(ready, text.clone())]);
    assert_eq!(core.take_promise_result(ready), Some(Ok(text.clone())));
    assert_eq!(core.take_promise_result(ready), None);
    let delayed = invoke_promise(&mut core, "delayed", vec![Number(4.0), Number(6.0)]);
    let resolutions = &core.runtime().resolutions;
    assert!(!resolutions.iter().any(|(id, _)| *id == lazy));
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert!(core.runtime().resolutions.contains(&(lazy, text)));
    assert_eq!(core.take_promise_result(delayed), Some(Ok(Number(10.0))));
    let fail = invoke_promise(&mut core, "fail", vec![]);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    let boom = OpError::named("TypeError", "boom");
    let result = core.take_promise_result(fail);
    assert_eq!(result, Some(Err(boom.clone())));
    assert_eq!(core.runtime().rejections, [(fail, boom)]);
}

#[tokio::test]
async fn flushes_dispatched_settlements_only_after_backend_calls() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("ops")
            .op(OpDecl::async_op("ready", ready_value))
            .op(OpDecl::sync("add", sync_add)),
    )
    .expect("register");
    {
        let ops = &core.runtime().installed;
        let (first, second) = (&ops[0], &ops[1]);
        assert_eq!((first.id(), first.mode()), (OpId(0), OpMode::Async));
        assert_eq!((second.id(), second.mode()), (OpId(1), OpMode::Sync));
        let error = first.dispatcher().invoke(OpId(99), vec![]).unwrap_err();
        assert_eq!(error, DispatchError::UnknownOp(OpId(99)));
        assert_eq!(error.to_string(), "op 99 is not registered");
    }
    dispatch(&mut core, "ready", vec![]);
    core.runtime_mut().eval_result = Some(Number(42.0));
    assert_eq!(core.evaluate("ready()").expect("eval"), Number(42.0));
    let ready_text = Text("ready".into());
    {
        let runtime = core.runtime();
        assert_eq!(runtime.resolutions_seen_after_callback, [0]);
        assert_eq!(runtime.resolutions, [(PromiseId(0), ready_text)]);
    }
    assert_eq!(core.take_promise_result(PromiseId(0)), None);
    dispatch(&mut core, "ready", vec![]);
    core.runtime_mut().queued_jobs = 1;
    assert_eq!(core.turn().await.expect("turn"), Turn::Work);
    let runtime = core.runtime();
    assert_eq!(runtime.resolutions_seen_after_callback, [0, 1]);
    assert_eq!(runtime.resolutions.len(), 2);
}

#[tokio::test]
async fn dispatcher_ref_unref_and_cancellation_lifecycle() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("ops")
            .op(OpDecl::async_op("delayed", delayed_value))
            .op(OpDecl::async_op_with_state("never", state_take)),
    )
    .expect("register");
    let dispatcher = core.runtime().installed[0].dispatcher().clone();
    let delayed = invoke_promise(&mut core, "delayed", vec![]);
    assert!(dispatcher.unref_promise(delayed));
    let exit = idle_within(&mut core, Duration::from_millis(50)).await;
    assert_eq!(exit, LoopExit::Idle);
    assert!(dispatcher.ref_promise(delayed));
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    let done = Text("done".into());
    assert_eq!(core.take_promise_result(delayed), Some(Ok(done)));

    let flag = Rc::new(Cell::new(false));
    let resource = TrackedResource(1, Rc::clone(&flag));
    let id = core.op_state_mut().insert_resource(resource);
    core.op_state_mut().put(id);
    let canceled = invoke_promise(&mut core, "never", vec![]);
    assert!(!flag.get());
    assert!(dispatcher.cancel_promise(canceled));
    assert!(flag.get());
    assert_eq!(core.runtime().rejections, Vec::new());
    core.evaluate("0").expect("flush");
    assert_eq!(core.take_promise_result(canceled), Some(Err(abort_error())));
    assert_eq!(core.runtime().rejections, [(canceled, abort_error())]);
}

#[tokio::test]
async fn cancels_promises_preserves_siblings_and_keeps_js_results_private() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("ops")
            .op(OpDecl::async_op("never", never_value))
            .op(OpDecl::async_op("delayed", delayed_value)),
    )
    .expect("register");
    let canceled = invoke_promise(&mut core, "never", vec![]);
    let sibling = invoke_promise(&mut core, "delayed", vec![]);
    core.cancel_promise(canceled).expect("cancel");
    let abort = abort_error();
    assert_eq!(core.take_promise_result(canceled), Some(Err(abort.clone())));
    assert_eq!(core.runtime().rejections, [(canceled, abort.clone())]);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    let done = Text("done".into());
    assert_eq!(core.take_promise_result(sibling), Some(Ok(done)));
    dispatch(&mut core, "never", vec![]);
    core.evaluate("never()").expect("eval");
    let outcomes = core.runtime().callback_outcomes.clone();
    let js = promise(&outcomes[0].clone().expect("outcome"));
    core.cancel_promise(js).expect("cancel js");
    let expected = [(canceled, abort.clone()), (js, abort)];
    assert_eq!(core.runtime().rejections, expected);
    assert_eq!(core.take_promise_result(js), None);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
}

#[tokio::test]
async fn exit_request_terminates_loop_ahead_of_work() {
    let mut core = test_core();
    core.register_extension(Extension::new("slow").op(OpDecl::async_op("never", never_value)))
        .expect("register");
    let _ = invoke_promise(&mut core, "never", vec![]);
    let now = Instant::now();
    core.runtime_mut().timers.push(MockTimer("t", now, true, 0));
    core.runtime_mut()
        .immediates
        .push_back(MockImmediate("i", true, 0));
    core.runtime_mut().queued_jobs = 1;
    core.request_exit(9);
    let exit = idle_within(&mut core, Duration::from_millis(100)).await;
    assert_eq!(exit, LoopExit::Exit(9));
    let runtime = core.runtime();
    assert_eq!(runtime.resolutions, Vec::new());
    assert_eq!(runtime.callback_events, Vec::<&str>::new());
    assert_eq!(runtime.job_drains, Vec::new());
}

#[tokio::test]
async fn drains_jobs_and_runs_timers_before_immediates() {
    let mut core = test_core();
    let now = Instant::now();
    let runtime = core.runtime_mut();
    runtime.timers.push(MockTimer("t1", now, true, 1));
    runtime.timers.push(MockTimer("t2", now, true, 2));
    runtime.immediates.push_back(MockImmediate("i1", true, 0));
    assert_eq!(core.turn().await.expect("t1"), Turn::Work);
    assert_eq!(core.runtime().callback_events, ["t1"]);
    assert_eq!(core.runtime().job_drains, [0, 1]);
    assert_eq!(core.turn().await.expect("t2"), Turn::Work);
    assert_eq!(core.runtime().callback_events, ["t1", "t2"]);
    assert_eq!(core.runtime().job_drains, [0, 1, 0, 2]);
    assert_eq!(core.turn().await.expect("i1"), Turn::Work);
    assert_eq!(core.runtime().callback_events, ["t1", "t2", "i1"]);
    assert_eq!(core.runtime().job_drains, [0, 1, 0, 2, 0, 0]);
    assert_eq!(core.turn().await.expect("idle"), Turn::Idle);
    assert_eq!(core.runtime().job_drains, [0, 1, 0, 2, 0, 0, 0]);
}

#[tokio::test]
async fn waits_for_deadline_and_unrefed_handles_do_not_hold_loop_open() {
    let mut core = test_core();
    let later = Instant::now() + Duration::from_millis(30);
    core.runtime_mut()
        .timers
        .push(MockTimer("later", later, true, 0));
    let timed = tokio::time::timeout(Duration::from_millis(5), core.turn()).await;
    assert!(timed.is_err());
    assert_eq!(core.runtime().job_drains, [0]);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(core.runtime().callback_events, ["later"]);

    let mut core = test_core();
    let now = Instant::now();
    core.runtime_mut()
        .timers
        .push(MockTimer("t", now, false, 1));
    core.runtime_mut()
        .immediates
        .push_back(MockImmediate("i", false, 0));
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(core.runtime().callback_events, Vec::<&str>::new());
    core.runtime_mut().timers[0].2 = true;
    assert_eq!(core.turn().await.expect("timer"), Turn::Work);
    core.runtime_mut().immediates[0].1 = true;
    assert_eq!(core.turn().await.expect("immediate"), Turn::Work);
    assert_eq!(core.runtime().callback_events, ["t", "i"]);
}

#[tokio::test]
async fn unrefed_due_timer_runs_while_promise_waits_and_settles_race() {
    let mut core = test_core();
    core.register_extension(Extension::new("ops").op(OpDecl::async_op("delayed", delayed_value)))
        .expect("register");
    let promise = invoke_promise(&mut core, "delayed", vec![]);
    let now = Instant::now();
    core.runtime_mut()
        .timers
        .push(MockTimer("due", now, false, 0));
    let later = now + Duration::from_millis(5);
    core.runtime_mut()
        .timers
        .push(MockTimer("later", later, false, 0));
    assert_eq!(core.turn().await.expect("due"), Turn::Work);
    assert_eq!(core.runtime().callback_events, ["due"]);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(core.runtime().callback_events, ["due", "later"]);
    let done = Text("done".into());
    assert_eq!(core.take_promise_result(promise), Some(Ok(done)));

    let mut core = test_core();
    core.register_extension(Extension::new("ops").op(OpDecl::async_op("add", delayed_add)))
        .expect("register");
    let promise = invoke_promise(&mut core, "add", vec![Number(2.0), Number(3.0)]);
    let later = Instant::now() + Duration::from_millis(15);
    core.runtime_mut()
        .timers
        .push(MockTimer("later", later, true, 0));
    assert_eq!(core.turn().await.expect("settle"), Turn::Work);
    assert_eq!(core.take_promise_result(promise), Some(Ok(Number(5.0))));
    assert_eq!(core.runtime().callback_events, Vec::<&str>::new());
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(core.runtime().callback_events, ["later"]);
}

struct MockModuleLoader;

impl ModuleLoader for MockModuleLoader {
    fn resolve(
        &self,
        specifier: &str,
        _referrer: &str,
        _host: &dyn crate::ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        Ok(ResolvedModule::new(specifier))
    }

    fn load(
        &self,
        _specifier: &str,
        _host: &dyn crate::ModuleHost,
    ) -> Result<ModuleSource, ModuleError> {
        Ok(ModuleSource::javascript(""))
    }
}

#[test]
fn host_module_evaluation_is_cached_and_conflicts_with_registration() {
    let mut core = test_core();
    core.set_module_loader(Rc::new(MockModuleLoader))
        .expect("set loader");
    assert!(core.runtime().module_loader_installed);
    let id = core
        .evaluate_host_module("host/main.js")
        .expect("host eval");
    assert_eq!(id, ModuleId(0));
    assert_eq!(core.runtime().module_evaluations, ["host/main.js"]);
    assert_eq!(
        core.evaluate_host_module("host/main.js")
            .expect("cached host id"),
        id
    );
    assert_eq!(core.runtime().module_evaluations.len(), 1);
    core.runtime_mut().module_statuses.insert(
        "host/main.js".into(),
        ModuleStatus::Rejected(ExceptionInfo::new("Error", "boom", None)),
    );
    assert_eq!(
        core.evaluate_host_module("host/main.js")
            .expect("rejected host module stays cached"),
        id
    );
    assert_eq!(core.runtime().module_evaluations.len(), 1);
    let conflict = core
        .register_module("host/main.js", "export default 1;")
        .unwrap_err();
    assert!(matches!(
        conflict,
        CoreError::ConflictingModuleSource(specifier) if specifier == "host/main.js"
    ));
    let unknown = core.evaluate_module("host/other.js").unwrap_err();
    assert!(matches!(
        unknown,
        CoreError::UnknownModuleSpecifier(specifier) if specifier == "host/other.js"
    ));

    core.runtime_mut().module_error = Some(MockError("host eval failed", None));
    let error = core.evaluate_host_module("host/fail.js").unwrap_err();
    assert!(is_backend_error(&error, "host eval failed"));
    assert!(matches!(
        core.module_status(ModuleId(1)),
        Err(CoreError::UnknownModule(ModuleId(1)))
    ));

    let registered = core.register_module("app/main.js", "v1").expect("register");
    assert_eq!(
        core.evaluate_host_module("app/main.js")
            .expect("registered path"),
        registered
    );
    assert_eq!(
        core.runtime().module_evaluations,
        ["host/main.js", "app/main.js"]
    );
}

#[test]
fn module_registry_idempotence_once_evaluation_and_backend_errors() {
    let mut core = test_core();
    let main = core.register_module("app/main.js", "v1").expect("register");
    assert_eq!(main, ModuleId(0));
    let status = core.module_status(main).expect("status");
    assert_eq!(status, ModuleStatus::Pending);
    let again = core.register_module("app/main.js", "v1").expect("same");
    assert_eq!(again, main);
    assert_eq!(core.runtime().module_registrations.len(), 1);
    let error = core.register_module("app/main.js", "v2").unwrap_err();
    assert_eq!(
        error.to_string(),
        "module `app/main.js` is already registered with a different source"
    );
    assert_eq!(core.evaluate_module("app/main.js").expect("eval"), main);
    assert_eq!(core.evaluate_module("app/main.js").expect("cached"), main);
    assert_eq!(core.runtime().module_evaluations, ["app/main.js"]);
    core.runtime_mut().module_error = Some(MockError("register failed", None));
    let error = core.register_module("app/fail.js", "fail").unwrap_err();
    assert!(is_backend_error(&error, "register failed"));
    assert_eq!(core.runtime().module_registrations.len(), 1);
    let id = core.register_module("app/fail.js", "fail").expect("retry");
    assert_eq!(id, ModuleId(1));
    core.runtime_mut().module_error = Some(MockError("eval failed", None));
    let error = core.evaluate_module("app/fail.js").unwrap_err();
    assert!(is_backend_error(&error, "eval failed"));
    let status = core.module_status(id).expect("pending");
    assert_eq!(status, ModuleStatus::Pending);
    assert_eq!(core.evaluate_module("app/fail.js").expect("retry eval"), id);
    assert_eq!(core.runtime().module_evaluations.len(), 2);
}

#[test]
fn resource_table_and_op_state_typed_access() {
    let mut table = ResourceTable::new();
    let counter = table.insert(Counter { value: 7.0 });
    let label = table.insert("label");
    assert_eq!((counter, label), (ResourceId(0), ResourceId(1)));
    assert_eq!((table.len(), table.is_empty()), (2, false));
    assert_eq!(table.get::<Counter>(counter).map(|c| c.value), Some(7.0));
    assert_eq!(table.take::<String>(counter), None);
    assert!(table.contains(counter));
    table.get_mut::<Counter>(counter).expect("counter").value += 5.0;
    let value = table.take::<Counter>(counter).map(|c| c.value);
    assert_eq!(value, Some(12.0));
    assert!(!table.contains(counter));
    assert!(!table.remove(counter));
    assert!(table.remove(label));
    assert_eq!(table.insert(Counter { value: 2.0 }), ResourceId(2));
    assert_eq!(table.take::<Counter>(ResourceId(99)), None);

    let mut state = OpState::new();
    let id = state.insert_resource(Counter { value: 1.0 });
    let value = state.get_resource::<Counter>(id).map(|c| c.value);
    assert_eq!(value, Some(1.0));
    state
        .get_resource_mut::<Counter>(id)
        .expect("counter")
        .value = 9.0;
    let value = state.take_resource::<Counter>(id).map(|c| c.value);
    assert_eq!(value, Some(9.0));
    assert!(!state.remove_resource(id));
    assert!(state.put(4_u32).is_none());
    *state.get_mut::<u32>().expect("data") = 5;
    assert_eq!(state.put(6_u32), Some(5));
    assert_eq!(state.take::<u32>(), Some(6));
    assert!(!state.contains::<u32>());
}

#[tokio::test]
async fn state_aware_ops_move_and_drop_resources() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("state")
            .op(OpDecl::async_op_with_state("take", state_take))
            .op(OpDecl::lazy_async_with_state("take_lazy", state_take)),
    )
    .expect("register");
    let tracked_flag = Rc::new(Cell::new(false));
    let lazy_flag = Rc::new(Cell::new(false));
    let resource = TrackedResource(42, Rc::clone(&tracked_flag));
    let tracked = core.op_state_mut().insert_resource(resource);
    core.op_state_mut().put(tracked);
    let tracked_promise = invoke_promise(&mut core, "take", vec![]);
    assert!(!core.op_state().contains_resource(tracked));
    assert!(!tracked_flag.get());
    let resource = TrackedResource(7, Rc::clone(&lazy_flag));
    let lazy = core.op_state_mut().insert_resource(resource);
    core.op_state_mut().put(lazy);
    let lazy_promise = invoke_promise(&mut core, "take_lazy", vec![]);
    assert!(!core.op_state().contains_resource(lazy));
    assert!(!lazy_flag.get());
    assert_eq!(core.runtime().resolutions, Vec::new());
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert!(tracked_flag.get() && lazy_flag.get());
    let tracked_value = core.take_promise_result(tracked_promise);
    let lazy_value = core.take_promise_result(lazy_promise);
    assert_eq!(tracked_value, Some(Ok(Number(42.0))));
    assert_eq!(lazy_value, Some(Ok(Number(7.0))));
    assert!(core.op_state().resource_table().is_empty());
}

#[test]
fn carries_value_and_error_variants() {
    assert_ne!(Null, Void);
    assert_eq!(OpError::new("boom").to_string(), "Error: boom");
    let mut core = test_core();
    core.register_extension(Extension::new("values").op(OpDecl::sync("echo", echo_one)))
        .expect("register");
    let echo = op_id(&core, "echo");
    let values = [
        Void,
        Null,
        Bool(true),
        Number(42.5),
        BigInt("123456789012345678901234567890".into()),
        Text("hello".into()),
        Bytes(vec![1, 2]),
        ArrayBuffer(vec![3, 4]),
        Array(vec![Number(1.0), Text("two".into()), Null]),
        Object(vec![
            ("answer".into(), Number(42.0)),
            (
                "items".into(),
                Array(vec![Text("a".into()), Object(Vec::new())]),
            ),
        ]),
    ];
    for value in values {
        let result = core.invoke(echo, vec![value.clone()]).expect("echo");
        assert_eq!(result, OpOutcome::Value(value));
    }
    let error = OpValue::error(OpError::named("TypeError", "expected one value"));
    let result = core.invoke(echo, vec![]).expect("error");
    assert_eq!(result, OpOutcome::Value(error));
    assert!(std::mem::size_of::<OpValue>() <= 32);
}

#[test]
fn module_error_properties_convert_to_exception_info() {
    use crate::ExceptionInfo;
    let error = crate::ModuleError::new("RangeError", "module boom")
        .with_code("ERR_MODULE_BOOM")
        .with_stack("at module.js:1:1")
        .with_property("url", "file:///module.js");
    let info = ExceptionInfo::from(error.clone());
    assert_eq!(info.name, "RangeError");
    assert_eq!(info.message, "module boom");
    assert_eq!(info.code.as_deref(), Some("ERR_MODULE_BOOM"));
    assert_eq!(info.stack.as_deref(), Some("at module.js:1:1"));
    assert_eq!(info.property("code"), Some("ERR_MODULE_BOOM"));
    assert_eq!(info.property("url"), Some("file:///module.js"));
    assert_eq!(error.property("code"), Some("ERR_MODULE_BOOM"));
    assert_eq!(error.property("url"), Some("file:///module.js"));
    assert_eq!(
        info.properties.iter().filter(|(k, _)| k == "code").count(),
        1
    );

    let overwritten = crate::ModuleError::new("Error", "msg")
        .with_code("FIRST")
        .with_property("code", "SECOND")
        .with_code("THIRD");
    assert_eq!(overwritten.code.as_deref(), Some("THIRD"));
    assert_eq!(overwritten.property("code"), Some("THIRD"));
    assert_eq!(
        overwritten
            .properties
            .iter()
            .filter(|(k, _)| k == "code")
            .count(),
        1
    );
    let info = ExceptionInfo::from(overwritten);
    assert_eq!(info.code.as_deref(), Some("THIRD"));
    assert_eq!(info.property("code"), Some("THIRD"));
    assert_eq!(
        info.properties.iter().filter(|(k, _)| k == "code").count(),
        1
    );
}

#[test]
fn dispatcher_invoke_sync_dispatches_borrowed_slices_and_rejects_async() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("sync")
            .op(OpDecl::sync("add", sync_add))
            .op(OpDecl::async_op("ready", ready_value)),
    )
    .expect("register");
    let ops = core.runtime().installed.clone();
    let (add, ready) = (&ops[0], &ops[1]);
    assert_eq!(
        add.invoke_sync(&[Number(3.0), Number(4.0)]).expect("sync"),
        Number(7.0)
    );
    assert_eq!(
        ready.invoke_sync(&[]).unwrap_err(),
        DispatchError::NotSync(ready.id())
    );
    assert_eq!(
        add.dispatcher().invoke_sync(OpId(99), &[]).unwrap_err(),
        DispatchError::UnknownOp(OpId(99))
    );
}
