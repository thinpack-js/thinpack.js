use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use thinpack_engine::{
    CoreError, Extension, LoopExit, ModuleError, ModuleHost, ModuleLoader, ModuleSource,
    ModuleStatus, OpDecl, OpError, OpFuture, OpId, OpOutcome, OpValue, ResolvedModule, RuntimeCore,
    Turn,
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

struct CountingLoader {
    resolves: Rc<Cell<u32>>,
    loads: Rc<Cell<u32>>,
}

impl ModuleLoader for CountingLoader {
    fn resolve(
        &self,
        specifier: &str,
        _referrer: &str,
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        self.resolves.set(self.resolves.get() + 1);
        Ok(ResolvedModule::new(specifier))
    }

    fn load(&self, _specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, ModuleError> {
        self.loads.set(self.loads.get() + 1);
        Ok(ModuleSource::javascript(""))
    }
}

#[test]
fn reentrant_resolver_and_loader_guards_fail_cleanly() {
    let resolves = Rc::new(Cell::new(0));
    let loads = Rc::new(Cell::new(0));
    let loader: Rc<dyn ModuleLoader> = Rc::new(CountingLoader {
        resolves: Rc::clone(&resolves),
        loads: Rc::clone(&loads),
    });
    let mut registered = crate::RegisteredModules {
        modules: Rc::new(RefCell::new(crate::ModuleStore::default())),
        loader: Rc::new(RefCell::new(Some(loader))),
        in_host_call: Rc::new(Cell::new(true)),
    };
    let runtime = rquickjs::Runtime::new().expect("runtime");
    let context = rquickjs::Context::full(&runtime).expect("context");
    context.with(|ctx| {
        ctx.eval::<(), _>(
            r"
            globalThis.__engineCore = {
              makeError(name, message) {
                const error = new Error(message);
                error.name = name;
                return error;
              },
            };
            ",
        )
        .expect("minimal helper");
        let resolve_error = <crate::RegisteredModules as rquickjs::loader::Resolver>::resolve(
            &mut registered,
            &ctx,
            "",
            "nested.js",
            None,
        )
        .expect_err("reentrant resolve must fail");
        assert!(matches!(resolve_error, rquickjs::Error::Exception));
        let thrown = ctx.catch();
        let message = thrown
            .as_exception()
            .and_then(rquickjs::Exception::message)
            .unwrap_or_default();
        assert_eq!(
            message,
            "re-entrant module resolution or loading is not supported"
        );
        let load_error = <crate::RegisteredModules as rquickjs::loader::Loader>::load(
            &mut registered,
            &ctx,
            "nested.js",
            None,
        )
        .expect_err("reentrant load must fail");
        assert!(matches!(load_error, rquickjs::Error::Exception));
        let _ = ctx.catch();
    });
    assert_eq!(resolves.get(), 0);
    assert_eq!(loads.get(), 0);
}

struct HostCallErrorLoader {
    bridge_error: Rc<RefCell<Option<ModuleError>>>,
}

impl ModuleLoader for HostCallErrorLoader {
    fn resolve(
        &self,
        _specifier: &str,
        _referrer: &str,
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        let result = host.call_global("__thinpack_test_throw__", &[]);
        match result {
            Ok(text) => Ok(ResolvedModule::new(text)),
            Err(error) => {
                *self.bridge_error.borrow_mut() = Some(error.clone());
                Err(error)
            }
        }
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, ModuleError> {
        Ok(ModuleSource::javascript(format!(
            "export const name = {specifier:?};"
        )))
    }
}

#[tokio::test]
async fn host_global_call_errors_preserve_js_exception_fields() {
    let mut core = test_core(Extension::new("bridge"));
    core.evaluate(
        r#"
        globalThis.__thinpack_test_throw__ = () => {
          const error = new RangeError("hook boom");
          error.code = "ERR_HOOK_BOOM";
          throw error;
        };
        0
        "#,
    )
    .expect("install throwing helper");
    let bridge_error = Rc::new(RefCell::new(None));
    core.set_module_loader(Rc::new(HostCallErrorLoader {
        bridge_error: Rc::clone(&bridge_error),
    }))
    .expect("set loader");
    let id = core
        .evaluate_host_module("host/bridge.js")
        .expect("host evaluation");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    let bridge_error = bridge_error.borrow().clone().expect("host call failure");
    assert_eq!(bridge_error.name, "RangeError");
    assert_eq!(bridge_error.message, "hook boom");
    assert_eq!(bridge_error.code.as_deref(), Some("ERR_HOOK_BOOM"));
    let ModuleStatus::Rejected(exception) = core.module_status(id).expect("status") else {
        panic!("expected rejected module");
    };
    assert_eq!(exception.name, "RangeError");
    assert_eq!(exception.message, "hook boom");
    assert_eq!(exception.code.as_deref(), Some("ERR_HOOK_BOOM"));
    assert!(
        bridge_error
            .stack
            .as_deref()
            .is_some_and(|stack| !stack.is_empty()),
        "host exception stack: {:?}",
        bridge_error.stack
    );
    assert_eq!(exception.stack, bridge_error.stack);
    assert_eq!(
        core.evaluate("typeof __thinpack_test_throw__")
            .expect("usable"),
        OpValue::Text("function".to_owned())
    );
}

#[test]
fn resolves_registered_file_url_relative_imports() {
    let mut core = test_core(Extension::new("urls"));
    core.register_module("file:///app/dep.js", "export const value = 'url-dep';")
        .expect("register url dependency");
    let main = core
        .register_module(
            "file:///app/main.js",
            r#"
            import { value } from "./dep.js";
            globalThis.urlModuleValue = value;
            export const result = value;
            "#,
        )
        .expect("register url main");
    core.evaluate_module("file:///app/main.js")
        .expect("evaluate url main");
    assert_eq!(
        core.evaluate_module("file:///app/main.js").expect("cached"),
        main
    );
    assert_eq!(eval_text(&mut core, "globalThis.urlModuleValue"), "url-dep");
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

#[test]
fn core_facade_is_hidden_aliases_ops_and_evaluates_context() {
    let mut core = test_core(Extension::new("facade").op(OpDecl::sync("add", add_args)));
    core.register_module(
        "ext:test/00_test.js",
        "(function () { return { value: 17 }; })()",
    )
    .expect("extension script registration");

    core.evaluate(
        r#"
        const hiddenFlags = (target, name) => {
          const d = Object.getOwnPropertyDescriptor(target, name);
          return d !== undefined && !d.enumerable && !d.writable && !d.configurable;
        };
        const facade = __thinpack.core;
        globalThis.facadeSummary = [
          hiddenFlags(globalThis, "__thinpack"),
          hiddenFlags(globalThis, "__engineCore"),
          hiddenFlags(__thinpack, "ops"),
          hiddenFlags(__thinpack, "core"),
          hiddenFlags(facade, "ops"),
          hiddenFlags(facade, "evalContext"),
          hiddenFlags(facade, "refOpPromise"),
          hiddenFlags(facade, "createTimer"),
          Object.keys(globalThis).includes("__thinpack") ? "visible" : "hidden",
          typeof Deno === "undefined",
          __thinpack.ops === facade.ops,
          facade.ops.add(2, 5) === 7,
        ].join("|");
        const [value, error] = facade.evalContext("21 * 2", "inline:core-eval");
        const [sideValue, sideError] = facade.evalContext(
          "globalThis.evalContextMarker = 9; 3", "inline:core-side");
        const [fn, fnError] = facade.evalContext(
          "(function (x) { return x + 1; })", "inline:core-fn");
        const [compileValue, compileError] = facade.evalContext(
          "const = ;", "inline:compile");
        const [runtimeValue, runtimeError] = facade.evalContext(
          "throw new RangeError('runtime boom')", "inline:runtime");
        const [rawValue, rawError] = facade.evalContext("throw 'raw boom'", "inline:raw");
        globalThis.evalSummary = [
          value === 42, error === null,
          sideValue === 3, sideError === null, globalThis.evalContextMarker === 9,
          typeof fn, fnError === null, fn(41) === 42,
          compileValue === null,
          compileError.thrown instanceof SyntaxError,
          compileError.isNativeError, compileError.isCompileError,
          runtimeValue === null,
          runtimeError.thrown instanceof RangeError,
          runtimeError.thrown.message, runtimeError.isNativeError, runtimeError.isCompileError,
          rawValue === null, rawError.thrown, rawError.isNativeError, rawError.isCompileError,
        ].join("|");
        const first = facade.loadExtScript("ext:test/00_test.js");
        const second = facade.loadExtScript("ext:test/00_test.js");
        globalThis.extSummary = [first.value, first === second].join("|");
        let missingExt = "";
        try { facade.loadExtScript("ext:missing/00_missing.js"); }
        catch (error) { missingExt = error.message; }
        globalThis.missingExt = missingExt;
        let serializeError = "";
        try { facade.serialize({ a: 1 }); } catch (error) { serializeError = error.message; }
        globalThis.serializeError = serializeError;
        let deserializeError = "";
        try { facade.deserialize(new Uint8Array()); }
        catch (error) { deserializeError = error.message; }
        globalThis.deserializeError = deserializeError;
        0;
        "#,
    )
    .expect("core facade script");

    assert_eq!(
        eval_text(&mut core, "globalThis.facadeSummary"),
        "true|true|true|true|true|true|true|true|hidden|true|true|true"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.evalSummary"),
        "true|true|true|true|true|function|true|true|true|true|true|true|true|true|\
         runtime boom|true|false|true|raw boom|false|false"
    );
    assert_eq!(eval_text(&mut core, "globalThis.extSummary"), "17|true");
    let missing_ext = eval_text(&mut core, "globalThis.missingExt");
    assert!(
        missing_ext.contains("no extension source registered"),
        "{missing_ext}"
    );
    let serialize_error = eval_text(&mut core, "globalThis.serializeError");
    assert!(
        serialize_error.contains("serialize is not supported"),
        "{serialize_error}"
    );
    let deserialize_error = eval_text(&mut core, "globalThis.deserializeError");
    assert!(
        deserialize_error.contains("deserialize is not supported"),
        "{deserialize_error}"
    );
}

#[tokio::test]
async fn core_timer_controls_bridge_to_backend_store() {
    let mut core = test_core(Extension::new("core-timers"));
    core.evaluate(
        r#"
        (() => {
          const core = __thinpack.core;
          globalThis.coreTimerEvents = [];
          globalThis.coreTimer = core.createTimer(
            (a, b) => coreTimerEvents.push(`timer:${a}:${b}`),
            5,
            ["x", 2],
            false,
            true,
          );
          const timer = globalThis.coreTimer;
          globalThis.coreTimerShape =
            `${typeof timer._timerId}|${timer._destroyed}|${timer._repeat}|` +
            `${core.unrefTimer(timer)}|${core.refreshTimer(timer)}`;
          const canceled = core.createTimer(
            () => coreTimerEvents.push("canceled"), 1, [], false, true);
          core.cancelTimer(canceled);
          globalThis.coreCanceledDestroyed = canceled._destroyed;
        })();
        0;
        "#,
    )
    .expect("core timer script");
    assert_eq!(
        eval_text(&mut core, "globalThis.coreTimerShape"),
        "number|false|null|undefined|undefined"
    );
    assert_eq!(
        core.evaluate("globalThis.coreCanceledDestroyed")
            .expect("canceled timer flag"),
        OpValue::Bool(true)
    );
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.coreTimerEvents.join('|')"),
        ""
    );

    core.evaluate("__thinpack.core.refTimer(globalThis.coreTimer); 0")
        .expect("ref timer");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.coreTimerEvents.join('|')"),
        "timer:x:2"
    );
}

#[tokio::test]
async fn core_immediate_controls_bridge_to_backend_store() {
    let mut core = test_core(Extension::new("core-immediates"));
    core.evaluate(
        r#"
        (() => {
          const core = __thinpack.core;
          globalThis.coreImmediateEvents = [];
          const immediate = {
            _destroyed: false,
            _argv: ["i", 3],
            _onImmediate(a, b) { coreImmediateEvents.push(`immediate:${a}:${b}`); },
          };
          immediate[core.kRefed] = true;
          core.immediateRefCount(true);
          core.queueImmediate(immediate);
          globalThis.coreImmediate = immediate;
          const cleared = {
            _destroyed: false,
            _argv: null,
            _onImmediate() { coreImmediateEvents.push("cleared"); },
          };
          cleared[core.kRefed] = true;
          core.queueImmediate(cleared);
          core.clearImmediate(cleared);
          globalThis.coreClearedImmediate = cleared;
          const unrefed = {
            _destroyed: false,
            _argv: null,
            _onImmediate() { coreImmediateEvents.push("unrefed"); },
          };
          unrefed[core.kRefed] = false;
          core.immediateRefCount(false);
          core.queueImmediate(unrefed);
          globalThis.coreUnrefedImmediate = unrefed;
        })();
        0;
        "#,
    )
    .expect("core immediate script");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.coreImmediateEvents.join('|')"),
        "immediate:i:3"
    );
    assert_eq!(
        core.evaluate(
            "(() => {
              const immediate = globalThis.coreImmediate;
              const cleared = globalThis.coreClearedImmediate;
              return [immediate._destroyed, immediate._onImmediate === null,
                      cleared._destroyed, cleared._onImmediate === null].join('|');
            })()",
        )
        .expect("immediate state"),
        OpValue::Text("true|true|true|true".to_owned())
    );
    core.evaluate("globalThis.coreImmediateEvents = []; 0")
        .expect("reset immediate events");
    core.evaluate("__thinpack.core.clearImmediate(globalThis.coreUnrefedImmediate); 0")
        .expect("clear unrefed immediate");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.coreImmediateEvents.join('|')"),
        ""
    );
}

