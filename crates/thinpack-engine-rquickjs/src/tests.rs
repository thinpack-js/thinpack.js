use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use thinpack_engine::{
    CoreError, Extension, LoopExit, ModuleStatus, OpDecl, OpError, OpFuture, OpId, OpOutcome,
    OpState, OpValue, ResourceId, RuntimeCore, Turn,
};

use crate::{RQuickJsBackend, RQuickJsError};

#[tokio::test]
async fn passes_shared_engine_contract_suite() {
    let result = thinpack_engine_contract::run_suite(RQuickJsBackend::new).await;
    assert!(result.is_ok(), "shared contract suite failed: {result:?}");
}

fn test_core(extension: Extension) -> RuntimeCore<RQuickJsBackend> {
    let mut core = RuntimeCore::new(RQuickJsBackend::new()).expect("runtime creation");
    core.register_extension(extension)
        .expect("extension registration");
    core
}

fn eval_text(core: &mut RuntimeCore<RQuickJsBackend>, source: &str) -> String {
    match core.evaluate(source).expect("evaluation") {
        OpValue::Text(text) => text,
        other => panic!("expected text result, got {other:?}"),
    }
}

fn add_args(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Number(a), OpValue::Number(b)] => OpValue::Number(a + b),
        _ => OpValue::Error(OpError::named("TypeError", "add expects two numbers")),
    }
}

fn describe_args(args: &[OpValue]) -> OpValue {
    match args {
        [
            OpValue::Void,
            OpValue::Bool(flag),
            OpValue::Number(number),
            OpValue::Text(text),
        ] => OpValue::Text(format!("undefined|{flag}|{number}|{text}")),
        _ => OpValue::Error(OpError::new("unexpected arguments")),
    }
}

fn reverse_bytes(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Bytes(bytes)] => {
            let mut reversed = bytes.clone();
            reversed.reverse();
            OpValue::Bytes(reversed)
        }
        _ => OpValue::Error(OpError::named(
            "TypeError",
            "reverse_bytes expects Uint8Array",
        )),
    }
}

fn return_void(_args: &[OpValue]) -> OpValue {
    OpValue::Void
}

fn fail_sync(_args: &[OpValue]) -> OpValue {
    OpValue::Error(OpError::named("TypeError", "bad sync"))
}

fn delayed_add(args: Vec<OpValue>) -> OpFuture {
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        add_args(&args)
    })
}

fn ready_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::Text("ready".to_owned()) })
}

fn lazy_ready(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::Bool(true) })
}

