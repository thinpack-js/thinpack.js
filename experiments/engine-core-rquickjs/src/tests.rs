use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use engine_core::{
    CoreError, Extension, LoopExit, ModuleStatus, OpDecl, OpError, OpFuture, OpOutcome, OpValue,
    RuntimeCore, Turn,
};

use crate::{RQuickJsBackend, RQuickJsError};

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
          messageOf(() => __thinpack.ops.add(null, 1)),
        ].join("|");
        0;
        "#,
    )
    .expect("argument error script");
    let argument_errors = eval_text(&mut core, "globalThis.argErrors");
    assert!(
        argument_errors.contains("unsupported op argument type `object`"),
        "{argument_errors}"
    );
    assert!(
        argument_errors.contains("unsupported op argument type `null`"),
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
        core.cancel_promise(engine_core::PromiseId(99)),
        Err(CoreError::UnknownPromise(id)) if id == engine_core::PromiseId(99)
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
    assert!(core.unhandled_rejections().expect("snapshot").is_empty());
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
    assert!(core.unhandled_rejections().expect("snapshot").is_empty());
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

    assert_eq!(counter, engine_core::ModuleId(0));
    assert_eq!(first, engine_core::ModuleId(1));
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
            r#"
            const value = await __thinpack.ops.failing_async();
            globalThis.unreachable = value;
            "#,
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
    assert!(core.unhandled_rejections().expect("rejections").is_empty());
}

#[tokio::test]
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
        r#"
        globalThis.dynamicEvals = (globalThis.dynamicEvals || 0) + 1;
        export const value = 7;
        "#,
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
