use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::OpValue::{Array, ArrayBuffer, BigInt, Bool, Bytes, Null, Number, Object, Text, Void};
use crate::{
    CoreError, DispatchError, Extension, ExtensionFileSource, JsError, LoopExit, ModuleHost,
    ModuleId, ModuleLoader, ModuleSource, ModuleStatus, OpDecl, OpFuture, OpId, OpMode, OpOutcome,
    OpState, OpValue, PromiseId, ResolvedModule, ResourceId, ResourceTable, RuntimeCore, Turn,
};

fn test_core() -> RuntimeCore {
    RuntimeCore::new().expect("runtime")
}

fn op_id(core: &RuntimeCore, name: &str) -> OpId {
    core.op_id(name).expect("op is registered")
}

fn promise(outcome: &OpOutcome) -> PromiseId {
    let OpOutcome::Promise(id) = outcome else {
        panic!("expected promise, got {outcome:?}");
    };
    *id
}

fn invoke_promise(core: &mut RuntimeCore, name: &str, args: Vec<OpValue>) -> PromiseId {
    promise(&core.invoke(op_id(core, name), args).expect("invoke"))
}

fn eval_text(core: &mut RuntimeCore, source: &str) -> String {
    match core.evaluate(source).expect("eval") {
        Text(text) => text,
        other => panic!("expected text, got {other:?}"),
    }
}

fn abort_error() -> JsError {
    JsError::new("AbortError", "The operation was aborted")
}

async fn idle(core: &mut RuntimeCore) -> LoopExit {
    idle_within(core, Duration::from_secs(1)).await
}