fn failing_async(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async {
        tokio::task::yield_now().await;
        OpValue::Error(OpError::named("RangeError", "async boom"))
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
fn installs_sync_ops_and_converts_arguments_and_results() {
    let mut core = test_core(
        Extension::new("sync")
            .op(OpDecl::sync("add", add_args))
            .op(OpDecl::sync("describe", describe_args))
            .op(OpDecl::sync("reverse_bytes", reverse_bytes))
            .op(OpDecl::sync("return_void", return_void))
            .op(OpDecl::sync("fail_sync", fail_sync)),
    );

    assert_eq!(
        core.evaluate("typeof __thinpack.ops")
            .expect("bootstrap check"),
        OpValue::Text("object".to_owned())
    );

    let add = core.op_id("add").expect("add registered");
    assert_eq!(
        core.invoke(add, vec![OpValue::Number(1.0), OpValue::Number(2.0)])
            .expect("host invoke"),
        OpOutcome::Value(OpValue::Number(3.0))
    );

    let result = core
        .evaluate(
            r#"
            globalThis.syncChecks = [];
            globalThis.syncChecks.push(__thinpack.ops.add(2, 5) === 7);
            globalThis.syncChecks.push(
              __thinpack.ops.describe(undefined, true, 42.5, "hi") ===
                "undefined|true|42.5|hi"
            );
            globalThis.syncChecks.push(__thinpack.ops.return_void() === undefined);

            const reversed = __thinpack.ops.reverse_bytes(new Uint8Array([1, 2, 3]));
            globalThis.syncChecks.push(
              reversed instanceof Uint8Array &&
                Array.from(reversed).join(",") === "3,2,1"
            );

            let caught = null;
            try {
              __thinpack.ops.fail_sync();
            } catch (error) {
              caught = [error instanceof TypeError, error.name, error.message];
            }
            globalThis.syncChecks.push(
              caught !== null && caught[0] &&
                caught[1] === "TypeError" && caught[2] === "bad sync"
            );

            globalThis.syncSummary = globalThis.syncChecks.join("|");
            "ok";
            "#,
        )
        .expect("sync script");
    assert_eq!(result, OpValue::Text("ok".to_owned()));
    assert_eq!(
        eval_text(&mut core, "globalThis.syncSummary"),
        "true|true|true|true|true"
    );

    core.evaluate(
        r#"
        const messageOf = (fn) => {
          try {
            fn();
            return "no-error";
          } catch (error) {
            return error instanceof TypeError ? error.message : "wrong-error";
          }
        };
        globalThis.argErrors = [
          messageOf(() => __thinpack.ops.add({}, 1)),
          messageOf(() => __thinpack.ops.add([], 1)),
        ].join("|");
        0;
        "#,
    )
    .expect("argument error script");
    let argument_errors = eval_text(&mut core, "globalThis.argErrors");
    assert!(
        argument_errors.contains("unsupported JavaScript value of type `object`"),
        "{argument_errors}"
    );
    assert!(
        argument_errors.contains("unsupported JavaScript value of type `array`"),
        "{argument_errors}"
    );

    assert_eq!(core.evaluate("void 0").expect("void"), OpValue::Void);
    assert_eq!(core.evaluate("true").expect("bool"), OpValue::Bool(true));
    assert_eq!(
        core.evaluate("42.5").expect("number"),
        OpValue::Number(42.5)
    );
    assert_eq!(
        core.evaluate("'hello'").expect("string"),
        OpValue::Text("hello".to_owned())
    );
    assert_eq!(
        core.evaluate("new Uint8Array([9, 8])").expect("bytes"),
        OpValue::Bytes(vec![9, 8])
    );
    assert!(matches!(
        core.evaluate("({ answer: 42 })").unwrap_err(),
        CoreError::Backend(RQuickJsError::UnsupportedValue(_))
    ));
}

#[tokio::test]
async fn settles_async_and_lazy_promises_and_chains_then() {
    let mut core = test_core(
        Extension::new("async")
            .op(OpDecl::async_op("delayed_add", delayed_add))
            .op(OpDecl::async_op("ready_value", ready_value))
            .op(OpDecl::lazy_async("lazy_ready", lazy_ready)),
    );

    assert_eq!(
        core.evaluate(
            r#"
            globalThis.trace = [];
            const first = __thinpack.ops.delayed_add(4, 6);
            globalThis.firstIsPromise = first instanceof Promise;
            first
              .then((value) => {
                globalThis.trace.push("a:" + value);
                return __thinpack.ops.lazy_ready();
              })
              .then((value) => {
                globalThis.trace.push("b:" + value);
                return __thinpack.ops.ready_value();
              })
              .then((value) => {
                globalThis.trace.push("c:" + value);
              });
            globalThis.before = globalThis.trace.length;
            "started";
            "#,
        )
        .expect("async script"),
        OpValue::Text("started".to_owned())
    );
    assert_eq!(
        core.evaluate("globalThis.firstIsPromise")
            .expect("promise check"),
        OpValue::Bool(true)
    );
    assert_eq!(
        core.evaluate("globalThis.before").expect("before jobs"),
        OpValue::Number(0.0)
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.trace.join('|')"),
        "a:10|b:true|c:ready"
    );
}

#[tokio::test]
async fn rejects_promises_and_surfaces_script_exceptions() {
    let mut core = test_core(
        Extension::new("errors")
            .op(OpDecl::async_op("fail", failing_async))
            .op(OpDecl::sync("fail_sync", fail_sync)),
    );

    core.evaluate(
        r#"
        globalThis.rejection = "";
        __thinpack.ops.fail().then(
          () => {
            globalThis.rejection = "resolved";
          },
          (error) => {
            globalThis.rejection =
              `${error instanceof RangeError}|${error.name}|${error.message}`;
          }
        );
        0;
        "#,
    )
    .expect("rejection script");

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.rejection"),
        "true|RangeError|async boom"
    );

    let error = core.evaluate("__thinpack.ops.fail_sync()").unwrap_err();
    let exception = error.exception().expect("structured exception");
    assert_eq!(exception.name, "TypeError");
    assert_eq!(exception.message, "bad sync");
    assert!(
        exception
            .stack
            .as_deref()
            .is_some_and(|stack| !stack.is_empty())
    );
    match error {
        CoreError::Backend(RQuickJsError::JsException(exception)) => {
            assert_eq!(exception.name, "TypeError");
            assert_eq!(exception.message, "bad sync");
        }
        other => panic!("unexpected error: {other:?}"),
    }

    match core
        .evaluate("throw new SyntaxError('script boom')")
        .unwrap_err()
    {
        CoreError::Backend(RQuickJsError::JsException(exception)) => {
            assert_eq!(exception.name, "SyntaxError");
            assert_eq!(exception.message, "script boom");
            assert!(exception.stack.is_some());
        }
        other => panic!("unexpected error: {other:?}"),
    }

    match core.evaluate("throw 'raw oops'").unwrap_err() {
        CoreError::Backend(RQuickJsError::JsException(exception)) => {
            assert_eq!(exception.name, "Error");
            assert_eq!(exception.message, "raw oops");
            assert_eq!(exception.stack, None);
        }
        other => panic!("unexpected error: {other:?}"),
    }

    assert!(matches!(
        core.evaluate("({ answer: 42 })").unwrap_err(),
        CoreError::Backend(RQuickJsError::UnsupportedValue(_))
    ));
}

#[tokio::test]
async fn surfaces_job_exceptions_as_backend_errors() {
    let mut core = test_core(Extension::new("empty"));
    assert_eq!(
        core.evaluate("queueMicrotask(() => { throw new RangeError('job boom'); }); 0")
            .expect("queue job"),
        OpValue::Number(0.0)
    );

    match core.run_until_idle().await.unwrap_err() {
        CoreError::Backend(RQuickJsError::JsException(exception)) => {
            assert_eq!(exception.name, "RangeError");
            assert_eq!(exception.message, "job boom");
            assert!(exception.stack.is_some());
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn drains_microtasks_in_order_and_terminates_idle() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r#"
        globalThis.order = [];
        globalThis.done = false;
        Promise.resolve().then(() => {
          globalThis.order.push("promise");
        });
        queueMicrotask(() => {
          globalThis.order.push("micro");
        });
        queueMicrotask(() => {
          globalThis.order.push("micro2");
          Promise.resolve().then(() => {
            globalThis.order.push("promise2");
            globalThis.done = true;
          });
        });
        globalThis.order.push("sync");
        0;
        "#,
    )
    .expect("ordering script");

    assert_eq!(eval_text(&mut core, "globalThis.order.join('|')"), "sync");
    assert_eq!(core.turn().await.expect("work turn"), Turn::Work);
    assert_eq!(
        eval_text(&mut core, "globalThis.order.join('|')"),
        "sync|promise|micro|micro2|promise2"
    );
    assert_eq!(
        core.evaluate("globalThis.done").expect("done"),
        OpValue::Bool(true)
    );

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("idle loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(core.turn().await.expect("idle turn"), Turn::Idle);
}

#[tokio::test]
async fn unrefed_promises_do_not_keep_loop_alive() {
    let mut core =
        test_core(Extension::new("delay").op(OpDecl::async_op("delayed", delayed_value)));
    let delayed = core.op_id("delayed").expect("delayed registered");
    let OpOutcome::Promise(promise) = core.invoke(delayed, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };

    core.unref_promise(promise).expect("unref");
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("an unrefed promise must not keep the loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);

    core.ref_promise(promise).expect("ref");
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("a refed promise must settle")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert!(matches!(
        core.unref_promise(promise),
        Err(CoreError::UnknownPromise(id)) if id == promise
    ));
}

#[tokio::test]
async fn exit_request_terminates_loop_despite_refed_js_promise() {
    let mut core = test_core(Extension::new("slow").op(OpDecl::async_op("never", never_value)));
    core.evaluate("void __thinpack.ops.never(); 0")
        .expect("start op");

    core.request_exit(7);
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("exit must not wait for a pending op")
        .expect("loop");
    assert_eq!(exit, LoopExit::Exit(7));
}

#[tokio::test]
async fn observes_host_promise_settlements() {
    let mut core = test_core(
        Extension::new("async")
            .op(OpDecl::async_op("delayed_add", delayed_add))
            .op(OpDecl::async_op("failing", failing_async)),
    );

    let delayed = core.op_id("delayed_add").expect("delayed_add registered");
    let OpOutcome::Promise(promise) = core
        .invoke(delayed, vec![OpValue::Number(4.0), OpValue::Number(6.0)])
        .expect("invoke")
    else {
        panic!("async op must return a promise");
    };
    assert_eq!(core.take_promise_result(promise), None);
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(promise),
        Some(Ok(OpValue::Number(10.0)))
    );
    assert_eq!(core.take_promise_result(promise), None);

    let failing = core.op_id("failing").expect("failing registered");
    let OpOutcome::Promise(fail_promise) = core.invoke(failing, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(fail_promise),
        Some(Err(OpError::named("RangeError", "async boom")))
    );
    assert!(matches!(
        core.cancel_promise(fail_promise),
        Err(CoreError::UnknownPromise(id)) if id == fail_promise
    ));
}

#[tokio::test]
async fn cancels_host_promise_drops_future_and_rejects_through_backend() {
    let mut core =
        test_core(Extension::new("slow").op(OpDecl::async_op("guarded_never", guarded_never)));
    let guarded = core
        .op_id("guarded_never")
        .expect("guarded_never registered");
    let flag = install_drop_flag();
    let OpOutcome::Promise(promise) = core.invoke(guarded, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };
    assert!(!flag.get());

    core.cancel_promise(promise).expect("cancel");
    assert!(
        flag.get(),
        "canceling must drop the driver future synchronously"
    );
    let abort = OpError::named("AbortError", "The operation was aborted");
    assert_eq!(core.take_promise_result(promise), Some(Err(abort)));
    assert_eq!(core.take_promise_result(promise), None);
    assert!(matches!(
        core.cancel_promise(promise),
        Err(CoreError::UnknownPromise(id)) if id == promise
    ));
    assert!(matches!(
        core.cancel_promise(thinpack_engine::PromiseId(99)),
        Err(CoreError::UnknownPromise(id)) if id == thinpack_engine::PromiseId(99)
    ));

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("canceled promise must not keep the loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
}

#[test]
fn reports_unhandled_rejections() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate("Promise.reject(new TypeError('unhandled boom')); 0")
        .expect("reject script");

    let rejections = core.unhandled_rejections().expect("snapshot");
    assert_eq!(rejections.len(), 1);
    assert_eq!(rejections[0].name, "TypeError");
    assert_eq!(rejections[0].message, "unhandled boom");
    assert!(
        rejections[0]
            .stack
            .as_deref()
            .is_some_and(|stack| !stack.is_empty())
    );
    assert_eq!(
        core.unhandled_rejections().expect("repeated snapshot"),
        rejections
    );
}

#[test]
fn converts_non_error_rejection_reasons() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate("Promise.reject('plain reason'); 0")
        .expect("reject script");

    let rejections = core.unhandled_rejections().expect("snapshot");
    assert_eq!(rejections.len(), 1);
    assert_eq!(rejections[0].name, "Error");
    assert_eq!(rejections[0].message, "plain reason");
    assert_eq!(rejections[0].stack, None);
}

#[tokio::test]
async fn handled_rejections_are_not_reported() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r#"
        const handled = Promise.reject(new Error("handled"));
        handled.catch(() => {});
        0;
        "#,
    )
    .expect("handled rejection script");

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(core.unhandled_rejections().expect("snapshot").len(), 0);
}

