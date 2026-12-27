use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::OpValue::{Array, ArrayBuffer, BigInt, Bool, Bytes, Null, Number, Object, Text, Void};
use crate::{
    CoreError, Extension, ExtensionFileSource, JsError, LoopExit, ModuleHost, ModuleId,
    ModuleLoader, ModuleSource, ModuleStatus, OpFuture, OpId, OpMode, OpOutcome, OpState, OpValue,
    PromiseId, ResolvedModule, ResourceId, ResourceTable, RuntimeCore, Turn, test_ops,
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

fn sync_fail(_args: &[OpValue]) -> OpValue {
    OpValue::error(JsError::type_error("bad sync"))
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

fn lazy_ready(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { Bool(true) })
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

thread_local! {
    static POLLS: Cell<u32> = const { Cell::new(0) };
    static DROPS: Cell<u32> = const { Cell::new(0) };
}

struct DropProbe;

impl Drop for DropProbe {
    fn drop(&mut self) {
        DROPS.with(|c| c.set(c.get() + 1));
    }
}

fn probe_future(label: &'static str) -> OpFuture {
    Box::pin(async move {
        POLLS.with(|c| c.set(c.get() + 1));
        tokio::task::yield_now().await;
        Text(label.to_owned())
    })
}

fn probe_eager(_args: Vec<OpValue>) -> OpFuture {
    probe_future("eager")
}

fn probe_lazy(_args: Vec<OpValue>) -> OpFuture {
    probe_future("lazy")
}

fn never_dropped(_args: Vec<OpValue>) -> OpFuture {
    let guard = DropProbe;
    Box::pin(async move {
        let _guard = guard;
        tokio::time::sleep(Duration::from_secs(60)).await;
        Void
    })
}

fn check_exception(error: Option<&JsError>, name: &str, message: &str) {
    let error = error.expect("structured JavaScript exception");
    assert_eq!(error.name, name);
    assert_eq!(error.message, message);
    assert!(
        error.stack.as_deref().is_some_and(|s| !s.is_empty()),
        "missing exception stack for `{name}`"
    );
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
        .op(test_ops::sync!("add", sync_add))
        .op(test_ops::async_op!("delayed_add", delayed_add))
        .op(test_ops::lazy_async!("lazy_ready", ready_value));
    core.register_extension(ext).expect("register");
    for (name, mode) in [
        ("add", OpMode::Sync),
        ("delayed_add", OpMode::Async),
        ("lazy_ready", OpMode::Lazy),
    ] {
        assert_eq!(core.op_decl(op_id(&core, name)).expect("d").mode(), mode);
    }
    assert!(core.op_decl(OpId(99)).is_none());
    let duplicate = Extension::new("dup")
        .op(test_ops::sync!("first", sync_add))
        .op(test_ops::sync!("add", sync_add));
    let error = core.register_extension(duplicate).unwrap_err();
    assert!(matches!(error, CoreError::DuplicateOp("add")));
    assert_eq!(core.op_id("first"), None);
    assert_eq!(
        eval_text(&mut core, "typeof __thinpack.ops.first"),
        "undefined"
    );

    let intra_duplicate = Extension::new("dup-batch")
        .op(test_ops::sync!("temp", sync_add))
        .op(test_ops::sync!("temp", sync_add));
    assert!(matches!(
        core.register_extension(intra_duplicate),
        Err(CoreError::DuplicateOp("temp"))
    ));
    assert_eq!(core.op_id("temp"), None);
    assert_eq!(
        eval_text(&mut core, "typeof __thinpack.ops.temp"),
        "undefined"
    );
    core.register_extension(Extension::new("empty"))
        .expect("empty extension");

    core.set_fail_install_after(1);
    let failing = || {
        Extension::new("fail")
            .op(test_ops::sync!("a", sync_add))
            .op(test_ops::sync!("b", sync_add))
            .op(test_ops::sync!("c", sync_add))
    };
    let error = core.register_extension(failing()).unwrap_err();
    assert_eq!(error.exception(), None);
    assert!(matches!(
        error,
        CoreError::Backend(crate::RQuickJsError::InstallFailure(1))
    ));
    assert_eq!(core.op_id("add"), Some(OpId(0)));
    assert_eq!(
        core.evaluate("__thinpack.ops.add(2, 5)").expect("add"),
        Number(7.0)
    );
    for name in ["a", "b", "c"] {
        assert!(core.op_id(name).is_none());
    }
    for id in [OpId(3), OpId(4), OpId(5)] {
        assert!(core.op_decl(id).is_none());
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
    assert_eq!(
        core.evaluate("__thinpack.ops.b(4, 6)").expect("b"),
        Number(10.0)
    );
}

#[test]
fn registers_extension_state_and_startup_scripts() {
    let mut core = test_core();
    let extension = Extension::new("startup")
        .op(test_ops::sync!("add", sync_add))
        .js_file(ExtensionFileSource::new(
            "first.js",
            "globalThis.first = 1;",
        ))
        .js_file(ExtensionFileSource::new_computed(
            "second.js",
            Arc::from("globalThis.second = __thinpack.ops.add(1, 1);"),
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
        .op(test_ops::sync!("broken", sync_add))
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
    check_exception(error.exception(), "RangeError", "out of range");
    let ex = error.exception().expect("structured exception").clone();
    assert_eq!(error.to_string(), format!("engine backend error: {ex}"));

    let plain = core.evaluate("throw 'plain'").unwrap_err();
    let plain_ex = plain.exception().expect("plain throw");
    assert_eq!(plain_ex.name, "");
    assert_eq!(plain_ex.message, "plain");
    assert_eq!(plain_ex.to_string(), "plain");
    assert_eq!(plain_ex.stack, None);
    assert!(matches!(
        core.evaluate("(() => {})").unwrap_err(),
        CoreError::Backend(crate::RQuickJsError::UnsupportedValue(_))
    ));
    assert!(matches!(
        core.evaluate("Symbol('x')").unwrap_err(),
        CoreError::Backend(crate::RQuickJsError::UnsupportedValue(_))
    ));

    core.evaluate("globalThis.later = Promise.reject(new RangeError('unhandled boom')); 0")
        .expect("reject");
    let rejections = core.unhandled_rejections().expect("snap");
    assert_eq!(rejections.len(), 1);
    check_exception(Some(&rejections[0]), "RangeError", "unhandled boom");
    let repeated = core.unhandled_rejections().expect("repeated snap");
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].name, "RangeError");
    assert_eq!(repeated[0].message, "unhandled boom");
    core.evaluate("globalThis.later.catch(() => {}); 0")
        .expect("handle later");
    assert_eq!(core.unhandled_rejections().expect("cleared"), []);

    core.evaluate("Promise.reject('plain reason'); 0")
        .expect("plain reject");
    let plain_rejections = core.unhandled_rejections().expect("plain snap");
    assert_eq!(plain_rejections.len(), 1);
    assert_eq!(plain_rejections[0].name, "");
    assert_eq!(plain_rejections[0].message, "plain reason");
    assert_eq!(plain_rejections[0].to_string(), "plain reason");
    assert_eq!(plain_rejections[0].stack, None);
}

#[tokio::test]
async fn reports_op_microtask_and_handled_rejection_lifecycle() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("exceptions").op(test_ops::sync!("fail_sync", sync_fail)),
    )
    .expect("register");

    let op_error = core.evaluate("__thinpack.ops.fail_sync()").unwrap_err();
    assert!(matches!(&op_error, CoreError::Backend(_)));
    check_exception(op_error.exception(), "TypeError", "bad sync");

    core.evaluate(
        "const handled = Promise.reject(new Error('handled')); handled.catch(() => {}); 0",
    )
    .expect("handled reject");
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(core.unhandled_rejections().expect("rejections"), []);

    core.evaluate("queueMicrotask(() => { throw new RangeError('job boom'); }); 0")
        .expect("schedule microtask");
    let job_error = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .unwrap_err();
    check_exception(job_error.exception(), "RangeError", "job boom");
}

#[tokio::test]
async fn dispatches_sync_async_lazy_and_tracks_host_results() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("ops")
            .op(test_ops::sync!("add", sync_add))
            .op(test_ops::async_op!("ready", ready_value))
            .op(test_ops::lazy_async!("lazy", ready_value))
            .op(test_ops::async_op!("delayed", delayed_add))
            .op(test_ops::async_op!("fail", failing_op)),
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
            .op(test_ops::async_op!("ready", ready_value))
            .op(test_ops::sync!("add", sync_add)),
    )
    .expect("register");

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
            .op(test_ops::async_op!("delayed", delayed_value))
            .op(test_ops::async_op_with_state!("never", state_take)),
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
    assert_eq!(core.take_promise_result(delayed), None);
    assert!(matches!(
        core.unref_promise(delayed),
        Err(CoreError::UnknownPromise(id)) if id == delayed
    ));
    assert!(matches!(
        core.cancel_promise(delayed),
        Err(CoreError::UnknownPromise(id)) if id == delayed
    ));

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
    assert!(matches!(
        core.cancel_promise(canceled),
        Err(CoreError::UnknownPromise(actual)) if actual == canceled
    ));
    assert!(matches!(
        core.cancel_promise(PromiseId(99)),
        Err(CoreError::UnknownPromise(PromiseId(99)))
    ));
}