async fn idle_within(core: &mut RuntimeCore, limit: Duration) -> LoopExit {
    tokio::time::timeout(limit, core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop failed")
}

fn sync_add(args: &[OpValue]) -> OpValue {
    match args {
        [Number(a), Number(b)] => Number(a + b),
        _ => OpValue::error(JsError::generic("add expects two numbers")),
    }
}

fn echo_one(args: &[OpValue]) -> OpValue {
    match args {
        [value] => value.clone(),
        _ => OpValue::error(JsError::type_error("expected one value")),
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
        OpValue::error(JsError::type_error("boom"))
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
    for (name, mode) in [
        ("add", OpMode::Sync),
        ("delayed_add", OpMode::Async),
        ("lazy_ready", OpMode::Lazy),
    ] {
        assert_eq!(core.op_decl(op_id(&core, name)).expect("d").mode(), mode);
    }
    assert!(core.op_decl(OpId(99)).is_none());
    let duplicate = Extension::new("dup").op(OpDecl::sync("add", sync_add));
    let error = core.register_extension(duplicate).unwrap_err();
    assert!(matches!(error, CoreError::DuplicateOp("add")));

    core.set_fail_install_after(1);
    let failing = || {
        Extension::new("fail")
            .op(OpDecl::sync("a", sync_add))
            .op(OpDecl::sync("b", sync_add))
            .op(OpDecl::sync("c", sync_add))
    };
    let error = core.register_extension(failing()).unwrap_err();
    assert_eq!(error.exception(), None);
    assert!(matches!(
        error,
        CoreError::Backend(crate::RQuickJsError::InstallFailure(1))
    ));
    for name in ["a", "b", "c"] {
        assert!(core.op_id(name).is_none());
    }
    assert_eq!(
        eval_text(
            &mut core,
            "[typeof __thinpack.ops.a, typeof __thinpack.ops.b, typeof __thinpack.ops.c].join('|')",
        ),
        "undefined|undefined|undefined"
    );
    let unknown = core.invoke(OpId(3), vec![]);
    assert!(matches!(unknown, Err(CoreError::UnknownOp(OpId(3)))));

    core.register_extension(failing()).expect("retry");
    let ids = ["a", "b", "c"].map(|name| op_id(&core, name));
    assert_eq!(ids, [OpId(3), OpId(4), OpId(5)]);
    assert_eq!(
        core.evaluate("__thinpack.ops.a(1, 2)").expect("a"),
        Number(3.0)
    );
}

#[test]
fn registers_extension_state_and_startup_scripts() {
    let mut core = test_core();
    let extension = Extension::new("startup")
        .op(OpDecl::sync("add", sync_add))
        .js_file(ExtensionFileSource::new(
            "first.js",
            "globalThis.first = 1;",
        ))
        .js_file(ExtensionFileSource::new_computed(
            "second.js",
            Arc::from("globalThis.second = 2;"),
        ))
        .init_state(|state| {
            state.put(7_u32);
        });
    core.register_extension(extension).expect("register");
    assert_eq!(
        eval_text(&mut core, "[globalThis.first, globalThis.second].join(',')"),
        "1,2"
    );
    assert_eq!(*core.op_state().borrow::<u32>(), 7);
    assert_eq!(core.op_id("add"), Some(OpId(0)));
}

#[test]
fn rejects_undecodable_extension_sources_before_side_effects() {
    let mut core = test_core();
    let extension = Extension::new("broken")
        .op(OpDecl::sync("broken", sync_add))
        .js_file(ExtensionFileSource::new_compressed(
            "broken.js",
            &[0, 1, 2, 3],
        ));
    assert!(matches!(
        core.register_extension(extension),
        Err(CoreError::Source(_))
    ));
    assert_eq!(core.op_id("broken"), None);
    assert_eq!(
        eval_text(&mut core, "typeof __thinpack.ops.broken"),
        "undefined"
    );
}

#[test]
fn evaluates_scripts_exceptions_and_unhandled_rejections() {
    let mut core = test_core();
    assert_eq!(core.evaluate("1+1").expect("eval"), Number(2.0));
    let error = core
        .evaluate("throw new RangeError('out of range')")
        .unwrap_err();
    let ex = error.exception().expect("structured exception").clone();
    assert_eq!(ex.name, "RangeError");
    assert_eq!(ex.message, "out of range");
    assert!(ex.stack.is_some());
    assert_eq!(error.to_string(), format!("engine backend error: {ex}"));

    let plain = core.evaluate("throw 'plain'").unwrap_err();
    let plain_ex = plain.exception().expect("plain throw");
    assert_eq!(plain_ex.name, "Error");
    assert_eq!(plain_ex.message, "plain");
    assert_eq!(plain_ex.stack, None);

    core.evaluate("Promise.reject(new RangeError('unhandled boom')); 0")
        .expect("reject");
    let rejections = core.unhandled_rejections().expect("snap");
    assert_eq!(rejections.len(), 1);
    assert_eq!(rejections[0].name, "RangeError");
    assert_eq!(rejections[0].message, "unhandled boom");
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
    assert_eq!(core.take_promise_result(ready), Some(Ok(text.clone())));
    assert_eq!(core.take_promise_result(ready), None);
    assert_eq!(core.take_promise_result(lazy), None);
    let delayed = invoke_promise(&mut core, "delayed", vec![Number(4.0), Number(6.0)]);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(core.take_promise_result(lazy), Some(Ok(text)));
    assert_eq!(core.take_promise_result(delayed), Some(Ok(Number(10.0))));
    let fail = invoke_promise(&mut core, "fail", vec![]);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(fail),
        Some(Err(JsError::type_error("boom")))
    );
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
    let dispatcher = core.dispatcher();
    let error = dispatcher.invoke(OpId(99), vec![]).unwrap_err();
    assert_eq!(error, DispatchError::UnknownOp(OpId(99)));
    assert_eq!(error.to_string(), "op 99 is not registered");

    core.evaluate(
        r#"
        globalThis.readySeen = "pending";
        __thinpack.ops.ready().then((v) => { globalThis.readySeen = v; });
        0
        "#,
    )
    .expect("start ready");
    assert_eq!(eval_text(&mut core, "globalThis.readySeen"), "pending");
    assert_eq!(core.turn().await.expect("turn"), Turn::Work);
    assert_eq!(eval_text(&mut core, "globalThis.readySeen"), "ready");
    assert_eq!(core.take_promise_result(PromiseId(0)), None);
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
    let dispatcher = core.dispatcher();
    let delayed = invoke_promise(&mut core, "delayed", vec![]);
    assert!(dispatcher.unref_promise(delayed));
    assert_eq!(
        idle_within(&mut core, Duration::from_millis(50)).await,
        LoopExit::Idle
    );
    assert!(dispatcher.ref_promise(delayed));
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(delayed),
        Some(Ok(Text("done".into())))
    );

    let flag = Rc::new(Cell::new(false));
    let id = core
        .op_state_mut()
        .insert_resource(TrackedResource(1, Rc::clone(&flag)));
    core.op_state_mut().put(id);
    let canceled = invoke_promise(&mut core, "never", vec![]);
    assert!(!flag.get());
    assert!(dispatcher.cancel_promise(canceled));
    assert!(flag.get());
    core.evaluate("0").expect("flush");
    assert_eq!(core.take_promise_result(canceled), Some(Err(abort_error())));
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
    assert_eq!(core.take_promise_result(canceled), Some(Err(abort_error())));
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(sibling),
        Some(Ok(Text("done".into())))
    );

    core.evaluate(
        r#"
        globalThis.jsCancelOutcome = "pending";
        __thinpack.ops.never().then(
          () => { globalThis.jsCancelOutcome = "resolved"; },
          (error) => { globalThis.jsCancelOutcome = `${error.name}:${error.message}`; }
        );
        0
        "#,
    )
    .expect("eval");
    let [js] = core.pending_promise_ids()[..] else {
        panic!("expected one pending JS promise");
    };
    core.cancel_promise(js).expect("cancel js");
    assert_eq!(core.take_promise_result(js), None);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.jsCancelOutcome"),
        "AbortError:The operation was aborted"
    );
}