#[test]
fn later_handling_clears_unhandled_rejection() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate("globalThis.later = Promise.reject(new RangeError('later boom')); 0")
        .expect("reject script");

    let rejections = core.unhandled_rejections().expect("snapshot");
    assert_eq!(rejections.len(), 1);
    assert_eq!(rejections[0].name, "RangeError");
    assert_eq!(rejections[0].message, "later boom");
    assert!(rejections[0].stack.is_some());

    core.evaluate("globalThis.later.catch(() => {}); 0")
        .expect("handler script");
    assert_eq!(core.unhandled_rejections().expect("snapshot").len(), 0);
}

#[tokio::test]
async fn evaluates_static_es_modules_and_caches_execution() {
    let mut core = test_core(Extension::new("empty"));
    let counter = core
        .register_module(
            "app/counter.js",
            r#"
            globalThis.counterEvals = (globalThis.counterEvals || 0) + 1;
            globalThis.order = globalThis.order || [];
            globalThis.order.push("counter");
            export const count = globalThis.counterEvals;
            export function increment() {
              return count + 1;
            }
            "#,
        )
        .expect("counter registration");
    let first = core
        .register_module(
            "app/first.js",
            r#"
            import { count, increment } from "./counter.js";
            globalThis.order.push("first");
            globalThis.firstResult = `${count}:${increment()}`;
            export const value = globalThis.firstResult;
            "#,
        )
        .expect("first registration");
    let second = core
        .register_module(
            "app/second.js",
            r#"
            import { count } from "./counter.js";
            globalThis.order.push("second");
            globalThis.secondResult = count;
            export const value = globalThis.secondResult;
            "#,
        )
        .expect("second registration");

    assert_eq!(counter, thinpack_engine::ModuleId(0));
    assert_eq!(first, thinpack_engine::ModuleId(1));
    assert_eq!(
        core.evaluate_module("app/first.js")
            .expect("first evaluation"),
        first
    );
    assert_eq!(
        core.module_status(first).expect("first status"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        core.evaluate_module("app/second.js")
            .expect("second evaluation"),
        second
    );
    assert_eq!(
        core.module_status(second).expect("second status"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        core.evaluate_module("app/first.js")
            .expect("repeated first evaluation"),
        first
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);

    assert_eq!(
        core.evaluate_module("app/counter.js")
            .expect("counter evaluation"),
        counter
    );
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.module_status(counter).expect("counter status"),
        ModuleStatus::Evaluated
    );

    assert_eq!(eval_text(&mut core, "String(globalThis.counterEvals)"), "1");
    assert_eq!(
        eval_text(&mut core, "globalThis.order.join(',')"),
        "counter,first,second"
    );
    assert_eq!(eval_text(&mut core, "globalThis.firstResult"), "1:2");
    assert_eq!(
        core.evaluate("globalThis.secondResult")
            .expect("second result"),
        OpValue::Number(1.0)
    );
}

#[tokio::test]
async fn awaits_top_level_await_on_async_ops() {
    let mut core = test_core(
        Extension::new("async")
            .op(OpDecl::async_op("delayed_value", delayed_value))
            .op(OpDecl::lazy_async("lazy_ready", lazy_ready)),
    );
    core.register_module("tla/dep.js", "export const suffix = '!';")
        .expect("dependency registration");
    let main = core
        .register_module(
            "tla/main.js",
            r#"
            import { suffix } from "./dep.js";
            globalThis.tlaDone = false;
            const value = await __thinpack.ops.delayed_value();
            const flag = await __thinpack.ops.lazy_ready();
            globalThis.tlaValue = `${value}${suffix}|${flag}`;
            globalThis.tlaDone = true;
            export const finalValue = globalThis.tlaValue;
            "#,
        )
        .expect("main registration");

    assert_eq!(
        core.evaluate_module("tla/main.js")
            .expect("tla evaluation start"),
        main
    );
    assert_eq!(
        core.module_status(main).expect("pending status"),
        ModuleStatus::Pending
    );
    assert_eq!(
        core.evaluate("globalThis.tlaDone").expect("before await"),
        OpValue::Bool(false)
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.module_status(main).expect("evaluated status"),
        ModuleStatus::Evaluated
    );
    assert_eq!(eval_text(&mut core, "globalThis.tlaValue"), "done!|true");
    assert_eq!(
        core.evaluate("globalThis.tlaDone").expect("after await"),
        OpValue::Bool(true)
    );
}

#[tokio::test]
async fn reports_module_rejections_and_top_level_await_failures() {
    let mut core =
        test_core(Extension::new("errors").op(OpDecl::async_op("failing_async", failing_async)));

    let sync = core
        .register_module("errors/sync.js", "throw new TypeError('module boom');")
        .expect("sync module registration");
    assert_eq!(
        core.evaluate_module("errors/sync.js")
            .expect("sync evaluation"),
        sync
    );
    match core.module_status(sync).expect("sync status") {
        ModuleStatus::Rejected(exception) => {
            assert_eq!(exception.name, "TypeError");
            assert_eq!(exception.message, "module boom");
            assert!(
                exception
                    .stack
                    .as_deref()
                    .is_some_and(|stack| !stack.is_empty())
            );
        }
        other => panic!("expected rejected sync module, got {other:?}"),
    }

    let tla = core
        .register_module(
            "errors/tla.js",
            r"
            const value = await __thinpack.ops.failing_async();
            globalThis.unreachable = value;
            ",
        )
        .expect("tla module registration");
    assert_eq!(
        core.evaluate_module("errors/tla.js")
            .expect("tla evaluation start"),
        tla
    );
    assert_eq!(
        core.module_status(tla).expect("pending status"),
        ModuleStatus::Pending
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    match core.module_status(tla).expect("tla status") {
        ModuleStatus::Rejected(exception) => {
            assert_eq!(exception.name, "RangeError");
            assert_eq!(exception.message, "async boom");
            assert!(
                exception
                    .stack
                    .as_deref()
                    .is_some_and(|stack| !stack.is_empty())
            );
        }
        other => panic!("expected rejected tla module, got {other:?}"),
    }
    assert_eq!(
        core.evaluate("typeof globalThis.unreachable")
            .expect("unreachable check"),
        OpValue::Text("undefined".to_owned())
    );
    assert_eq!(core.unhandled_rejections().expect("rejections").len(), 0);
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end scenario combining related module/op/timer assertions"
)]
async fn resolves_dynamic_imports_and_reports_unknown_imports() {
    let mut core = test_core(Extension::new("empty"));

    let unknown = core
        .register_module(
            "unknown/main.js",
            r#"
            import { value } from "./missing.js";
            export { value };
            "#,
        )
        .expect("unknown import module registration");
    assert_eq!(
        core.evaluate_module("unknown/main.js")
            .expect("unknown import evaluation"),
        unknown
    );
    match core.module_status(unknown).expect("unknown import status") {
        ModuleStatus::Rejected(exception) => {
            assert_eq!(exception.name, "ReferenceError");
            assert!(
                exception.message.contains("missing.js"),
                "{}",
                exception.message
            );
            assert!(
                exception.message.contains("not registered"),
                "{}",
                exception.message
            );
        }
        other => panic!("expected rejected unknown import, got {other:?}"),
    }

    core.register_module(
        "dyn/dep.js",
        r"
        globalThis.dynamicEvals = (globalThis.dynamicEvals || 0) + 1;
        export const value = 7;
        ",
    )
    .expect("dynamic dependency registration");
    let main = core
        .register_module(
            "dyn/main.js",
            r#"
            export const ns = await import("./dep.js");
            globalThis.dynamicValue = ns.value;
            "#,
        )
        .expect("dynamic main registration");
    let caught = core
        .register_module(
            "dyn/caught.js",
            r#"
            try {
              await import("./nope.js");
              globalThis.dynamicUnknown = "resolved";
            } catch (error) {
              globalThis.dynamicUnknown = `${error.name}:${error.message}`;
            }
            "#,
        )
        .expect("caught dynamic import registration");

    assert_eq!(
        core.evaluate_module("dyn/main.js")
            .expect("dynamic main evaluation"),
        main
    );
    assert_eq!(
        core.module_status(main).expect("pending dynamic status"),
        ModuleStatus::Pending
    );
    assert_eq!(
        core.evaluate_module("dyn/caught.js")
            .expect("caught dynamic evaluation"),
        caught
    );
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);

    assert_eq!(
        core.module_status(main).expect("dynamic main status"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        core.module_status(caught).expect("caught status"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        core.evaluate("globalThis.dynamicValue")
            .expect("dynamic value"),
        OpValue::Number(7.0)
    );
    assert_eq!(
        core.evaluate("globalThis.dynamicEvals")
            .expect("dynamic eval count"),
        OpValue::Number(1.0)
    );
    let dynamic_error = eval_text(&mut core, "globalThis.dynamicUnknown");
    assert!(
        dynamic_error.starts_with("ReferenceError:"),
        "{dynamic_error}"
    );
    assert!(dynamic_error.contains("nope.js"), "{dynamic_error}");
}

struct CounterResource {
    value: i64,
}

#[derive(Clone, Copy)]
struct CounterKey(ResourceId);

#[derive(Clone, Copy)]
struct TokenKeys {
    async_token: ResourceId,
    lazy_token: ResourceId,
}

struct TokenResource {
    value: i64,
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "test op only exchanges small integral JS numbers"
)]
fn state_increment(state: &mut OpState, args: &[OpValue]) -> OpValue {
    let Some(CounterKey(counter_id)) = state.get::<CounterKey>().copied() else {
        return OpValue::Error(OpError::new("counter is not configured"));
    };
    let Some(counter) = state.get_resource_mut::<CounterResource>(counter_id) else {
        return OpValue::Error(OpError::new("counter resource is missing"));
    };
    let delta = match args {
        [OpValue::Number(delta)] => *delta as i64,
        _ => return OpValue::Error(OpError::named("TypeError", "increment expects one number")),
    };
    counter.value += delta;
    OpValue::Number(counter.value as f64)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "test op returns small integral counter values"
)]
fn state_take_counter(state: &mut OpState, _args: &[OpValue]) -> OpValue {
    let Some(CounterKey(counter_id)) = state.get::<CounterKey>().copied() else {
        return OpValue::Error(OpError::new("counter is not configured"));
    };
    state
        .take_resource::<CounterResource>(counter_id)
        .map_or_else(
            || OpValue::Error(OpError::new("counter resource is missing")),
            |counter| OpValue::Number(counter.value as f64),
        )
}