#[tokio::test]
async fn cancels_promises_preserves_siblings_and_keeps_js_results_private() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("ops")
            .op(test_ops::async_op!("never", never_value))
            .op(test_ops::async_op!("delayed", delayed_value)),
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
async fn eager_and_lazy_ops_poll_on_schedule_and_chain_in_js() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("dispatch")
            .op(test_ops::async_op!("ready_value", ready_value))
            .op(test_ops::async_op!("delayed_add", delayed_add))
            .op(test_ops::async_op!("probe_eager", probe_eager))
            .op(test_ops::lazy_async!("probe_lazy", probe_lazy))
            .op(test_ops::lazy_async!("lazy_ready", lazy_ready))
            .op(test_ops::async_op!("failing_op", failing_op)),
    )
    .expect("register");
    POLLS.with(|c| c.set(0));
    assert_eq!(
        eval_text(
            &mut core,
            r#"
            globalThis.dispatchEvents = {};
            globalThis.trace = [];
            const ready = __thinpack.ops.ready_value();
            const delayed = __thinpack.ops.delayed_add(4, 6);
            const eager = __thinpack.ops.probe_eager();
            const lazy = __thinpack.ops.probe_lazy();
            ready.then((v) => { dispatchEvents.ready = v; });
            eager.then((v) => { dispatchEvents.eager = v; });
            lazy.then((v) => { dispatchEvents.lazy = v; });
            delayed
              .then((v) => { trace.push(`a:${v}`); return __thinpack.ops.lazy_ready(); })
              .then((v) => { trace.push(`b:${v}`); return __thinpack.ops.ready_value(); })
              .then((v) => { trace.push(`c:${v}`); });
            globalThis.rejection = "";
            __thinpack.ops.failing_op().then(
              () => { globalThis.rejection = "resolved"; },
              (e) => { globalThis.rejection = `${e.name}:${e.message}`; },
            );
            [
              ready instanceof Promise, delayed instanceof Promise,
              eager instanceof Promise, lazy instanceof Promise,
              Object.keys(dispatchEvents).length, trace.length,
            ].join("|");
            "#,
        ),
        "true|true|true|true|0|0"
    );
    assert_eq!(POLLS.with(Cell::get), 1, "eager polled, lazy not yet");
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(POLLS.with(Cell::get), 2, "eager and lazy polled once each");
    assert_eq!(
        eval_text(
            &mut core,
            r#"Object.keys(dispatchEvents).sort().map((k) => `${k}:${dispatchEvents[k]}`).join("|")"#,
        ),
        "eager:eager|lazy:lazy|ready:ready"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.trace.join('|')"),
        "a:10|b:true|c:ready"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.rejection"),
        "TypeError:boom"
    );
    assert_eq!(core.unhandled_rejections().expect("rejections"), []);
}