#[tokio::test]
async fn exit_request_terminates_loop_ahead_of_work() {
    let mut core = test_core();
    core.register_extension(Extension::new("slow").op(OpDecl::async_op("never", never_value)))
        .expect("register");
    let _ = invoke_promise(&mut core, "never", vec![]);
    core.evaluate(
        r"
        globalThis.ran = [];
        setTimeout(() => ran.push('t'), 0);
        setImmediate(() => ran.push('i'));
        Promise.resolve().then(() => ran.push('j'));
        0
        ",
    )
    .expect("schedule");
    core.request_exit(9);
    let exit = idle_within(&mut core, Duration::from_millis(100)).await;
    assert_eq!(exit, LoopExit::Exit(9));
    assert_eq!(eval_text(&mut core, "globalThis.ran.join(',')"), "");
}

#[tokio::test]
async fn drains_jobs_and_runs_timers_before_immediates() {
    let mut core = test_core();
    core.evaluate(
        r"
        globalThis.events = [];
        setTimeout(() => {
          events.push('t1');
          Promise.resolve().then(() => events.push('t1-job'));
        }, 1);
        setTimeout(() => {
          events.push('t2');
          Promise.resolve().then(() => events.push('t2-job1'));
          Promise.resolve().then(() => events.push('t2-job2'));
        }, 1);
        setImmediate(() => events.push('i1'));
        0
        ",
    )
    .expect("schedule");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(core.turn().await.expect("t1"), Turn::Work);
    assert_eq!(
        eval_text(&mut core, "globalThis.events.join(',')"),
        "t1,t1-job"
    );
    assert_eq!(core.turn().await.expect("t2"), Turn::Work);
    assert_eq!(
        eval_text(&mut core, "globalThis.events.join(',')"),
        "t1,t1-job,t2,t2-job1,t2-job2"
    );
    assert_eq!(core.turn().await.expect("i1"), Turn::Work);
    assert_eq!(
        eval_text(&mut core, "globalThis.events.join(',')"),
        "t1,t1-job,t2,t2-job1,t2-job2,i1"
    );
    assert_eq!(core.turn().await.expect("idle"), Turn::Idle);
}

#[tokio::test]
async fn waits_for_deadline_and_unrefed_handles_do_not_hold_loop_open() {
    let mut core = test_core();
    core.evaluate(
        "globalThis.later = false; setTimeout(() => { globalThis.later = true; }, 40); 0",
    )
    .expect("schedule");
    let timed = tokio::time::timeout(Duration::from_millis(5), core.turn()).await;
    assert!(timed.is_err());
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(core.evaluate("globalThis.later").expect("flag"), Bool(true));

    let mut core = test_core();
    core.evaluate(
        r"
        globalThis.events = [];
        globalThis.t = setTimeout(() => events.push('t'), 1).unref();
        globalThis.i = setImmediate(() => events.push('i')).unref();
        0
        ",
    )
    .expect("schedule unrefed");
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(eval_text(&mut core, "globalThis.events.join(',')"), "");
    core.evaluate("globalThis.t.ref(); globalThis.i.ref(); 0")
        .expect("ref");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(core.turn().await.expect("timer"), Turn::Work);
    assert_eq!(core.turn().await.expect("immediate"), Turn::Work);
    assert_eq!(eval_text(&mut core, "globalThis.events.join(',')"), "t,i");
}

