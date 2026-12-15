use std::time::Duration;

use thinpack_engine::{
    CoreError, Extension, LoopExit, ModuleStatus, OpDecl, OpError, OpFuture, OpId, OpOutcome,
    OpValue, RuntimeCore, Turn,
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

async fn run_idle(core: &mut RuntimeCore<RQuickJsBackend>) -> LoopExit {
    tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop")
}

fn add_args(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Number(a), OpValue::Number(b)] => OpValue::Number(a + b),
        _ => OpValue::Error(OpError::named("TypeError", "add expects two numbers")),
    }
}

fn delayed_add(args: Vec<OpValue>) -> OpFuture {
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        add_args(&args)
    })
}

fn failing_async(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::Error(OpError::named("RangeError", "async boom")) })
}

fn never_value(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(std::future::pending::<OpValue>())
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

fn malformed_bigint(_args: &[OpValue]) -> OpValue {
    OpValue::BigInt("not-a-bigint".to_owned())
}

fn async_bigint(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::BigInt("184467440737095516160000000000000000000000".to_owned()) })
}

fn lazy_array_buffer(_args: Vec<OpValue>) -> OpFuture {
    Box::pin(async { OpValue::ArrayBuffer(vec![7, 8, 9]) })
}

#[test]
fn installs_extension_atomically_and_rolls_back_injected_failure() {
    let mut core = RuntimeCore::new(RQuickJsBackend {
        fail_install_after: Some(1),
    })
    .expect("runtime creation");
    core.register_extension(Extension::new("base").op(OpDecl::sync("base_add", add_args)))
        .expect("base registration");

    let failing = || {
        Extension::new("failing")
            .op(OpDecl::sync("first", add_args))
            .op(OpDecl::sync("second", add_args))
            .op(OpDecl::sync("third", add_args))
    };
    let error = core.register_extension(failing()).unwrap_err();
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
            r#"[typeof __thinpack.ops.first, typeof __thinpack.ops.second,
                typeof __thinpack.ops.third].join("|")"#,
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

    core.register_extension(failing())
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

#[test]
fn runs_extension_startup_scripts_and_initializes_state() {
    struct Marker(u32);

    fn double(args: &[OpValue]) -> OpValue {
        match args {
            [OpValue::Number(value)] => OpValue::Number(value * 2.0),
            _ => OpValue::Error(OpError::named("TypeError", "double expects one number")),
        }
    }

    let mut core = RuntimeCore::new(RQuickJsBackend::new()).expect("runtime creation");
    let extension = Extension::new("startup")
        .op(OpDecl::sync("double", double))
        .js_file(thinpack_engine::ExtensionFileSource::new(
            "startup.js",
            "globalThis.startupValue = __thinpack.ops.double(21);",
        ))
        .init_state(|state| {
            state.put(Marker(7));
        });
    core.register_extension(extension)
        .expect("extension registration");
    assert_eq!(
        core.evaluate("globalThis.startupValue")
            .expect("startup script result"),
        OpValue::Number(42.0)
    );
    assert_eq!(core.op_state().borrow::<Marker>().0, 7);
}

#[tokio::test]
async fn converts_rich_values_through_views_bigints_and_promises() {
    let mut core = test_core(
        Extension::new("rich")
            .op(OpDecl::sync("reverse_array_buffer", reverse_array_buffer))
            .op(OpDecl::sync("malformed_bigint", malformed_bigint))
            .op(OpDecl::async_op("async_bigint", async_bigint))
            .op(OpDecl::lazy_async("lazy_array_buffer", lazy_array_buffer)),
    );

    let result = core
        .evaluate(
            r#"
            globalThis.richChecks = [];
            const source = new Uint8Array([9, 1, 2, 3, 8]);
            const bytesOf = (buffer) => Array.from(new Uint8Array(buffer)).join(",");
            const view = __thinpack.ops.reverse_array_buffer(new Uint8ClampedArray(source.buffer, 1, 3));
            richChecks.push(view instanceof ArrayBuffer && !(view instanceof Uint8Array) && bytesOf(view) === "3,2,1");
            const data = __thinpack.ops.reverse_array_buffer(new DataView(source.buffer, 2, 2));
            richChecks.push(data instanceof ArrayBuffer && bytesOf(data) === "3,2");
            const buffer = __thinpack.ops.reverse_array_buffer(source.buffer);
            richChecks.push(buffer instanceof ArrayBuffer && bytesOf(buffer) === "8,3,2,1,9");
            let malformed = "";
            try { __thinpack.ops.malformed_bigint(); } catch (error) { malformed = error.name; }
            globalThis.richMalformed = malformed;
            let wrongType = "";
            try { __thinpack.ops.reverse_array_buffer(() => {}); } catch (error) {
              wrongType = error instanceof TypeError ? error.message : "wrong-error";
            }
            globalThis.richWrongType = wrongType;
            globalThis.richTrace = [];
            __thinpack.ops.async_bigint().then((value) => {
              richTrace.push(`${typeof value}:${String(value)}`);
            });
            __thinpack.ops.lazy_array_buffer().then((value) => {
              richTrace.push(`${value instanceof ArrayBuffer}:${bytesOf(value)}`);
            });
            "ok";
            "#,
        )
        .expect("rich script");
    assert_eq!(result, OpValue::Text("ok".to_owned()));
    assert_eq!(
        eval_text(&mut core, "globalThis.richChecks.join('|')"),
        "true|true|true"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.richMalformed"),
        "SyntaxError"
    );
    let wrong_type = eval_text(&mut core, "globalThis.richWrongType");
    assert!(
        wrong_type.contains("unsupported JavaScript value of type `function`"),
        "{wrong_type}"
    );
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.richTrace.join('|')"),
        "bigint:184467440737095516160000000000000000000000|true:7,8,9"
    );
    assert_eq!(
        core.evaluate(
            r"(() => {
              const buffer = new Uint8Array([9, 8, 7, 6]).buffer;
              return new DataView(buffer, 1, 2);
            })()",
        )
        .expect("script DataView"),
        OpValue::ArrayBuffer(vec![8, 7])
    );
}