fn state_async_token(state: &mut OpState, _args: Vec<OpValue>) -> OpFuture {
    let Some(keys) = state.get::<TokenKeys>().copied() else {
        return Box::pin(async { OpValue::Error(OpError::new("tokens are not configured")) });
    };
    let Some(token) = state.take_resource::<TokenResource>(keys.async_token) else {
        return Box::pin(async { OpValue::Error(OpError::new("async token is missing")) });
    };
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        OpValue::Text(format!("async:{}", token.value))
    })
}

fn state_lazy_token(state: &mut OpState, _args: Vec<OpValue>) -> OpFuture {
    let Some(keys) = state.get::<TokenKeys>().copied() else {
        return Box::pin(async { OpValue::Error(OpError::new("tokens are not configured")) });
    };
    let Some(token) = state.take_resource::<TokenResource>(keys.lazy_token) else {
        return Box::pin(async { OpValue::Error(OpError::new("lazy token is missing")) });
    };
    Box::pin(async move { OpValue::Text(format!("lazy:{}", token.value)) })
}

fn echo_rich_value(args: &[OpValue]) -> OpValue {
    match args {
        [
            value @ (OpValue::Null
            | OpValue::BigInt(_)
            | OpValue::ArrayBuffer(_)
            | OpValue::Bytes(_)),
        ] => value.clone(),
        _ => OpValue::Error(OpError::named("TypeError", "unexpected rich value")),
    }
}

fn reverse_array_buffer(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::ArrayBuffer(bytes)] => {
            let mut reversed = bytes.clone();
            reversed.reverse();
            OpValue::ArrayBuffer(reversed)
        }
        _ => OpValue::Error(OpError::named(
            "TypeError",
            "reverse_array_buffer expects ArrayBuffer or view",
        )),
    }
}

fn return_null(_args: &[OpValue]) -> OpValue {
    OpValue::Null
}

fn malformed_bigint(_args: &[OpValue]) -> OpValue {
    OpValue::BigInt("not-a-bigint".to_owned())
}

fn async_bigint(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::BigInt("184467440737095516160000000000000000000000".to_owned()) })
}

fn lazy_array_buffer(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::ArrayBuffer(vec![7, 8, 9]) })
}