#[tokio::test]
async fn unrefed_due_timer_runs_while_promise_waits_and_settles_race() {
    let mut core = test_core();
    core.register_extension(Extension::new("ops").op(OpDecl::async_op("delayed", delayed_value)))
        .expect("register");
    let promise = invoke_promise(&mut core, "delayed", vec![]);
    core.evaluate(
        r"
        globalThis.events = [];
        setTimeout(() => events.push('due'), 1).unref();
        setTimeout(() => events.push('later'), 10).unref();
        0
        ",
    )
    .expect("schedule");
    tokio::time::sleep(Duration::from_millis(5)).await;
    assert_eq!(core.turn().await.expect("due"), Turn::Work);
    assert_eq!(eval_text(&mut core, "globalThis.events.join(',')"), "due");
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.events.join(',')"),
        "due,later"
    );
    assert_eq!(
        core.take_promise_result(promise),
        Some(Ok(Text("done".into())))
    );

    let mut core = test_core();
    core.register_extension(Extension::new("ops").op(OpDecl::async_op("add", delayed_add)))
        .expect("register");
    let promise = invoke_promise(&mut core, "add", vec![Number(2.0), Number(3.0)]);
    core.evaluate("globalThis.events = []; setTimeout(() => events.push('later'), 40); 0")
        .expect("schedule");
    assert_eq!(core.turn().await.expect("settle"), Turn::Work);
    assert_eq!(core.take_promise_result(promise), Some(Ok(Number(5.0))));
    assert_eq!(eval_text(&mut core, "globalThis.events.join(',')"), "");
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(eval_text(&mut core, "globalThis.events.join(',')"), "later");
}

struct TestModuleLoader {
    loads: Rc<RefCell<Vec<String>>>,
}

impl ModuleLoader for TestModuleLoader {
    fn resolve(
        &self,
        specifier: &str,
        _referrer: &str,
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        Ok(ResolvedModule::new(specifier))
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
        self.loads.borrow_mut().push(specifier.to_owned());
        match specifier {
            "host/main.js" => Ok(ModuleSource::javascript("export const ok = true;")),
            "host/rejected.js" => Ok(ModuleSource::javascript("throw new Error('boom');")),
            other => Err(JsError::generic(format!("missing `{other}`"))),
        }
    }
}

#[tokio::test]
async fn host_module_evaluation_is_cached_and_conflicts_with_registration() {
    let loads = Rc::new(RefCell::new(Vec::new()));
    let mut core = test_core();
    core.set_module_loader(Rc::new(TestModuleLoader {
        loads: Rc::clone(&loads),
    }))
    .expect("set loader");
    let id = core
        .evaluate_host_module("host/main.js")
        .expect("host eval");
    assert_eq!(id, ModuleId(0));
    assert_eq!(loads.borrow().as_slice(), ["host/main.js"]);
    assert_eq!(
        core.evaluate_host_module("host/main.js")
            .expect("cached host id"),
        id
    );
    assert_eq!(loads.borrow().len(), 1);

    let rejected = core
        .evaluate_host_module("host/rejected.js")
        .expect("rejected host eval");
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert!(matches!(
        core.module_status(rejected).expect("status"),
        ModuleStatus::Rejected(error) if error.message == "boom"
    ));
    assert_eq!(
        core.evaluate_host_module("host/rejected.js")
            .expect("rejected host module stays cached"),
        rejected
    );
    assert_eq!(loads.borrow().len(), 2);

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
    assert!(matches!(
        core.module_status(ModuleId(99)),
        Err(CoreError::UnknownModule(ModuleId(99)))
    ));

    let registered = core
        .register_module("app/main.js", "globalThis.appMain = true;")
        .expect("register");
    assert_eq!(
        core.evaluate_host_module("app/main.js")
            .expect("registered path"),
        registered
    );
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.appMain").expect("ran"),
        Bool(true)
    );
    assert_eq!(loads.borrow().len(), 2);
}