#[test]
fn maps_raw_script_throws_and_rejects_unsupported_script_results() {
    let mut core = test_core(Extension::new("empty"));
    match core.evaluate("throw 'raw oops'").unwrap_err() {
        CoreError::Backend(RQuickJsError::JsException(exception)) => {
            assert_eq!(exception.name, "Error");
            assert_eq!(exception.message, "raw oops");
            assert_eq!(exception.stack, None);
        }
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(matches!(
        core.evaluate("(() => {})").unwrap_err(),
        CoreError::Backend(RQuickJsError::UnsupportedValue(_))
    ));
    assert!(matches!(
        core.evaluate("Symbol('x')").unwrap_err(),
        CoreError::Backend(RQuickJsError::UnsupportedValue(_))
    ));
}

#[test]
fn round_trips_structured_values_and_skips_non_enumerable_properties() {
    fn echo_value(args: &[OpValue]) -> OpValue {
        match args {
            [value] => value.clone(),
            _ => OpValue::Error(OpError::named("TypeError", "echo expects one value")),
        }
    }

    let mut core = test_core(Extension::new("structured").op(OpDecl::sync("echo", echo_value)));
    let object = OpValue::Object(vec![
        ("answer".into(), OpValue::Number(42.0)),
        (
            "list".into(),
            OpValue::Array(vec![
                OpValue::Number(1.0),
                OpValue::Text("two".into()),
                OpValue::Null,
                OpValue::Bool(true),
            ]),
        ),
        (
            "nested".into(),
            OpValue::Object(vec![
                ("ok".into(), OpValue::Bool(false)),
                ("bytes".into(), OpValue::Bytes(vec![1, 2])),
            ]),
        ),
    ]);
    assert_eq!(
        core.evaluate(
            r#"
            (() => {
              const symbol = Symbol("hidden");
              const value = {
                answer: 42,
                list: [1, "two", null, true],
                nested: { ok: false, bytes: new Uint8Array([1, 2]) },
              };
              Object.defineProperty(value, "hidden", { value: 1, enumerable: false });
              value[symbol] = 2;
              return value;
            })()
            "#,
        )
        .expect("structured script result"),
        object
    );
    assert_eq!(
        core.evaluate("Object.assign(Object.create(null), { a: 1 })")
            .expect("null-prototype script result"),
        OpValue::Object(vec![("a".into(), OpValue::Number(1.0))])
    );
    assert_eq!(
        core.evaluate("__thinpack.ops.echo({ a: [1, { b: 'x' }], c: true })")
            .expect("structured op round trip"),
        OpValue::Object(vec![
            (
                "a".into(),
                OpValue::Array(vec![
                    OpValue::Number(1.0),
                    OpValue::Object(vec![("b".into(), OpValue::Text("x".into()))]),
                ]),
            ),
            ("c".into(), OpValue::Bool(true)),
        ])
    );
    assert_eq!(
        core.evaluate(
            r#"
            (() => {
              const value = __thinpack.ops.echo({ a: [1, 2], b: {} });
              return Array.isArray(value.a) && value.a.length === 2 &&
                value.a[1] === 2 && Object.keys(value).join(",") === "a,b" &&
                typeof value.b === "object" && !Array.isArray(value.b);
            })()
            "#,
        )
        .expect("structured op value shape"),
        OpValue::Bool(true)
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
async fn resolves_dynamic_imports_and_reports_unknown_imports() {
    let mut core = test_core(Extension::new("empty"));
    let unknown = core
        .register_module(
            "unknown/main.js",
            r#"import { value } from "./missing.js"; export { value };"#,
        )
        .expect("unknown import module registration");
    core.evaluate_module("unknown/main.js")
        .expect("unknown import evaluation");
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
        r"globalThis.dynamicEvals = (globalThis.dynamicEvals || 0) + 1;
          export const value = 7;",
    )
    .expect("dynamic dependency registration");
    let main = core
        .register_module(
            "dyn/main.js",
            r#"export const ns = await import("./dep.js");
               globalThis.dynamicValue = ns.value;"#,
        )
        .expect("dynamic main registration");
    let caught = core
        .register_module(
            "dyn/caught.js",
            r#"try {
                 await import("./nope.js");
                 globalThis.dynamicUnknown = "resolved";
               } catch (error) {
                 globalThis.dynamicUnknown = `${error.name}:${error.message}`;
               }"#,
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
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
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

#[tokio::test]
async fn observes_host_promise_settlements_and_errors() {
    let mut core = test_core(
        Extension::new("host")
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
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.take_promise_result(promise),
        Some(Ok(OpValue::Number(10.0)))
    );
    assert_eq!(core.take_promise_result(promise), None);

    let failing = core.op_id("failing").expect("failing registered");
    let OpOutcome::Promise(fail_promise) = core.invoke(failing, Vec::new()).expect("invoke") else {
        panic!("async op must return a promise");
    };
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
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
async fn exposes_hidden_bridge_descriptors_and_abort_error_details() {
    let mut core = test_core(Extension::new("never").op(OpDecl::async_op("never", never_value)));
    let result = core
        .evaluate(
            r#"
            const hiddenFlags = (target, name) => {
              const d = Object.getOwnPropertyDescriptor(target, name);
              return d !== undefined && !d.enumerable && !d.writable && !d.configurable;
            };
            globalThis.hiddenSummary = [
              hiddenFlags(globalThis, "__thinpack"),
              hiddenFlags(globalThis, "__engineCore"),
              hiddenFlags(__thinpack, "cancelPromise"),
              hiddenFlags(__thinpack, "refPromise"),
              hiddenFlags(__thinpack, "unrefPromise"),
            ].join("|");
            globalThis.abortEvents = [];
            const pending = __thinpack.ops.never();
            globalThis.cancelResults = [
              __thinpack.cancelPromise(pending),
              __thinpack.cancelPromise(pending),
              __thinpack.cancelPromise(Promise.resolve()),
            ].join("|");
            pending.then(
              () => { abortEvents.push("resolved"); },
              (error) => {
                abortEvents.push(
                  `${error instanceof Error}|${error.name}|${error.message}`,
                );
              },
            );
            0;
            "#,
        )
        .expect("hidden script");
    assert_eq!(result, OpValue::Number(0.0));
    assert_eq!(
        eval_text(&mut core, "globalThis.hiddenSummary"),
        "true|true|true|true|true"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.cancelResults"),
        "true|false|false"
    );
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.abortEvents.join('|')"),
        "true|AbortError|The operation was aborted"
    );
    assert_eq!(core.unhandled_rejections().expect("rejections").len(), 0);
}

#[tokio::test]
async fn releases_timers_when_runtime_is_dropped() {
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
    for _ in 0..2 {
        let turn = tokio::time::timeout(Duration::from_secs(1), core.turn())
            .await
            .expect("cleanup turn timed out")
            .expect("turn");
        assert_eq!(turn, Turn::Work);
    }
    assert_eq!(
        core.evaluate("globalThis.cleanupTicks")
            .expect("cleanup ticks"),
        OpValue::Number(2.0)
    );
    core.evaluate("clearInterval(globalThis.cleanupInterval); 0")
        .expect("clear cleanup interval");
    assert_eq!(
        core.evaluate("globalThis.cleanupInterval.hasRef()")
            .expect("cleared cleanup handle"),
        OpValue::Bool(false)
    );
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.cleanupTicks")
            .expect("cleanup ticks after idle"),
        OpValue::Number(2.0)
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
    let turn = tokio::time::timeout(Duration::from_secs(1), fresh.turn())
        .await
        .expect("fresh idle turn timed out")
        .expect("fresh idle turn");
    assert_eq!(turn, Turn::Idle);
}

#[tokio::test]
async fn timer_callbacks_drive_async_ops() {
    let mut core =
        test_core(Extension::new("ops").op(OpDecl::async_op("delayed_add", delayed_add)));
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
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.timerOpTrace.join('|')"),
        "timer|op:10"
    );
}