#[tokio::test]
async fn state_aware_ops_use_resources_from_javascript() {
    let mut core = test_core(
        Extension::new("state")
            .op(OpDecl::sync_with_state("increment", state_increment))
            .op(OpDecl::sync_with_state("take_counter", state_take_counter))
            .op(OpDecl::async_op_with_state(
                "async_token",
                state_async_token,
            ))
            .op(OpDecl::lazy_async_with_state(
                "lazy_token",
                state_lazy_token,
            )),
    );

    let counter_id = core
        .op_state_mut()
        .insert_resource(CounterResource { value: 5 });
    core.op_state_mut().put(CounterKey(counter_id));
    let async_token = core
        .op_state_mut()
        .insert_resource(TokenResource { value: 11 });
    let lazy_token = core
        .op_state_mut()
        .insert_resource(TokenResource { value: 22 });
    core.op_state_mut().put(TokenKeys {
        async_token,
        lazy_token,
    });

    core.evaluate(
        r#"
        globalThis.stateChecks = [];
        globalThis.stateChecks.push(__thinpack.ops.increment(7) === 12);
        globalThis.stateTrace = [];
        const first = __thinpack.ops.async_token();
        const second = __thinpack.ops.lazy_token();
        Promise.all([first, second]).then((values) => {
          globalThis.stateTrace.push(values.join("|"));
        });
        "started";
        "#,
    )
    .expect("state script");
    assert_eq!(
        eval_text(&mut core, "globalThis.stateChecks.join('|')"),
        "true"
    );
    assert_eq!(
        core.op_state()
            .get_resource::<CounterResource>(counter_id)
            .map(|counter| counter.value),
        Some(12)
    );
    assert!(!core.op_state().contains_resource(async_token));
    assert!(!core.op_state().contains_resource(lazy_token));
    assert_eq!(eval_text(&mut core, "globalThis.stateTrace.join('|')"), "");

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.stateTrace.join('|')"),
        "async:11|lazy:22"
    );

    assert_eq!(
        core.evaluate(
            r#"
            const value = __thinpack.ops.take_counter();
            let takeError = "";
            try {
              __thinpack.ops.take_counter();
            } catch (error) {
              takeError = `${error.name}:${error.message}`;
            }
            globalThis.takeResult = `${value}|${takeError}`;
            0;
            "#,
        )
        .expect("take counter script"),
        OpValue::Number(0.0)
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.takeResult"),
        "12|Error:counter resource is missing"
    );
    assert!(!core.op_state().contains_resource(counter_id));
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end scenario combining related module/op/timer assertions"
)]
async fn converts_null_bigint_and_array_buffers_across_ops_and_scripts() {
    let mut core = test_core(
        Extension::new("rich")
            .op(OpDecl::sync("echo_rich", echo_rich_value))
            .op(OpDecl::sync("reverse_array_buffer", reverse_array_buffer))
            .op(OpDecl::sync("return_null", return_null))
            .op(OpDecl::sync("malformed_bigint", malformed_bigint))
            .op(OpDecl::async_op("async_bigint", async_bigint))
            .op(OpDecl::lazy_async("lazy_array_buffer", lazy_array_buffer)),
    );

    let echo_id = core.op_id("echo_rich").expect("echo_rich registered");
    for value in [
        OpValue::Null,
        OpValue::BigInt("1234567890123456789012345678901234567890".to_owned()),
        OpValue::BigInt("-999999999999999999999999999999999999999".to_owned()),
        OpValue::ArrayBuffer(vec![1, 2, 3]),
        OpValue::Bytes(vec![4, 5]),
    ] {
        assert_eq!(
            core.invoke(echo_id, vec![value.clone()])
                .expect("host invoke"),
            OpOutcome::Value(value)
        );
    }

    let result = core
        .evaluate(
            r#"
            globalThis.richChecks = [];
            richChecks.push(__thinpack.ops.return_null() === null);

            const big = 1234567890123456789012345678901234567890n;
            const negative = -999999999999999999999999999999999999999n;
            richChecks.push(__thinpack.ops.echo_rich(big) === big);
            richChecks.push(__thinpack.ops.echo_rich(negative) === negative);
            richChecks.push(
              __thinpack.ops.echo_rich(123456789012345678901234567890n) ===
                123456789012345678901234567890n
            );

            const source = new Uint8Array([9, 1, 2, 3, 8]);
            const byte_view = new Uint8Array(source.buffer, 1, 3);
            const echoed_view = __thinpack.ops.echo_rich(byte_view);
            richChecks.push(
              echoed_view instanceof Uint8Array &&
                Array.from(echoed_view).join(",") === "1,2,3"
            );
            const clamped_view = new Uint8ClampedArray(source.buffer, 1, 3);
            const reversed_view =
              __thinpack.ops.reverse_array_buffer(clamped_view);
            richChecks.push(
              reversed_view instanceof ArrayBuffer &&
                !(reversed_view instanceof Uint8Array) &&
                Array.from(new Uint8Array(reversed_view)).join(",") === "3,2,1"
            );
            const data_view = new DataView(source.buffer, 2, 2);
            const reversed_data_view =
              __thinpack.ops.reverse_array_buffer(data_view);
            richChecks.push(
              reversed_data_view instanceof ArrayBuffer &&
                Array.from(new Uint8Array(reversed_data_view)).join(",") === "3,2"
            );
            const reversed_buffer =
              __thinpack.ops.reverse_array_buffer(source.buffer);
            richChecks.push(
              reversed_buffer instanceof ArrayBuffer &&
                Array.from(new Uint8Array(reversed_buffer)).join(",") ===
                  "8,3,2,1,9"
            );
            const bytes = __thinpack.ops.echo_rich(new Uint8Array([4, 5]));
            richChecks.push(
              bytes instanceof Uint8Array &&
                Array.from(bytes).join(",") === "4,5"
            );

            let wrong_type = "";
            try {
              __thinpack.ops.echo_rich({});
            } catch (error) {
              wrong_type =
                error instanceof TypeError ? error.message : "wrong-error";
            }
            globalThis.richWrongType = wrong_type;

            let op_error = "";
            try {
              __thinpack.ops.echo_rich(1);
            } catch (error) {
              op_error = `${error.name}:${error.message}`;
            }
            globalThis.richOpError = op_error;

            let malformed = "";
            try {
              __thinpack.ops.malformed_bigint();
            } catch (error) {
              malformed = `${error.name}`;
            }
            globalThis.richMalformed = malformed;

            globalThis.richTrace = [];
            __thinpack.ops.async_bigint().then((value) => {
              richTrace.push(`${typeof value}:${String(value)}`);
            });
            __thinpack.ops.lazy_array_buffer().then((value) => {
              richTrace.push(
                `${value instanceof ArrayBuffer}:${Array.from(
                  new Uint8Array(value)
                ).join(",")}`
              );
            });
            "ok";
            "#,
        )
        .expect("rich script");
    assert_eq!(result, OpValue::Text("ok".to_owned()));
    assert_eq!(
        eval_text(&mut core, "globalThis.richChecks.join('|')"),
        "true|true|true|true|true|true|true|true|true"
    );
    let wrong_type = eval_text(&mut core, "globalThis.richWrongType");
    assert!(
        wrong_type.contains("unsupported JavaScript value of type `object`"),
        "{wrong_type}"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.richOpError"),
        "TypeError:unexpected rich value"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.richMalformed"),
        "SyntaxError"
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.richTrace.join('|')"),
        "bigint:184467440737095516160000000000000000000000|true:7,8,9"
    );

    assert_eq!(
        core.evaluate("null").expect("valueTypeOf null"),
        OpValue::Null
    );
    assert_eq!(core.evaluate("void 0").expect("void"), OpValue::Void);
    assert_eq!(
        core.evaluate("1234567890123456789012345678901234567890n")
            .expect("script bigint"),
        OpValue::BigInt("1234567890123456789012345678901234567890".to_owned())
    );
    assert_eq!(
        core.evaluate("-999999999999999999999999999999999999999n")
            .expect("negative script bigint"),
        OpValue::BigInt("-999999999999999999999999999999999999999".to_owned())
    );
    assert_eq!(
        core.evaluate("new Uint8Array([1, 2, 3]).buffer")
            .expect("script ArrayBuffer"),
        OpValue::ArrayBuffer(vec![1, 2, 3])
    );
    assert_eq!(
        core.evaluate(
            r"
            (() => {
              const buffer = new Uint8Array([9, 8, 7, 6]).buffer;
              return new DataView(buffer, 1, 2);
            })()
            ",
        )
        .expect("script DataView"),
        OpValue::ArrayBuffer(vec![8, 7])
    );
    assert!(matches!(
        core.evaluate("({ answer: 42 })").unwrap_err(),
        CoreError::Backend(RQuickJsError::UnsupportedValue(_))
    ));
}