#[tokio::test]
async fn core_promise_controls_and_details_match_lifecycle() {
    let mut core =
        test_core(Extension::new("core-promises").op(OpDecl::async_op("delayed_add", delayed_add)));
    core.evaluate(
        r#"
        const core = __thinpack.core;
        globalThis.corePromiseEvents = [];
        const pending = __thinpack.ops.delayed_add(3, 4);
        globalThis.corePending = pending;
        globalThis.corePromiseSummary = [
          core.refOpPromise(pending),
          core.unrefOpPromise(pending),
          core.unrefOpPromise(pending),
          core.refOpPromise(Promise.resolve()),
          core.unrefOpPromise(Promise.resolve()),
          core.refOpPromise({}),
          core.unrefOpPromise(null),
          core.refOpPromise(undefined),
        ].join("|");
        pending.then((value) => corePromiseEvents.push(`done:${value}`));
        const pendingDetails = core.getPromiseDetails(pending);
        const rejected = Promise.reject("rejected reason");
        rejected.catch(() => {});
        const rejectedDetails = core.getPromiseDetails(rejected);
        const resolvedDetails = core.getPromiseDetails(Promise.resolve(11));
        let nonPromiseError = "";
        try { core.getPromiseDetails({}); } catch (error) { nonPromiseError = error.name; }
        globalThis.promiseDetailsSummary = [
          pendingDetails[0], pendingDetails[1] === null,
          rejectedDetails[0], rejectedDetails[1],
          resolvedDetails[0], resolvedDetails[1],
          nonPromiseError,
        ].join("|");
        0;
        "#,
    )
    .expect("core promise script");
    assert_eq!(
        eval_text(&mut core, "globalThis.corePromiseSummary"),
        "true|true|true|false|false|false|false|false"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.promiseDetailsSummary"),
        "0|true|2|rejected reason|1|11|TypeError"
    );
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.corePromiseEvents.join('|')"),
        ""
    );
    assert_eq!(
        core.evaluate("__thinpack.core.refOpPromise(globalThis.corePending)")
            .expect("ref pending promise"),
        OpValue::Bool(true)
    );
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.corePromiseEvents.join('|')"),
        "done:7"
    );
    assert_eq!(
        core.evaluate("__thinpack.core.refOpPromise(globalThis.corePending)")
            .expect("ref settled promise"),
        OpValue::Bool(false)
    );
}