#[tokio::test]
async fn module_registry_idempotence_once_evaluation_and_backend_errors() {
    let mut core = test_core();
    let source = "globalThis.evalCount = (globalThis.evalCount || 0) + 1;";
    let main = core
        .register_module("app/main.js", source)
        .expect("register");
    assert_eq!(main, ModuleId(0));
    assert_eq!(
        core.module_status(main).expect("status"),
        ModuleStatus::Pending
    );
    assert_eq!(
        core.register_module("app/main.js", source).expect("same"),
        main
    );
    let error = core.register_module("app/main.js", "v2").unwrap_err();
    assert_eq!(
        error.to_string(),
        "module `app/main.js` is already registered with a different source"
    );
    assert_eq!(core.evaluate_module("app/main.js").expect("eval"), main);
    assert_eq!(core.evaluate_module("app/main.js").expect("cached"), main);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.module_status(main).expect("done"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        core.evaluate("globalThis.evalCount").expect("count"),
        Number(1.0)
    );

    let broken = core
        .register_module("app/broken.js", "export const = ;")
        .expect("register broken");
    assert_eq!(
        core.evaluate_module("app/broken.js").expect("eval broken"),
        broken
    );
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert!(matches!(
        core.module_status(broken).expect("broken status"),
        ModuleStatus::Rejected(error) if error.name == "SyntaxError"
    ));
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
    let tracked = core
        .op_state_mut()
        .insert_resource(TrackedResource(42, Rc::clone(&tracked_flag)));
    core.op_state_mut().put(tracked);
    let tracked_promise = invoke_promise(&mut core, "take", vec![]);
    assert!(!core.op_state().contains_resource(tracked));
    assert!(!tracked_flag.get());
    let lazy = core
        .op_state_mut()
        .insert_resource(TrackedResource(7, Rc::clone(&lazy_flag)));
    core.op_state_mut().put(lazy);
    let lazy_promise = invoke_promise(&mut core, "take_lazy", vec![]);
    assert!(!core.op_state().contains_resource(lazy));
    assert!(!lazy_flag.get());
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert!(tracked_flag.get() && lazy_flag.get());
    assert_eq!(
        core.take_promise_result(tracked_promise),
        Some(Ok(Number(42.0)))
    );
    assert_eq!(
        core.take_promise_result(lazy_promise),
        Some(Ok(Number(7.0)))
    );
    assert!(core.op_state().resource_table().is_empty());
}

#[test]
fn carries_value_and_error_variants() {
    assert_ne!(Null, Void);
    assert_eq!(JsError::generic("boom").to_string(), "Error: boom");
    assert_eq!(
        JsError::new("Error", "boom")
            .with_code("ERR_BOOM")
            .with_stack("at demo.js:1:1")
            .to_string(),
        "Error [ERR_BOOM]: boom\nat demo.js:1:1"
    );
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
    let error = OpValue::error(JsError::type_error("expected one value"));
    let result = core.invoke(echo, vec![]).expect("error");
    assert_eq!(result, OpOutcome::Value(error));
    assert!(std::mem::size_of::<OpValue>() <= 32);
}

#[test]
fn js_error_properties_keep_code_synced() {
    let error = JsError::range_error("module boom")
        .with_code("ERR_MODULE_BOOM")
        .with_stack("at module.js:1:1")
        .with_property("url", "file:///module.js");
    assert_eq!(error.name, "RangeError");
    assert_eq!(error.message, "module boom");
    assert_eq!(error.code.as_deref(), Some("ERR_MODULE_BOOM"));
    assert_eq!(error.stack.as_deref(), Some("at module.js:1:1"));
    assert_eq!(error.property("code"), Some("ERR_MODULE_BOOM"));
    assert_eq!(error.property("url"), Some("file:///module.js"));
    assert_eq!(
        error.properties.iter().filter(|(k, _)| k == "code").count(),
        1
    );

    let overwritten = JsError::generic("msg")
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
    let dispatcher = core.dispatcher();
    let add = op_id(&core, "add");
    let ready = op_id(&core, "ready");
    assert_eq!(
        dispatcher
            .invoke_sync(add, &[Number(3.0), Number(4.0)])
            .expect("sync"),
        Number(7.0)
    );
    assert_eq!(
        dispatcher.invoke_sync(ready, &[]).unwrap_err(),
        DispatchError::NotSync(ready)
    );
    assert_eq!(
        dispatcher.invoke_sync(OpId(99), &[]).unwrap_err(),
        DispatchError::UnknownOp(OpId(99))
    );
}