#[test]
fn rolls_back_rquickjs_extension_installation_on_failure() {
    let mut core = RuntimeCore::new(RQuickJsBackend {
        fail_install_after: Some(1),
    })
    .expect("runtime creation");
    core.register_extension(Extension::new("base").op(OpDecl::sync("base_add", add_args)))
        .expect("base registration");

    let failing = Extension::new("failing")
        .op(OpDecl::sync("first", add_args))
        .op(OpDecl::sync("second", add_args))
        .op(OpDecl::sync("third", add_args));
    let error = core.register_extension(failing.clone()).unwrap_err();
    assert!(matches!(
        error,
        CoreError::Backend(RQuickJsError::InstallFailure(1))
    ));
    assert!(matches!(
        core.invoke(OpId(1), vec![OpValue::Number(1.0), OpValue::Number(2.0)]),
        Err(CoreError::UnknownOp(OpId(1)))
    ));
    assert_eq!(core.op_id("base_add"), Some(OpId(0)));
    for name in ["first", "second", "third"] {
        assert_eq!(core.op_id(name), None, "{name} must not be registered");
    }
    for id in [OpId(1), OpId(2), OpId(3)] {
        assert_eq!(core.op_decl(id).map(|decl| decl.name()), None);
    }
    assert_eq!(
        core.evaluate("__thinpack.ops.base_add(2, 5)")
            .expect("base op call"),
        OpValue::Number(7.0)
    );
    assert_eq!(
        eval_text(
            &mut core,
            r#"
            [
              typeof __thinpack.ops.first,
              typeof __thinpack.ops.second,
              typeof __thinpack.ops.third,
            ].join("|")
            "#,
        ),
        "undefined|undefined|undefined"
    );

    let duplicate = Extension::new("duplicate")
        .op(OpDecl::sync("first", add_args))
        .op(OpDecl::sync("base_add", add_args));
    assert!(matches!(
        core.register_extension(duplicate),
        Err(CoreError::DuplicateOp("base_add"))
    ));
    assert_eq!(core.op_id("first"), None);
    assert_eq!(
        core.evaluate("typeof __thinpack.ops.first")
            .expect("failed op lookup"),
        OpValue::Text("undefined".to_owned())
    );

    core.register_extension(failing)
        .expect("retry after rollback");
    assert_eq!(core.op_id("first"), Some(OpId(1)));
    assert_eq!(core.op_id("second"), Some(OpId(2)));
    assert_eq!(core.op_id("third"), Some(OpId(3)));
    assert_eq!(
        core.evaluate("__thinpack.ops.second(4, 6)")
            .expect("retried op call"),
        OpValue::Number(10.0)
    );
}

#[tokio::test]
async fn js_cancels_lazy_promise_before_poll_and_keeps_sibling() {
    let mut core = test_core(
        Extension::new("ops")
            .op(OpDecl::lazy_async("guarded_never", guarded_never))
            .op(OpDecl::async_op("delayed", delayed_value)),
    );
    let flag = install_drop_flag();

    core.evaluate(
        r#"
        globalThis.cancelEvents = [];
        const canceled = __thinpack.ops.guarded_never();
        globalThis.cancelFirst = __thinpack.cancelPromise(canceled);
        globalThis.cancelSecond = __thinpack.cancelPromise(canceled);
        canceled.then(
          () => {
            globalThis.cancelEvents.push("resolved");
          },
          (error) => {
            globalThis.cancelEvents.push(
              `${error instanceof Error}|${error.name}|${error.message}`
            );
          }
        );
        const sibling = __thinpack.ops.delayed();
        sibling.then((value) => {
          globalThis.cancelEvents.push(`sibling:${value}`);
        });
        globalThis.cancelUnknown = [
          __thinpack.cancelPromise(Promise.resolve()),
          __thinpack.cancelPromise({}),
          __thinpack.cancelPromise(null),
          __thinpack.cancelPromise(undefined),
        ].join("|");
        0;
        "#,
    )
    .expect("cancel script");
    assert!(
        flag.get(),
        "canceling an unpolled lazy future must drop it synchronously"
    );
    assert_eq!(
        core.evaluate("globalThis.cancelFirst")
            .expect("first cancel"),
        OpValue::Bool(true)
    );
    assert_eq!(
        core.evaluate("globalThis.cancelSecond")
            .expect("second cancel"),
        OpValue::Bool(false)
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.cancelUnknown"),
        "false|false|false|false"
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    let events = eval_text(&mut core, "globalThis.cancelEvents.join('|')");
    assert!(
        events.contains("true|AbortError|The operation was aborted"),
        "{events}"
    );
    assert!(events.contains("sibling:done"), "{events}");
    assert_eq!(core.unhandled_rejections().expect("rejections").len(), 0);
}

#[tokio::test]
async fn js_cancels_eager_promise_after_poll_and_rejects_abort_error() {
    let mut core =
        test_core(Extension::new("ops").op(OpDecl::async_op("guarded_never", guarded_never)));
    let flag = install_drop_flag();

    core.evaluate(
        r#"
        globalThis.polledEvents = [];
        globalThis.polledTarget = __thinpack.ops.guarded_never();
        globalThis.polledTarget.then(
          () => {
            globalThis.polledEvents.push("resolved");
          },
          (error) => {
            globalThis.polledEvents.push(
              `${error instanceof Error}|${error.name}|${error.message}`
            );
          }
        );
        0;
        "#,
    )
    .expect("start script");
    assert!(
        !flag.get(),
        "eagerly polled future must remain pending until canceled"
    );
    assert_eq!(
        core.evaluate(
            "globalThis.afterPollCancel = __thinpack.cancelPromise(globalThis.polledTarget); 0"
        )
        .expect("cancel script"),
        OpValue::Number(0.0)
    );
    assert!(
        flag.get(),
        "canceling a polled pending future must drop it synchronously"
    );
    assert_eq!(
        core.evaluate("globalThis.afterPollCancel")
            .expect("cancel result"),
        OpValue::Bool(true)
    );
    assert_eq!(
        core.evaluate("__thinpack.cancelPromise(globalThis.polledTarget)")
            .expect("double cancel"),
        OpValue::Bool(false)
    );

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("canceled promise must not keep loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.polledEvents.join('|')"),
        "true|AbortError|The operation was aborted"
    );
}

#[tokio::test]
async fn js_cancel_returns_false_for_settled_double_and_unknown_promises() {
    let mut core = test_core(
        Extension::new("ops")
            .op(OpDecl::async_op("ready_value", ready_value))
            .op(OpDecl::async_op("never", never_value)),
    );

    core.evaluate(
        r#"
        globalThis.readyPromise = __thinpack.ops.ready_value();
        globalThis.readyCancel = __thinpack.cancelPromise(globalThis.readyPromise);
        const pending = __thinpack.ops.never();
        globalThis.pendingFirstCancel = __thinpack.cancelPromise(pending);
        globalThis.pendingSecondCancel = __thinpack.cancelPromise(pending);
        pending.catch(() => {});
        globalThis.unknownCancel = [
          __thinpack.cancelPromise(Promise.resolve()),
          __thinpack.cancelPromise({}),
          __thinpack.cancelPromise(null),
          __thinpack.cancelPromise(123),
        ].join("|");
        0;
        "#,
    )
    .expect("cancel status script");
    assert_eq!(
        core.evaluate("globalThis.readyCancel")
            .expect("ready cancel"),
        OpValue::Bool(false)
    );
    assert_eq!(
        core.evaluate("globalThis.pendingFirstCancel")
            .expect("first pending cancel"),
        OpValue::Bool(true)
    );
    assert_eq!(
        core.evaluate("globalThis.pendingSecondCancel")
            .expect("second pending cancel"),
        OpValue::Bool(false)
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.unknownCancel"),
        "false|false|false|false"
    );

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.evaluate("__thinpack.cancelPromise(globalThis.readyPromise)")
            .expect("settled cancel"),
        OpValue::Bool(false)
    );
}