#[tokio::test]
async fn js_promise_controls_cancel_ref_and_unref() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("controls")
            .op(test_ops::lazy_async!("never_lazy", never_dropped))
            .op(test_ops::async_op!("never_eager", never_dropped))
            .op(test_ops::async_op!("ready_value", ready_value))
            .op(test_ops::async_op!("delayed_value", delayed_value)),
    )
    .expect("register");
    DROPS.with(|c| c.set(0));
    assert_eq!(
        eval_text(
            &mut core,
            r#"
            globalThis.lifecycle = [];
            const lazy = __thinpack.ops.never_lazy();
            const lazyFirst = __thinpack.cancelPromise(lazy);
            const lazySecond = __thinpack.cancelPromise(lazy);
            lazy.then(
              () => lifecycle.push("lazy:resolved"),
              (e) => lifecycle.push(`lazy:${e instanceof Error}|${e.name}|${e.message}`),
            );
            const eager = __thinpack.ops.never_eager();
            eager.then(() => lifecycle.push("eager:resolved"), (e) => lifecycle.push(`eager:${e.name}`));
            const eagerCancel = __thinpack.cancelPromise(eager);
            const ready = __thinpack.ops.ready_value();
            const readyCancel = __thinpack.cancelPromise(ready);
            const sibling = __thinpack.ops.delayed_value();
            sibling.then((v) => lifecycle.push(`sibling:${v}`));
            [
              lazyFirst, lazySecond, eagerCancel, readyCancel,
              __thinpack.cancelPromise(Promise.resolve()), __thinpack.cancelPromise({}),
              __thinpack.cancelPromise(null), __thinpack.cancelPromise(undefined),
              __thinpack.cancelPromise(123),
            ].join("|");
            "#,
        ),
        "true|false|true|false|false|false|false|false|false"
    );
    assert_eq!(DROPS.with(Cell::get), 2, "cancelled futures dropped");
    assert_eq!(eval_text(&mut core, "globalThis.lifecycle.join('|')"), "");
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.lifecycle.join('|')"),
        "lazy:true|AbortError|The operation was aborted|eager:AbortError|sibling:done"
    );
    assert_eq!(core.unhandled_rejections().expect("rejections"), []);

    assert_eq!(
        eval_text(
            &mut core,
            r#"
            globalThis.refTrace = [];
            const pending = __thinpack.ops.delayed_value();
            globalThis.pendingPromise = pending;
            pending.then((v) => globalThis.refTrace.push(`done:${v}`));
            [
              __thinpack.unrefPromise(pending), __thinpack.unrefPromise(pending),
              __thinpack.unrefPromise(Promise.resolve()), __thinpack.refPromise({}),
              __thinpack.refPromise(undefined), __thinpack.refPromise(123),
            ].join("|");
            "#,
        ),
        "true|true|false|false|false|false"
    );
    assert_eq!(
        idle_within(&mut core, Duration::from_millis(100)).await,
        LoopExit::Idle
    );
    assert_eq!(eval_text(&mut core, "globalThis.refTrace.join('|')"), "");
    assert_eq!(
        core.evaluate("__thinpack.refPromise(globalThis.pendingPromise)")
            .expect("ref"),
        Bool(true)
    );
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.refTrace.join('|')"),
        "done:done"
    );
    assert_eq!(
        eval_text(
            &mut core,
            r#"[__thinpack.refPromise(globalThis.pendingPromise), __thinpack.unrefPromise(globalThis.pendingPromise), __thinpack.cancelPromise(globalThis.pendingPromise)].join("|")"#,
        ),
        "false|false|false"
    );
}