#[tokio::test]
async fn core_async_context_error_classes_and_memory() {
    let mut core = test_core(
        Extension::new("core-hooks").op(OpDecl::sync("fs_fail", |_args: &[OpValue]| {
            OpValue::Error(OpError::named("FsError", "forced fs failure"))
        })),
    );
    core.evaluate(
        r#"
        (() => {
        const core = __thinpack.core;
        const initialContext = core.getAsyncContext();
        core.setAsyncContext({ id: 7 });
        const contextValue = core.getAsyncContext().id;
        core.setAsyncContext(initialContext);
        class FsError extends Error {
          constructor(message) {
            super(message);
            this.name = "FsError";
          }
        }
        core.registerErrorClass("FsError", FsError);
        let duplicateErrorClass = "";
        try { core.registerErrorClass("FsError", FsError); }
        catch (error) { duplicateErrorClass = error.message; }
        globalThis.asyncContextSummary = [
          initialContext === undefined,
          contextValue,
          core.getAsyncContext() === undefined,
          typeof core.hostObjectBrand === "symbol",
          duplicateErrorClass.includes("already registered"),
        ].join("|");
        const brand = core.hostObjectBrand;
        const branded = { [brand]() { return "branded"; } };
        globalThis.brandResult = branded[core.hostObjectBrand]();
        try { __thinpack.ops.fs_fail(); }
        catch (error) {
          globalThis.customErrorSummary =
            `${error instanceof FsError}|${error.name}|${error.message}`;
        }
        const usage = core.memoryUsage();
        globalThis.memorySummary = [
          typeof usage.heapTotal,
          typeof usage.heapUsed,
          typeof usage.external,
          usage.heapTotal >= 0,
          usage.heapUsed >= 0,
          usage.external >= 0,
        ].join("|");
        })();
        0;
        "#,
    )
    .expect("core hooks sync script");
    assert_eq!(
        eval_text(&mut core, "globalThis.asyncContextSummary"),
        "true|7|true|true|true"
    );
    assert_eq!(eval_text(&mut core, "globalThis.brandResult"), "branded");
    assert_eq!(
        eval_text(&mut core, "globalThis.customErrorSummary"),
        "true|FsError|forced fs failure"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.memorySummary"),
        "number|number|number|true|true|true"
    );
}