#[tokio::test]
async fn schedules_timeouts_after_microtasks_with_delay_and_arguments() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r#"
        globalThis.timerOrder = [];
        setTimeout((a, b) => {
          globalThis.timerOrder.push(`timeout:${a}:${b}`);
        }, 25, "x", 2);
        Promise.resolve().then(() => {
          globalThis.timerOrder.push("promise");
        });
        queueMicrotask(() => {
          globalThis.timerOrder.push("microtask");
        });
        setTimeout(() => {
          globalThis.timerOrder.push("zero");
          Promise.resolve().then(() => {
            globalThis.timerOrder.push("after-zero");
          });
        }, 0);
        globalThis.timerOrder.push("sync");
        0;
        "#,
    )
    .expect("timer scheduling script");
    assert_eq!(
        eval_text(&mut core, "globalThis.timerOrder.join('|')"),
        "sync"
    );

    let started = Instant::now();
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("timer loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert!(
        started.elapsed() >= Duration::from_millis(15),
        "a delayed timeout must not run immediately"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.timerOrder.join('|')"),
        "sync|promise|microtask|zero|after-zero|timeout:x:2"
    );
}

#[tokio::test]
async fn clear_timeout_cancels_pending_timers_and_validates_callbacks() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r#"
        globalThis.clearLog = [];
        const canceled = setTimeout(() => {
          clearLog.push("canceled");
        }, 5);
        clearTimeout(canceled);
        clearTimeout(canceled);
        clearTimeout(undefined);
        clearTimeout({});
        setTimeout(() => {
          clearLog.push("zero");
        }, 0);
        const kept = setTimeout(() => {
          clearLog.push("kept");
        }, 2);
        globalThis.clearKeptRef = kept.hasRef();
        0;
        "#,
    )
    .expect("clear timeout script");
    assert_eq!(
        core.evaluate("globalThis.clearKeptRef")
            .expect("kept hasRef"),
        OpValue::Bool(true)
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("clear loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.clearLog.join('|')"),
        "zero|kept"
    );

    match core
        .evaluate("setTimeout('not a function', 0)")
        .unwrap_err()
    {
        CoreError::Backend(RQuickJsError::JsException(exception)) => {
            assert_eq!(exception.name, "TypeError");
            assert_eq!(exception.message, "Callback must be a function");
        }
        other => panic!("unexpected error: {other:?}"),
    }
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("invalid callback must not schedule a timer")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
}

#[tokio::test]
async fn repeats_interval_and_stops_when_cleared_from_callback() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r"
        globalThis.intervalTicks = 0;
        globalThis.intervalHandle = setInterval(() => {
          globalThis.intervalTicks += 1;
          if (globalThis.intervalTicks === 3) {
            clearInterval(globalThis.intervalHandle);
          }
        }, 1);
        0;
        ",
    )
    .expect("interval script");

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("interval loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.intervalTicks")
            .expect("interval ticks"),
        OpValue::Number(3.0)
    );
    assert_eq!(
        core.evaluate("globalThis.intervalHandle.hasRef()")
            .expect("cleared interval hasRef"),
        OpValue::Bool(false)
    );

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("cleared interval must not keep loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.intervalTicks")
            .expect("interval ticks after idle"),
        OpValue::Number(3.0)
    );
}

#[tokio::test]
async fn schedules_immediates_after_sync_and_microtasks_and_cancels_them() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r#"
        globalThis.immediateOrder = [];
        setImmediate((a, b) => {
          globalThis.immediateOrder.push(`immediate:${a}:${b}`);
        }, "one", 2);
        const canceled = setImmediate(() => {
          globalThis.immediateOrder.push("canceled");
        });
        clearImmediate(canceled);
        queueMicrotask(() => {
          globalThis.immediateOrder.push("microtask");
        });
        Promise.resolve().then(() => {
          globalThis.immediateOrder.push("promise");
        });
        globalThis.immediateOrder.push("sync");
        0;
        "#,
    )
    .expect("immediate script");
    assert_eq!(
        eval_text(&mut core, "globalThis.immediateOrder.join('|')"),
        "sync"
    );

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("immediate loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.immediateOrder.join('|')"),
        "sync|microtask|promise|immediate:one:2"
    );
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end scenario combining related module/op/timer assertions"
)]
async fn ref_and_unref_control_timer_and_immediate_loop_liveness() {
    let mut timer_core = test_core(Extension::new("empty"));
    timer_core
        .evaluate(
            r#"
            globalThis.livenessEvents = [];
            globalThis.timerHandle = setTimeout(() => {
              globalThis.livenessEvents.push("timer");
            }, 5);
            globalThis.unrefTimerReturnsHandle =
              globalThis.timerHandle.unref() === globalThis.timerHandle;
            globalThis.timerRefAfterUnref = globalThis.timerHandle.hasRef();
            0;
            "#,
        )
        .expect("timer liveness script");
    assert_eq!(
        timer_core
            .evaluate("globalThis.unrefTimerReturnsHandle")
            .expect("timer unref chain"),
        OpValue::Bool(true)
    );
    assert_eq!(
        timer_core
            .evaluate("globalThis.timerRefAfterUnref")
            .expect("timer ref"),
        OpValue::Bool(false)
    );
    let exit = tokio::time::timeout(Duration::from_millis(100), timer_core.run_until_idle())
        .await
        .expect("unrefed timer must not keep loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut timer_core, "globalThis.livenessEvents.join('|')"),
        ""
    );

    timer_core
        .evaluate("globalThis.timerHandle.ref(); 0")
        .expect("ref timer");
    assert_eq!(
        timer_core
            .evaluate("globalThis.timerHandle.hasRef()")
            .expect("timer ref after ref"),
        OpValue::Bool(true)
    );
    let exit = tokio::time::timeout(Duration::from_secs(1), timer_core.run_until_idle())
        .await
        .expect("refed timer loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut timer_core, "globalThis.livenessEvents.join('|')"),
        "timer"
    );

    let mut immediate_core = test_core(Extension::new("empty"));
    immediate_core
        .evaluate(
            r#"
            globalThis.immediateEvents = [];
            globalThis.immediateHandle = setImmediate(() => {
              globalThis.immediateEvents.push("immediate");
            });
            globalThis.unrefImmediateReturnsHandle =
              globalThis.immediateHandle.unref() === globalThis.immediateHandle;
            globalThis.immediateRefAfterUnref = globalThis.immediateHandle.hasRef();
            0;
            "#,
        )
        .expect("immediate liveness script");
    assert_eq!(
        immediate_core
            .evaluate("globalThis.unrefImmediateReturnsHandle")
            .expect("immediate unref chain"),
        OpValue::Bool(true)
    );
    assert_eq!(
        immediate_core
            .evaluate("globalThis.immediateRefAfterUnref")
            .expect("immediate ref"),
        OpValue::Bool(false)
    );
    let exit = tokio::time::timeout(Duration::from_millis(100), immediate_core.run_until_idle())
        .await
        .expect("unrefed immediate must not keep loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut immediate_core, "globalThis.immediateEvents.join('|')"),
        ""
    );

    immediate_core
        .evaluate("globalThis.immediateHandle.ref(); 0")
        .expect("ref immediate");
    let exit = tokio::time::timeout(Duration::from_secs(1), immediate_core.run_until_idle())
        .await
        .expect("refed immediate loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut immediate_core, "globalThis.immediateEvents.join('|')"),
        "immediate"
    );
}