#[tokio::test]
async fn exit_request_terminates_loop_ahead_of_work() {
    let mut core = test_core();
    core.register_extension(Extension::new("slow").op(test_ops::async_op!("never", never_value)))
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
    assert_eq!(
        eval_text(
            &mut core,
            r"
            globalThis.events = [];
            globalThis.t = setTimeout(() => events.push('t'), 1);
            globalThis.i = setImmediate(() => events.push('i'));
            [
              t.unref() === t, i.unref() === i,
              t.hasRef(), i.hasRef(), typeof t.refresh,
            ].join('|')
            ",
        ),
        "true|true|false|false|function"
    );
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(eval_text(&mut core, "globalThis.events.join(',')"), "");
    assert_eq!(
        eval_text(
            &mut core,
            "[t.ref() === t, i.ref() === i, t.hasRef(), i.hasRef()].join('|')",
        ),
        "true|true|true|true"
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(core.turn().await.expect("timer"), Turn::Work);
    assert_eq!(core.turn().await.expect("immediate"), Turn::Work);
    assert_eq!(eval_text(&mut core, "globalThis.events.join(',')"), "t,i");
}

#[tokio::test]
async fn timers_and_immediates_order_arguments_and_delay() {
    let mut core = test_core();
    assert_eq!(
        eval_text(
            &mut core,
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
        ),
        "sync"
    );
    let started = std::time::Instant::now();
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert!(started.elapsed() >= Duration::from_millis(15));
    assert_eq!(
        eval_text(&mut core, "globalThis.timerOrder.join('|')"),
        "sync|promise|microtask|immediate:one|immediate:two|timeout:x:2|after-timeout|late"
    );
}

#[tokio::test]
async fn timers_clear_interval_refresh_and_validation() {
    let mut core = test_core();
    assert_eq!(
        eval_text(
            &mut core,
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
        ),
        "true|false|true"
    );
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.clearLog.join('|')"),
        "zero|kept"
    );
    assert_eq!(
        core.evaluate("globalThis.intervalTicks").expect("ticks"),
        Number(3.0)
    );
    assert_eq!(
        core.evaluate("globalThis.intervalHandle.hasRef()")
            .expect("hasRef"),
        Bool(false)
    );
    assert_eq!(
        idle_within(&mut core, Duration::from_millis(100)).await,
        LoopExit::Idle
    );
    assert_eq!(
        core.evaluate("globalThis.intervalTicks").expect("ticks"),
        Number(3.0)
    );
    let invalid = core
        .evaluate("setTimeout('not a function', 0)")
        .unwrap_err();
    let ex = invalid.exception().expect("TypeError");
    assert_eq!(ex.name, "TypeError");
    assert_ne!(ex.message, "");

    core.evaluate(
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
    )
    .expect("refresh script");
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(
            &mut core,
            r##"[globalThis.refreshReturnsHandle === true, globalThis.refreshOrder.join("|")].join("#")"##,
        ),
        "true#short|refresher|other|refreshed"
    );
}

#[tokio::test]
async fn timer_and_immediate_callback_exceptions_surface_and_recover() {
    let mut core = test_core();
    let cases = [
        (
            r#"globalThis.exceptionTrace = []; setTimeout(() => { exceptionTrace.push("before"); throw new RangeError("timer boom"); }, 0); 0;"#,
            "RangeError",
            "timer boom",
        ),
        (
            "setImmediate(() => { throw new TypeError('immediate boom'); }); 0",
            "TypeError",
            "immediate boom",
        ),
        (
            r#"globalThis.intervalErrorTicks = 0; setInterval(() => { globalThis.intervalErrorTicks += 1; throw new Error("interval boom"); }, 1); 0;"#,
            "Error",
            "interval boom",
        ),
    ];
    for (script, name, message) in cases {
        core.evaluate(script).expect("schedule failing callback");
        let error = tokio::time::timeout(Duration::from_secs(5), core.run_until_idle())
            .await
            .expect("loop timed out")
            .unwrap_err();
        check_exception(error.exception(), name, message);
        assert_eq!(
            idle_within(&mut core, Duration::from_millis(100)).await,
            LoopExit::Idle
        );
    }
    assert_eq!(
        eval_text(&mut core, "globalThis.exceptionTrace.join('|')"),
        "before"
    );
    assert_eq!(
        core.evaluate("globalThis.intervalErrorTicks")
            .expect("interval ticks"),
        Number(1.0)
    );
}

#[tokio::test]
async fn unrefed_due_timer_runs_while_promise_waits_and_settles_race() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("ops").op(test_ops::async_op!("delayed", delayed_value)),
    )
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
    core.register_extension(Extension::new("ops").op(test_ops::async_op!("add", delayed_add)))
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

