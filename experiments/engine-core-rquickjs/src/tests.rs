use std::time::Duration;

use engine_core::{
    CoreError, Extension, LoopExit, OpDecl, OpError, OpFuture, OpOutcome, OpValue, RuntimeCore,
    Turn,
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
        core.evaluate("typeof Deno.core.ops")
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
            globalThis.syncChecks.push(Deno.core.ops.add(2, 5) === 7);
            globalThis.syncChecks.push(
              Deno.core.ops.describe(undefined, true, 42.5, "hi") ===
                "undefined|true|42.5|hi"
            );
            globalThis.syncChecks.push(Deno.core.ops.return_void() === undefined);

            const reversed = Deno.core.ops.reverse_bytes(new Uint8Array([1, 2, 3]));
            globalThis.syncChecks.push(
              reversed instanceof Uint8Array &&
                Array.from(reversed).join(",") === "3,2,1"
            );

            let caught = null;
            try {
              Deno.core.ops.fail_sync();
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
          messageOf(() => Deno.core.ops.add({}, 1)),
          messageOf(() => Deno.core.ops.add(null, 1)),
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
            const first = Deno.core.ops.delayed_add(4, 6);
            globalThis.firstIsPromise = first instanceof Promise;
            first
              .then((value) => {
                globalThis.trace.push("a:" + value);
                return Deno.core.ops.lazy_ready();
              })
              .then((value) => {
                globalThis.trace.push("b:" + value);
                return Deno.core.ops.ready_value();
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
        Deno.core.ops.fail().then(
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

    match core.evaluate("Deno.core.ops.fail_sync()").unwrap_err() {
        CoreError::Backend(RQuickJsError::JsException(exception)) => {
            assert_eq!(exception.name, "TypeError");
            assert_eq!(exception.message, "bad sync");
            assert!(
                exception
                    .stack
                    .as_deref()
                    .is_some_and(|stack| !stack.is_empty())
            );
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
    core.evaluate("void Deno.core.ops.never(); 0")
        .expect("start op");

    core.request_exit(7);
    let exit = tokio::time::timeout(Duration::from_millis(100), core.run_until_idle())
        .await
        .expect("exit must not wait for a pending op")
        .expect("loop");
    assert_eq!(exit, LoopExit::Exit(7));
}