#[tokio::test]
async fn refresh_timer_reschedules_from_refresh_time() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r#"
        globalThis.refreshOrder = [];
        const later = setTimeout(() => {
          refreshOrder.push("refreshed");
        }, 5);
        setTimeout(() => {
          refreshOrder.push("other");
        }, 6);
        setTimeout(() => {
          refreshOrder.push("refresher");
          globalThis.refreshReturnsHandle = later.refresh() === later;
        }, 2);
        setTimeout(() => {
          refreshOrder.push("short");
        }, 1);
        0;
        "#,
    )
    .expect("refresh script");

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("refresh loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.refreshReturnsHandle")
            .expect("refresh chain"),
        OpValue::Bool(true)
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.refreshOrder.join('|')"),
        "short|refresher|other|refreshed"
    );
}

#[tokio::test]
async fn timer_callbacks_invoke_async_ops_and_modules_await_timers() {
    let mut core =
        test_core(Extension::new("ops").op(OpDecl::async_op("delayed_add", delayed_add)));
    let module = core
        .register_module(
            "timer/main.js",
            r#"
            const value = await new Promise((resolve) => {
              setTimeout(() => resolve("from-timer"), 2);
            });
            globalThis.timerModuleValue = value;
            "#,
        )
        .expect("timer module registration");
    assert_eq!(
        core.evaluate_module("timer/main.js")
            .expect("timer module evaluation"),
        module
    );
    assert_eq!(
        core.module_status(module).expect("pending timer module"),
        ModuleStatus::Pending
    );

    core.evaluate(
        r#"
        globalThis.timerOpTrace = [];
        setTimeout(() => {
          timerOpTrace.push("timer");
          __thinpack.ops.delayed_add(4, 6).then((value) => {
            timerOpTrace.push(`op:${value}`);
          });
        }, 1);
        0;
        "#,
    )
    .expect("timer op script");

    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("timer op/module loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.module_status(module).expect("evaluated timer module"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.timerModuleValue"),
        "from-timer"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.timerOpTrace.join('|')"),
        "timer|op:10"
    );
    assert_eq!(core.unhandled_rejections().expect("rejections").len(), 0);
}

#[tokio::test]
async fn callback_exceptions_surface_and_remove_failed_timers() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r#"
        globalThis.exceptionTrace = [];
        setTimeout(() => {
          exceptionTrace.push("before");
          throw new RangeError("timer boom");
        }, 0);
        0;
        "#,
    )
    .expect("throw timeout script");

    match tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("timeout loop timed out")
    {
        Err(CoreError::Backend(RQuickJsError::JsException(exception))) => {
            assert_eq!(exception.name, "RangeError");
            assert_eq!(exception.message, "timer boom");
            assert!(exception.stack.is_some());
        }
        other => panic!("unexpected timeout result: {other:?}"),
    }
    assert_eq!(
        eval_text(&mut core, "globalThis.exceptionTrace.join('|')"),
        "before"
    );
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("failed timeout must be removed")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);

    core.evaluate("setImmediate(() => { throw new TypeError('immediate boom'); }); 0")
        .expect("throw immediate script");
    match tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("immediate loop timed out")
    {
        Err(CoreError::Backend(RQuickJsError::JsException(exception))) => {
            assert_eq!(exception.name, "TypeError");
            assert_eq!(exception.message, "immediate boom");
            assert!(exception.stack.is_some());
        }
        other => panic!("unexpected immediate result: {other:?}"),
    }
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("failed immediate must be removed")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);

    core.evaluate(
        r#"
        globalThis.intervalErrorTicks = 0;
        setInterval(() => {
          globalThis.intervalErrorTicks += 1;
          throw new Error("interval boom");
        }, 1);
        0;
        "#,
    )
    .expect("throw interval script");
    match tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("interval error loop timed out")
    {
        Err(CoreError::Backend(RQuickJsError::JsException(exception))) => {
            assert_eq!(exception.name, "Error");
            assert_eq!(exception.message, "interval boom");
        }
        other => panic!("unexpected interval result: {other:?}"),
    }
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("failed interval must be removed")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.intervalErrorTicks")
            .expect("interval error ticks"),
        OpValue::Number(1.0)
    );
}

#[tokio::test]
async fn clears_intervals_and_releases_timers_on_teardown() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r"
        globalThis.cleanupTicks = 0;
        globalThis.cleanupInterval = setInterval(() => {
          globalThis.cleanupTicks += 1;
        }, 1);
        0;
        ",
    )
    .expect("cleanup interval script");

    for _ in 0..3 {
        let turn = tokio::time::timeout(Duration::from_secs(1), core.turn())
            .await
            .expect("cleanup turn timed out")
            .expect("turn");
        assert_eq!(turn, Turn::Work);
    }
    assert_eq!(
        core.evaluate("globalThis.cleanupTicks")
            .expect("cleanup ticks"),
        OpValue::Number(3.0)
    );

    core.evaluate("clearInterval(globalThis.cleanupInterval); 0")
        .expect("clear cleanup interval");
    assert_eq!(
        core.evaluate("globalThis.cleanupInterval.hasRef()")
            .expect("cleared cleanup handle"),
        OpValue::Bool(false)
    );
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("cleared interval must not keep loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.cleanupTicks")
            .expect("cleanup ticks after idle"),
        OpValue::Number(3.0)
    );

    core.evaluate("globalThis.orphanInterval = setInterval(() => {}, 1); 0")
        .expect("orphan interval script");
    drop(core);

    let mut fresh = test_core(Extension::new("empty"));
    assert_eq!(
        fresh
            .evaluate("typeof setTimeout === 'function'")
            .expect("fresh runtime"),
        OpValue::Bool(true)
    );
    assert_eq!(fresh.turn().await.expect("fresh idle turn"), Turn::Idle);
}

#[tokio::test]
async fn js_unref_and_ref_control_loop_liveness_until_settlement() {
    let mut core =
        test_core(Extension::new("delay").op(OpDecl::async_op("delayed", delayed_value)));

    core.evaluate(
        r#"
        globalThis.refTrace = [];
        const pending = __thinpack.ops.delayed();
        globalThis.pendingPromise = pending;
        pending.then((value) => {
          globalThis.refTrace.push(`done:${value}`);
        });
        globalThis.unrefFirst = __thinpack.unrefPromise(pending);
        globalThis.unrefSecond = __thinpack.unrefPromise(pending);
        globalThis.unknownRefs = [
          __thinpack.unrefPromise(Promise.resolve()),
          __thinpack.refPromise({}),
          __thinpack.refPromise(undefined),
        ].join("|");
        0;
        "#,
    )
    .expect("unref script");
    assert_eq!(
        core.evaluate("globalThis.unrefFirst").expect("unref first"),
        OpValue::Bool(true)
    );
    assert_eq!(
        core.evaluate("globalThis.unrefSecond")
            .expect("unref second"),
        OpValue::Bool(true)
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.unknownRefs"),
        "false|false|false"
    );

    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("unrefed promise must not keep loop alive")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.refTrace.join('|')"),
        "",
        "unrefed promise must remain pending until refed"
    );

    assert_eq!(
        core.evaluate("__thinpack.refPromise(globalThis.pendingPromise)")
            .expect("ref promise"),
        OpValue::Bool(true)
    );
    let exit = tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("refed promise must settle")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.refTrace.join('|')"),
        "done:done"
    );
    assert_eq!(
        core.evaluate(
            r#"
            [
              __thinpack.refPromise(globalThis.pendingPromise),
              __thinpack.unrefPromise(globalThis.pendingPromise),
              __thinpack.cancelPromise(globalThis.pendingPromise),
            ].join("|")
            "#,
        )
        .expect("settled lifecycle controls"),
        OpValue::Text("false|false|false".to_owned())
    );
}