#[tokio::test]
async fn module_static_graph_evaluates_dependencies_once() {
    let mut core = test_core();
    let dep_source = r#"
    globalThis.moduleCounterEvals = (globalThis.moduleCounterEvals || 0) + 1;
    globalThis.moduleOrder = globalThis.moduleOrder || []; globalThis.moduleOrder.push("dep");
    export let count = globalThis.moduleCounterEvals;
    export function increment() { return count + 1; }
    "#;
    let dep = core.register_module("mod/dep.js", dep_source).expect("dep");
    let first = core
        .register_module(
            "mod/first.js",
            r#"
            import { count, increment } from "./dep.js";
            globalThis.moduleOrder.push("first");
            globalThis.firstResult = `${count}:${increment()}`;
            export const value = globalThis.firstResult;
            "#,
        )
        .expect("first");
    let second = core
        .register_module(
            "mod/second.js",
            r#"
            import { count } from "./dep.js";
            globalThis.moduleOrder.push("second");
            globalThis.secondResult = count;
            export const value = globalThis.secondResult;
            "#,
        )
        .expect("second");
    assert_eq!(
        (dep, first, second),
        (ModuleId(0), ModuleId(1), ModuleId(2))
    );
    assert!(matches!(
        core.register_module("mod/dep.js", "export const count = 999;"),
        Err(CoreError::ConflictingModuleSource(s)) if s == "mod/dep.js"
    ));
    assert_eq!(core.evaluate_module("mod/first.js").expect("first"), first);
    assert_eq!(
        core.evaluate_module("mod/second.js").expect("second"),
        second
    );
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.module_status(first).expect("s"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        core.module_status(second).expect("s"),
        ModuleStatus::Evaluated
    );
    assert_eq!(core.evaluate_module("mod/dep.js").expect("dep"), dep);
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(core.module_status(dep).expect("s"), ModuleStatus::Evaluated);
    assert_eq!(
        core.register_module("mod/dep.js", dep_source)
            .expect("same"),
        dep
    );
    assert_eq!(
        eval_text(
            &mut core,
            r#"[String(globalThis.moduleCounterEvals), globalThis.moduleOrder.join(","), typeof globalThis.firstResult, globalThis.firstResult, typeof globalThis.secondResult, String(globalThis.secondResult)].join("|")"#,
        ),
        "1|dep,first,second|string|1:2|number|1"
    );
}

#[derive(Default)]
struct HostLoaderState {
    resolved: RefCell<Vec<String>>,
    loaded: RefCell<Vec<String>>,
}

struct FullHostLoader {
    state: Rc<HostLoaderState>,
}

impl FullHostLoader {
    fn resolve_relative(specifier: &str, referrer: &str) -> String {
        let relative = matches!(specifier, "." | "..")
            || specifier.starts_with("./")
            || specifier.starts_with("../");
        if !relative {
            return specifier.to_owned();
        }
        let joined = match referrer.rsplit_once('/') {
            Some((directory, _)) if !directory.is_empty() => format!("{directory}/{specifier}"),
            _ => specifier.to_owned(),
        };
        let mut segments = Vec::new();
        for segment in joined.split('/') {
            match segment {
                "" | "." => {}
                ".." => {
                    segments.pop();
                }
                segment => segments.push(segment),
            }
        }
        segments.join("/")
    }
}

impl ModuleLoader for FullHostLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        let resolved = Self::resolve_relative(specifier, referrer);
        let canonical =
            host.call_global("__thinpack_test_resolve_hook__", &[&resolved, referrer])?;
        self.state.resolved.borrow_mut().push(canonical.clone());
        match canonical.as_str() {
            "host/resolve-fail.js" => {
                Err(JsError::range_error("resolve boom").with_code("ERR_RESOLVE_BOOM"))
            }
            "host/preloaded.js" => Ok(ResolvedModule::with_source(
                canonical,
                ModuleSource::javascript(
                    r#"
                    globalThis.hostPreloadedEvals = (globalThis.hostPreloadedEvals || 0) + 1;
                    export const preloaded = "preloaded";
                    "#,
                ),
            )),
            _ => Ok(ResolvedModule::new(canonical)),
        }
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
        self.state.loaded.borrow_mut().push(specifier.to_owned());
        match specifier {
            "host/main.js" => Ok(ModuleSource::javascript(
                r#"
                import { value, increment } from "./counter.js";
                import data from "./data.json";
                import { label } from "virtual:alias";
                import { preloaded } from "./preloaded.js";
                import { registered } from "./registered.js";
                globalThis.hostMainEvals = (globalThis.hostMainEvals || 0) + 1;
                const first = increment();
                const dyn = await import("./dynamic.js");
                let dynamicError;
                try {
                  await import("./load-fail.js");
                  dynamicError = "resolved";
                } catch (error) {
                  dynamicError = `${error.name}:${error.message}:${error.code}`;
                }
                globalThis.hostMainResult = [
                  value, first, data.name, data.items.length, label, preloaded, registered,
                  dyn.dynamicValue, dynamicError,
                ].join("|");
                export const result = globalThis.hostMainResult;
                "#,
            )),
            "host/counter.js" => Ok(ModuleSource::javascript(
                r"
                globalThis.hostCounterEvals = (globalThis.hostCounterEvals || 0) + 1;
                export let value = 0;
                export function increment() { value += 1; return value; }
                ",
            )),
            "host/alias.js" => Ok(ModuleSource::javascript(
                r#"import { increment } from "./counter.js"; export const label = `alias-${increment()}`;"#,
            )),
            "host/dynamic.js" => Ok(ModuleSource::javascript(
                r#"import { value, increment } from "./counter.js"; export const dynamicValue = `${value}:${increment()}`;"#,
            )),
            "host/data.json" => Ok(ModuleSource::json(
                r#"{"name":"host-data","items":[1,2,3]}"#,
            )),
            "host/bad.json" => Ok(ModuleSource::json("{ invalid")),
            "host/load-fail.js" => Err(JsError::type_error("load boom").with_code("ERR_LOAD_BOOM")),
            other => Err(JsError::generic(format!("unknown host module `{other}`"))),
        }
    }
}