#[tokio::test]
async fn core_rejection_and_exception_reporting_hooks() {
    let mut core = test_core(Extension::new("core-reporting"));
    core.evaluate(
        r#"
        (() => {
        const core = __thinpack.core;
        globalThis.rejectionEvents = [];
        core.setUnhandledPromiseRejectionHandler((promise, reason) => {
          globalThis.rejectionEvents.push(
            `unhandled:${reason.name}:${reason.message}:${promise instanceof Promise}`,
          );
          return false;
        });
        core.setHandledPromiseRejectionHandler((promise) => {
          globalThis.rejectionEvents.push(`handled:${promise instanceof Promise}`);
        });
        globalThis.hookedRejection = Promise.reject(new RangeError("hook boom"));
        })();
        0;
        "#,
    )
    .expect("rejection handler setup");
    core.evaluate("globalThis.hookedRejection.catch(() => {}); 0")
        .expect("handle rejection");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    let rejection_events = eval_text(&mut core, "globalThis.rejectionEvents.join('|')");
    assert!(
        rejection_events.contains("unhandled:RangeError:hook boom:true"),
        "{rejection_events}"
    );
    assert!(
        rejection_events.contains("handled:true"),
        "{rejection_events}"
    );

    core.evaluate(
        r#"
        (() => {
          const core = __thinpack.core;
          globalThis.reportedErrors = [];
          core.setReportExceptionCallback((error) => {
            globalThis.reportedErrors.push(`${error.name}:${error.message}`);
          });
          setTimeout(() => { throw new TypeError("timer handled"); }, 0);
        })();
        0;
        "#,
    )
    .expect("report exception callback setup");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.reportedErrors.join('|')"),
        "TypeError:timer handled"
    );

    core.evaluate("globalThis.reportedErrors = []; queueMicrotask(() => { throw new Error('micro handled'); }); 0")
        .expect("microtask error setup");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.reportedErrors.join('|')"),
        "Error:micro handled"
    );

    assert_eq!(
        core.evaluate(
            "(() => {
              try { __thinpack.core.reportUnhandledException(new RangeError('fatal report')); }
              catch (error) { return `${error.name}:${error.message}`; }
              return 'returned';
            })()",
        )
        .expect("report unhandled exception caught"),
        OpValue::Text("RangeError:fatal report".to_owned())
    );
    match core
        .evaluate("__thinpack.core.reportUnhandledException(new TypeError('uncaught report'))")
        .unwrap_err()
    {
        CoreError::Backend(RQuickJsError::JsException(exception)) => {
            assert_eq!(exception.name, "TypeError");
            assert_eq!(exception.message, "uncaught report");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}