#[tokio::test]
async fn host_module_loader_aliases_preloads_json_dynamic_imports_and_errors() {
    let mut core = test_core();
    core.evaluate(
        r#"
        globalThis.hostResolveHookCalls = 0;
        globalThis.__thinpack_test_resolve_hook__ = (specifier) => {
          globalThis.hostResolveHookCalls += 1;
          return specifier === "virtual:alias" ? "host/alias.js" : specifier;
        };
        0
        "#,
    )
    .expect("hook");
    let state = Rc::new(HostLoaderState::default());
    core.set_module_loader(Rc::new(FullHostLoader {
        state: Rc::clone(&state),
    }))
    .expect("set loader");
    core.register_module(
        "host/registered.js",
        r#"export const registered = "registered";"#,
    )
    .expect("registered");

    let main = core.evaluate_host_module("host/main.js").expect("main");
    assert_eq!(
        core.evaluate_host_module("host/main.js").expect("cached"),
        main
    );
    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.module_status(main).expect("status"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.hostMainResult"),
        "3|2|host-data|3|alias-1|preloaded|registered|2:3|TypeError:load boom:ERR_LOAD_BOOM"
    );
    assert_eq!(
        eval_text(
            &mut core,
            "[globalThis.hostCounterEvals, globalThis.hostMainEvals, globalThis.hostPreloadedEvals].join('|')",
        ),
        "1|1|1"
    );
    assert_eq!(
        core.evaluate("globalThis.hostResolveHookCalls > 0")
            .expect("hook calls"),
        Bool(true)
    );
    assert!(
        !state
            .resolved
            .borrow()
            .iter()
            .any(|s| s == "host/registered.js")
    );
    assert!(
        !state
            .loaded
            .borrow()
            .iter()
            .any(|s| s == "host/registered.js")
    );
    assert!(
        !state
            .loaded
            .borrow()
            .iter()
            .any(|s| s == "host/preloaded.js")
    );
    assert!(state.loaded.borrow().iter().any(|s| s == "host/main.js"));

    assert_host_loader_errors(&mut core).await;
}

async fn assert_host_loader_errors(core: &mut RuntimeCore) {
    let resolve_fail = core
        .evaluate_host_module("host/resolve-fail.js")
        .expect("resolve fail");
    let load_fail = core
        .evaluate_host_module("host/load-fail.js")
        .expect("load fail");
    let bad_json = core
        .evaluate_host_module("host/bad.json")
        .expect("bad json");
    assert_eq!(
        core.evaluate_host_module("host/bad.json")
            .expect("bad json cached"),
        bad_json
    );
    assert_eq!(idle(core).await, LoopExit::Idle);
    let ModuleStatus::Rejected(err) = core.module_status(resolve_fail).expect("status") else {
        panic!("expected rejected resolve-fail");
    };
    assert_eq!(
        (err.name.as_str(), err.message.as_str(), err.code.as_deref()),
        ("RangeError", "resolve boom", Some("ERR_RESOLVE_BOOM"))
    );
    let ModuleStatus::Rejected(err) = core.module_status(load_fail).expect("status") else {
        panic!("expected rejected load-fail");
    };
    assert_eq!(
        (err.name.as_str(), err.message.as_str(), err.code.as_deref()),
        ("TypeError", "load boom", Some("ERR_LOAD_BOOM"))
    );
    let ModuleStatus::Rejected(err) = core.module_status(bad_json).expect("status") else {
        panic!("expected rejected bad.json");
    };
    assert_eq!(err.name, "SyntaxError");
    assert_ne!(err.message, "");
    assert_eq!(core.unhandled_rejections().expect("rejections"), []);
}

#[tokio::test]
async fn modules_top_level_await_and_rejections() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("modules")
            .op(test_ops::async_op!("delayed_value", delayed_value))
            .op(test_ops::lazy_async!("lazy_ready", lazy_ready))
            .op(test_ops::async_op!("failing_op", failing_op)),
    )
    .expect("register");
    core.register_module("tla/dep.js", "export const suffix = '!';")
        .expect("dep");
    let main = core
        .register_module(
            "tla/main.js",
            r#"
            import { suffix } from "./dep.js";
            globalThis.tlaDone = false;
            const timerPart = await new Promise((r) => setTimeout(() => r("+timer"), 2));
            const value = await __thinpack.ops.delayed_value();
            const flag = await __thinpack.ops.lazy_ready();
            globalThis.tlaValue = `${value}${suffix}${timerPart}|${flag}`;
            globalThis.tlaDone = true;
            export const finalValue = globalThis.tlaValue;
            "#,
        )
        .expect("main");
    let sync_reject = core
        .register_module("tla/reject_sync.js", "throw new TypeError('module boom');")
        .expect("sync reject");
    let tla_reject = core
        .register_module(
            "tla/reject_tla.js",
            "const value = await __thinpack.ops.failing_op();\nglobalThis.tlaUnreachable = value;",
        )
        .expect("tla reject");

    assert_eq!(core.evaluate_module("tla/main.js").expect("main"), main);
    assert_eq!(core.module_status(main).expect("s"), ModuleStatus::Pending);
    assert_eq!(
        core.evaluate("globalThis.tlaDone").expect("done"),
        Bool(false)
    );
    core.evaluate_module("tla/reject_sync.js")
        .expect("sync reject");
    assert_eq!(
        core.evaluate_module("tla/reject_tla.js")
            .expect("tla reject"),
        tla_reject
    );
    assert_eq!(
        core.module_status(tla_reject).expect("s"),
        ModuleStatus::Pending
    );

    assert_eq!(idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.module_status(main).expect("s"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        core.evaluate("globalThis.tlaDone").expect("done"),
        Bool(true)
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.tlaValue"),
        "done!+timer|true"
    );
    let ModuleStatus::Rejected(err) = core.module_status(sync_reject).expect("s") else {
        panic!("expected rejected sync module");
    };
    check_exception(Some(&err), "TypeError", "module boom");
    let ModuleStatus::Rejected(err) = core.module_status(tla_reject).expect("s") else {
        panic!("expected rejected tla module");
    };
    check_exception(Some(&err), "TypeError", "boom");
    assert_eq!(
        eval_text(&mut core, "typeof globalThis.tlaUnreachable"),
        "undefined"
    );
    assert_eq!(core.unhandled_rejections().expect("rejections"), []);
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
            .op(test_ops::async_op_with_state!("take", state_take))
            .op(test_ops::lazy_async_with_state!("take_lazy", state_take)),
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

fn sync_state_increment(state: &mut OpState, args: &[OpValue]) -> OpValue {
    let id = *state.get::<ResourceId>().expect("counter id");
    let Some(counter) = state.get_resource_mut::<Counter>(id) else {
        return OpValue::error(JsError::generic("counter resource is missing"));
    };
    let [Number(delta)] = args else {
        return OpValue::error(JsError::type_error("increment expects one number"));
    };
    counter.value += delta;
    Number(counter.value)
}

fn sync_state_take_counter(state: &mut OpState, _args: &[OpValue]) -> OpValue {
    let id = *state.get::<ResourceId>().expect("counter id");
    let Some(counter) = state.take_resource::<Counter>(id) else {
        return OpValue::error(JsError::generic("counter resource is missing"));
    };
    Number(counter.value)
}

#[test]
fn sync_state_ops_mutate_and_take_resources() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("sync-state")
            .op(test_ops::sync_with_state!(
                "increment",
                sync_state_increment
            ))
            .op(test_ops::sync_with_state!(
                "take_counter",
                sync_state_take_counter
            )),
    )
    .expect("register");
    let counter_id = core.op_state_mut().insert_resource(Counter { value: 5.0 });
    core.op_state_mut().put(counter_id);

    assert_eq!(
        core.evaluate("__thinpack.ops.increment(7)").expect("inc"),
        Number(12.0)
    );
    assert_eq!(
        core.op_state().get_resource::<Counter>(counter_id),
        Some(&Counter { value: 12.0 })
    );
    assert_eq!(
        core.invoke(op_id(&core, "increment"), vec![Number(1.0)])
            .expect("host inc"),
        OpOutcome::Value(Number(13.0))
    );
    assert_eq!(
        eval_text(
            &mut core,
            r#"
            const value = __thinpack.ops.take_counter();
            let takeError = "";
            try { __thinpack.ops.take_counter(); }
            catch (error) { takeError = `${error.name}:${error.message}`; }
            `${value}|${takeError}`;
            "#,
        ),
        "13|Error:counter resource is missing"
    );
    assert!(!core.op_state().contains_resource(counter_id));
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
    core.register_extension(Extension::new("values").op(test_ops::sync!("echo", echo_one)))
        .expect("register");
    let echo = op_id(&core, "echo");
    let big = "1234567890123456789012345678901234567890";
    let negative = "-999999999999999999999999999999999999999";
    let values = [
        Void,
        Null,
        Bool(true),
        Number(42.5),
        BigInt(big.into()),
        BigInt(negative.into()),
        Text("hello".into()),
        Bytes(vec![9, 8, 7]),
        ArrayBuffer(vec![4, 5]),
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
fn js_and_op_values_round_trip_at_boundary() {
    let mut core = test_core();
    core.register_extension(
        Extension::new("values")
            .op(test_ops::sync!("echo", echo_one))
            .op(test_ops::sync!("fail_sync", sync_fail)),
    )
    .expect("register");
    let big = "1234567890123456789012345678901234567890";
    let negative = "-999999999999999999999999999999999999999";
    for (source, expected) in [
        ("void 0", Void),
        ("null", Null),
        ("true", Bool(true)),
        ("42.5", Number(42.5)),
        ("'hello'", Text("hello".into())),
        ("new Uint8Array([9, 8, 7])", Bytes(vec![9, 8, 7])),
        ("new Uint8Array([4, 5]).buffer", ArrayBuffer(vec![4, 5])),
        (
            "[1, 'two', null]",
            Array(vec![Number(1.0), Text("two".into()), Null]),
        ),
        (
            "({ answer: 42, items: ['a', {}] })",
            Object(vec![
                ("answer".into(), Number(42.0)),
                (
                    "items".into(),
                    Array(vec![Text("a".into()), Object(Vec::new())]),
                ),
            ]),
        ),
    ] {
        assert_eq!(core.evaluate(source).expect(source), expected);
    }
    assert_eq!(
        core.evaluate(&format!("{big}n")).expect("pos bigint"),
        BigInt(big.into())
    );
    assert_eq!(
        core.evaluate(&format!("{negative}n")).expect("neg bigint"),
        BigInt(negative.into())
    );
    assert_eq!(
        eval_text(
            &mut core,
            r#"
            const echo = __thinpack.ops.echo;
            const big = 1234567890123456789012345678901234567890n;
            const bytes = echo(new Uint8Array([9, 8, 7]));
            const buffer = echo(new Uint8Array([4, 5]).buffer);
            const source = new Uint8Array([9, 1, 2, 3, 8]);
            const view = echo(new Uint8Array(source.buffer, 1, 3));
            let errorSummary = "";
            try { __thinpack.ops.fail_sync(); } catch (e) { errorSummary = `${e.name}:${e.message}`; }
            [
              echo(undefined) === undefined, echo(null) === null,
              echo(true) === true, echo(42.5) === 42.5,
              echo(big) === big, echo("hello") === "hello",
              bytes instanceof Uint8Array && !(bytes instanceof ArrayBuffer) && Array.from(bytes).join(",") === "9,8,7",
              buffer instanceof ArrayBuffer && !(buffer instanceof Uint8Array) && Array.from(new Uint8Array(buffer)).join(",") === "4,5",
              view instanceof Uint8Array && Array.from(view).join(",") === "1,2,3",
              errorSummary,
            ].join("|");
            "#,
        ),
        "true|true|true|true|true|true|true|true|true|TypeError:bad sync"
    );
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
fn js_error_display_deduplicates_header_already_present_in_stack() {
    assert_eq!(
        JsError::generic("boom")
            .with_stack("Error: boom\n    at <anonymous> (/app/boom.js:1:11)")
            .to_string(),
        "Error: boom\n    at <anonymous> (/app/boom.js:1:11)"
    );
    assert_eq!(
        JsError::generic("boom")
            .with_stack("Error: boom")
            .to_string(),
        "Error: boom"
    );
    assert_eq!(
        JsError::generic("")
            .with_stack("Error\n    at <anonymous> (/app/boom.js:1:11)")
            .to_string(),
        "Error\n    at <anonymous> (/app/boom.js:1:11)"
    );
    assert_eq!(
        JsError::generic("Cannot find module 'x'")
            .with_code("MODULE_NOT_FOUND")
            .with_stack("Error: Cannot find module 'x'\n    at load (thinpack:loader:1:1)\n")
            .to_string(),
        "Error [MODULE_NOT_FOUND]: Cannot find module 'x'\n    at load (thinpack:loader:1:1)"
    );
    assert_eq!(
        JsError::generic("boom")
            .with_code("ERR_BOOM")
            .with_stack("Error [ERR_BOOM]: boom\n    at main.js:2:3")
            .to_string(),
        "Error [ERR_BOOM]: boom\n    at main.js:2:3"
    );
}

fn touch_tracked_state(state: &mut OpState, _args: &[OpValue]) -> OpValue {
    Bool(state.get::<TrackedResource>().is_some())
}

#[test]
fn dropping_runtime_core_releases_op_state_without_cycles() {
    let dropped = Rc::new(Cell::new(false));
    {
        let mut core = test_core();
        let flag = Rc::clone(&dropped);
        let ext = Extension::new("drop_state_test")
            .op(test_ops::sync_with_state!(
                "op_touch_state",
                touch_tracked_state
            ))
            .init_state(move |state| {
                state.put(TrackedResource(1, flag));
            });
        core.register_extension(ext).expect("register extension");
        assert_eq!(
            core.evaluate("__thinpack.ops.op_touch_state()")
                .expect("call stateful op"),
            Bool(true)
        );
    }
    assert!(
        dropped.get(),
        "RuntimeCore drop must release OpState without reference cycles"
    );
}
