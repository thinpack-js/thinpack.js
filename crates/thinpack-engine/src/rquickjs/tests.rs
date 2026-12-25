use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use super::RQuickJsError;
use crate::{
    CoreError, Extension, JsError, LoopExit, ModuleHost, ModuleLoader, ModuleSource, ModuleStatus,
    OpDecl, OpFuture, OpValue, ResolvedModule, RuntimeCore, Turn, test_ops,
};

static CLONE_MAILBOX: std::sync::Mutex<Vec<u8>> = std::sync::Mutex::new(Vec::new());

fn clone_mailbox_send(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Bytes(bytes)] => {
            *CLONE_MAILBOX.lock().expect("clone mailbox mutex poisoned") = bytes.clone();
            OpValue::Void
        }
        _ => OpValue::error(JsError::new(
            "TypeError",
            "mailbox_send expects a Uint8Array",
        )),
    }
}

fn clone_mailbox_take(_args: &[OpValue]) -> OpValue {
    let bytes = std::mem::take(&mut *CLONE_MAILBOX.lock().expect("clone mailbox mutex poisoned"));
    OpValue::Bytes(bytes)
}

fn test_core(extension: Extension) -> RuntimeCore {
    let mut core = RuntimeCore::new().expect("runtime creation");
    core.register_extension(extension)
        .expect("extension registration");
    core
}

fn eval_text(core: &mut RuntimeCore, source: &str) -> String {
    match core.evaluate(source).expect("evaluation") {
        OpValue::Text(text) => text,
        other => panic!("expected text result, got {other:?}"),
    }
}

async fn run_idle(core: &mut RuntimeCore) -> LoopExit {
    tokio::time::timeout(Duration::from_secs(1), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop")
}

fn add_args(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::Number(a), OpValue::Number(b)] => OpValue::Number(a + b),
        _ => OpValue::error(JsError::new("TypeError", "add expects two numbers")),
    }
}

fn delayed_add(args: Vec<OpValue>) -> OpFuture {
    Box::pin(async move {
        tokio::time::sleep(Duration::from_millis(5)).await;
        add_args(&args)
    })
}

fn reverse_array_buffer(args: &[OpValue]) -> OpValue {
    match args {
        [OpValue::ArrayBuffer(bytes)] => {
            let mut reversed = bytes.clone();
            reversed.reverse();
            OpValue::ArrayBuffer(reversed)
        }
        _ => OpValue::error(JsError::new(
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
fn unicode_sets_regexp_accepts_literal_punctuation_outside_classes() {
    let mut core = test_core(Extension::new("empty"));
    let script = r#"
        const matches = (pattern, flags, input) => new RegExp(pattern, flags).test(input);
        const invalidClass = (() => {
          try { new RegExp("[--]", "v"); return false; }
          catch (error) { return error instanceof SyntaxError; }
        })();
        const re = new RegExp("-256(?:color)?$", "iv");
        globalThis.__unicodeSetRegexpResult = [
          matches("-256(?:color)?$", "iv", "-256"),
          matches("-256(?:color)?$", "iv", "-256color"),
          matches("a&&b", "v", "a&&b"),
          matches("--", "v", "--"),
          matches("a|b", "v", "a|b"),
          matches("a/b", "v", "a/b"),
          matches("(?::x)", "v", ":x"),
          matches("(?==a)", "v", "=a"),
          matches("(?!!a)", "v", "a"),
          matches("(?<name>>a)", "v", ">a"),
          matches("(?i::x)", "v", ":x"),
          new RegExp(re).test("-256"),
          RegExp.prototype.constructor === RegExp,
          /a/.constructor === RegExp,
          invalidClass,
        ].join("|");
    "#;
    core.evaluate(script).expect("unicode sets regexp script");
    assert_eq!(
        eval_text(&mut core, "globalThis.__unicodeSetRegexpResult"),
        "true|true|true|true|true|true|true|true|true|true|true|true|true|true|true"
    );
}

#[test]
fn legacy_regexp_statics_track_successful_matches() {
    let mut core = test_core(Extension::new("empty"));
    let script = r#"
        const check = (actual, expected, label) => {
          if (actual !== expected) {
            throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
          }
        };
        check(RegExp.input, "", "initial input");
        check(RegExp.$_, "", "initial $_");
        check(RegExp.lastMatch, "", "initial lastMatch");
        check(RegExp["$&"], "", "initial $&");
        check(RegExp.lastParen, "", "initial lastParen");
        check(RegExp["$+"], "", "initial $+");
        check(RegExp.leftContext, "", "initial leftContext");
        check(RegExp["$`"], "", "initial $`");
        check(RegExp.rightContext, "", "initial rightContext");
        check(RegExp["$'"], "", "initial $'");
        check(RegExp.$1, "", "initial $1");
        check(RegExp.$9, "", "initial $9");

        const match = "--config".match(/^\-+(.+)$/);
        check(match !== null, true, "match result");
        check(RegExp.input, "--config", "match input");
        check(RegExp.$_, "--config", "match $_");
        check(RegExp.lastMatch, "--config", "match lastMatch");
        check(RegExp["$&"], "--config", "match $&");
        check(RegExp.lastParen, "config", "match lastParen");
        check(RegExp["$+"], "config", "match $+");
        check(RegExp.leftContext, "", "match leftContext");
        check(RegExp["$`"], "", "match $`");
        check(RegExp.rightContext, "", "match rightContext");
        check(RegExp["$'"], "", "match $'");
        check(RegExp.$1, "config", "match $1");
        check(RegExp.$2, "", "match $2");
        check(RegExp.$9, "", "match $9");

        /(a)(b)?/.exec("xa");
        check(RegExp.input, "xa", "exec input");
        check(RegExp.lastMatch, "a", "exec lastMatch");
        check(RegExp.$1, "a", "exec $1");
        check(RegExp.$2, "", "exec $2");
        check(RegExp.lastParen, "", "exec lastParen");
        check(RegExp.leftContext, "x", "exec leftContext");
        check(RegExp.rightContext, "", "exec rightContext");

        /(z)/.exec("abc");
        check(RegExp.input, "xa", "failed match input");
        check(RegExp.lastMatch, "a", "failed match lastMatch");
        check(RegExp.$1, "a", "failed match $1");

        /a/.test("za");
        check(RegExp.input, "za", "test input");
        check(RegExp.lastMatch, "a", "test lastMatch");
        check(RegExp.leftContext, "z", "test leftContext");

        "a1b2".replace(/(\d)/g, "x");
        check(RegExp.input, "a1b2", "replace input");
        check(RegExp.lastMatch, "2", "replace lastMatch");
        check(RegExp.$1, "2", "replace $1");
        check(RegExp.leftContext, "a1b", "replace leftContext");
        check(RegExp.rightContext, "", "replace rightContext");

        "xax".replace(/a/g, "");
        check(RegExp.input, "xax", "empty replace input");
        check(RegExp.lastMatch, "a", "empty replace lastMatch");
        check(RegExp.leftContext, "x", "empty replace leftContext");
        check(RegExp.rightContext, "x", "empty replace rightContext");

        "xa".search(/(a)/);
        check(RegExp.input, "xa", "search input");
        check(RegExp.$1, "a", "search $1");
        check(RegExp.leftContext, "x", "search leftContext");

        const iterator = "a1b2".matchAll(/(\d)/g);
        iterator.next();
        check(RegExp.$1, "1", "matchAll first $1");
        iterator.next();
        check(RegExp.$1, "2", "matchAll second $1");
        check(RegExp.leftContext, "a1b", "matchAll leftContext");

        RegExp.input = "manual";
        check(RegExp.input, "manual", "set input");
        check(RegExp.$_, "manual", "set input $_");
        check(RegExp.lastMatch, "2", "set input preserves lastMatch");
        check(RegExp.leftContext, "a1b", "set input preserves leftContext");
        RegExp.$_ = 42;
        check(RegExp.input, "42", "set $_ coerces to string");
        RegExp.$1 = "ignored";
        check(RegExp.$1, "2", "set $1 is ignored");
    "#;
    core.evaluate(script).expect("legacy regexp statics script");
}

#[tokio::test]
async fn converts_rich_values_through_views_bigints_and_promises() {
    let mut core = test_core(
        Extension::new("rich")
            .op(test_ops::sync!(
                "reverse_array_buffer",
                reverse_array_buffer
            ))
            .op(test_ops::sync!("malformed_bigint", malformed_bigint))
            .op(test_ops::async_op!("async_bigint", async_bigint))
            .op(test_ops::lazy_async!(
                "lazy_array_buffer",
                lazy_array_buffer
            )),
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
fn round_trips_structured_values_and_skips_non_enumerable_properties() {
    fn echo_value(args: &[OpValue]) -> OpValue {
        match args {
            [value] => value.clone(),
            _ => OpValue::error(JsError::new("TypeError", "echo expects one value")),
        }
    }

    let mut core = test_core(Extension::new("structured").op(test_ops::sync!("echo", echo_value)));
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
    ) -> Result<ResolvedModule, JsError> {
        self.resolves.set(self.resolves.get() + 1);
        Ok(ResolvedModule::new(specifier))
    }

    fn load(&self, _specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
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
    let mut registered = super::modules::RegisteredModules {
        modules: Rc::new(RefCell::new(super::modules::ModuleStore::default())),
        loader: Rc::new(RefCell::new(Some(loader))),
        in_host_call: Rc::new(Cell::new(true)),
        compile_callbacks: Rc::new(RefCell::new(rustc_hash::FxHashMap::default())),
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
        let resolve_error =
            <super::modules::RegisteredModules as rquickjs::loader::Resolver>::resolve(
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
        let load_error = <super::modules::RegisteredModules as rquickjs::loader::Loader>::load(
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
    bridge_error: Rc<RefCell<Option<JsError>>>,
}

impl ModuleLoader for HostCallErrorLoader {
    fn resolve(
        &self,
        _specifier: &str,
        _referrer: &str,
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        let result = host.call_global("__thinpack_test_throw__", &[]);
        match result {
            Ok(text) => Ok(ResolvedModule::new(text)),
            Err(error) => {
                *self.bridge_error.borrow_mut() = Some(error.clone());
                Err(error)
            }
        }
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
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
async fn import_meta_main_is_true_only_for_the_marked_entry_module() {
    let mut core = test_core(Extension::new("import-meta-main"));
    core.set_main_module("file:///app/main.js")
        .expect("mark main module");
    core.register_module(
        "file:///app/dep.js",
        "export const depMain = import.meta.main;",
    )
    .expect("register dependency");
    core.register_module(
        "file:///app/dynamic.js",
        "export const main = import.meta.main;",
    )
    .expect("register dynamic dependency");
    core.register_module(
        "file:///app/main.js",
        r#"
        import { depMain } from "./dep.js";
        globalThis.__importMetaMain = [import.meta.main, depMain];
        const dynamic = await import("./dynamic.js");
        globalThis.__importMetaMain.push(dynamic.main);
        "#,
    )
    .expect("register main");
    core.evaluate_module("file:///app/main.js")
        .expect("evaluate main");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.__importMetaMain.join('|')"),
        "true|false|false"
    );
}

struct ImportMetaResolveLoader {
    seen: Rc<RefCell<Vec<(String, String)>>>,
}

impl ModuleLoader for ImportMetaResolveLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        self.seen
            .borrow_mut()
            .push((specifier.to_owned(), referrer.to_owned()));
        match specifier {
            "pkg/sub" => Ok(ResolvedModule::new("file:///app/node_modules/pkg/sub.js")),
            "missing-pkg" => Err(JsError::new("Error", "Cannot find package 'missing-pkg'")
                .with_code("ERR_MODULE_NOT_FOUND")),
            other => Err(JsError::generic(format!("unexpected resolve `{other}`"))),
        }
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
        Err(JsError::generic(format!("unexpected load `{specifier}`")))
    }
}

#[test]
fn import_meta_resolve_uses_host_loader_for_packages_and_keeps_urls_local() {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut core = test_core(Extension::new("import-meta-resolve"));
    core.set_module_loader(Rc::new(ImportMetaResolveLoader {
        seen: Rc::clone(&seen),
    }))
    .expect("install resolve loader");
    core.register_module(
        "file:///app/main.mjs",
        r#"
        const values = [
          import.meta.resolve("pkg/sub"),
          import.meta.resolve("./dep.js"),
          import.meta.resolve("/abs.js"),
          import.meta.resolve("https://example.com/a.js"),
          import.meta.resolve("node:fs"),
          import.meta.resolve("."),
        ];
        let failure = "none";
        try {
          import.meta.resolve("missing-pkg");
        } catch (error) {
          failure = `${error.name}:${error.code}`;
        }
        globalThis.__importMetaResolve = `${values.join("|")}#${failure}`;
        "#,
    )
    .expect("register main");
    core.evaluate_module("file:///app/main.mjs")
        .expect("evaluate main");
    assert_eq!(
        eval_text(&mut core, "globalThis.__importMetaResolve"),
        "file:///app/node_modules/pkg/sub.js|file:///app/dep.js|file:///abs.js|https://example.com/a.js|node:fs|file:///app/#Error:ERR_MODULE_NOT_FOUND"
    );
    assert_eq!(
        *seen.borrow(),
        vec![
            ("pkg/sub".to_owned(), "file:///app/main.mjs".to_owned()),
            ("missing-pkg".to_owned(), "file:///app/main.mjs".to_owned()),
        ]
    );
}

fn register_tla_chain(core: &mut RuntimeCore, prefix: &str) {
    core.register_module(
        &format!("{prefix}/dep.js"),
        "await Promise.resolve(); export const value = 7;",
    )
    .expect("tla dependency registration");
    core.register_module(
        &format!("{prefix}/mid.js"),
        "import { value } from './dep.js'; export const doubled = value * 2;",
    )
    .expect("sync middle module registration");
}

#[tokio::test]
async fn resolves_dynamic_import_entry_with_top_level_await_dependency() {
    let mut core = test_core(Extension::new("dynamic-import-entry-tla"));
    register_tla_chain(&mut core, "entry-tla");
    core.register_module(
        "entry-tla/main.js",
        r#"
        import { doubled } from "./mid.js";
        globalThis.__entryStaticDoubled = doubled;
        globalThis.__entryDynamicResult = "pending";
        import("./mid.js").then(
          (module) => {
            globalThis.__entryDynamicResult = String(module.doubled);
          },
          (error) => {
            globalThis.__entryDynamicResult = `rejected:${error.message}`;
          },
        );
        "#,
    )
    .expect("main module registration");
    core.evaluate(
        r#"
        globalThis.__entryError = "none";
        import("entry-tla/main.js").catch((error) => {
          globalThis.__entryError = `${error.name}:${error.message}`;
        });
        0;
        "#,
    )
    .expect("start entry dynamic import");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(eval_text(&mut core, "globalThis.__entryError"), "none");
    assert_eq!(
        core.evaluate("globalThis.__entryStaticDoubled")
            .expect("static dependency value"),
        OpValue::Number(14.0)
    );
    assert_eq!(
        core.evaluate("globalThis.__entryDynamicResult")
            .expect("dynamic import result"),
        OpValue::Text("14".to_owned())
    );
}

#[tokio::test]
async fn resolves_dynamic_imports_of_modules_that_depend_on_top_level_await() {
    let mut core = test_core(Extension::new("dynamic-import-evaluated"));
    register_tla_chain(&mut core, "tla");
    core.register_module(
        "tla/main.js",
        r#"
        import { doubled } from "./mid.js";
        globalThis.__staticDoubled = doubled;
        const module = await import("./mid.js");
        globalThis.__dynamicResult = String(module.doubled);
        "#,
    )
    .expect("main module registration");
    core.evaluate_module("tla/main.js")
        .expect("evaluate main module");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.__staticDoubled")
            .expect("static dependency value"),
        OpValue::Number(14.0)
    );
    assert_eq!(
        core.evaluate("globalThis.__dynamicResult")
            .expect("dynamic import result"),
        OpValue::Text("14".to_owned())
    );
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
        test_core(Extension::new("ops").op(test_ops::async_op!("delayed_add", delayed_add)));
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
    let mut core = test_core(Extension::new("facade").op(test_ops::sync!("add", add_args)));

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
          hiddenFlags(__thinpack, "cancelPromise"),
          hiddenFlags(__thinpack, "refPromise"),
          hiddenFlags(__thinpack, "unrefPromise"),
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
        const roundTrip = facade.deserialize(facade.serialize({ a: 1 }));
        globalThis.roundTripValue = roundTrip.a;
        0;
        "#,
    )
    .expect("core facade script");

    assert_eq!(
        eval_text(&mut core, "globalThis.facadeSummary"),
        "true|true|true|true|true|true|true|true|true|true|true|hidden|true|true|true"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.evalSummary"),
        "true|true|true|true|true|function|true|true|true|true|true|true|true|true|\
         runtime boom|true|false|true|raw boom|false|false"
    );
    assert_eq!(
        core.evaluate("globalThis.roundTripValue")
            .expect("round trip value"),
        OpValue::Number(1.0)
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
    let mut core = test_core(
        Extension::new("core-promises").op(test_ops::async_op!("delayed_add", delayed_add)),
    );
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
        Extension::new("core-hooks").op(test_ops::sync!("fs_fail", |_args: &[OpValue]| {
            OpValue::error(JsError::new("FsError", "forced fs failure"))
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

fn install_rejection_handler(core: &mut RuntimeCore, mark_handled: bool, message: &str) {
    core.evaluate(&format!(
        r"
        (() => {{
          const core = __thinpack.core;
          globalThis.rejectionEvents = [];
          core.setUnhandledPromiseRejectionHandler((promise, reason) => {{
            globalThis.rejectionEvents.push(
              `unhandled:${{reason.name}}:${{reason.message}}:${{promise instanceof Promise}}`,
            );
            return {mark_handled};
          }});
          core.setHandledPromiseRejectionHandler((promise) => {{
            globalThis.rejectionEvents.push(`handled:${{promise instanceof Promise}}`);
          }});
          globalThis.hookedRejection = Promise.reject(new RangeError({message:?}));
        }})();
        0;
        ",
    ))
    .expect("rejection handler setup");
}

#[tokio::test]
async fn unhandled_rejection_handler_returning_true_marks_handled() {
    let mut core = test_core(Extension::new("rejection-handled"));
    install_rejection_handler(&mut core, true, "handled by hook");
    let rejections = core.unhandled_rejections().expect("rejection snapshot");
    assert!(rejections.is_empty(), "{rejections:?}");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.rejectionEvents.join('|')"),
        "unhandled:RangeError:handled by hook:true"
    );
}

#[tokio::test]
async fn core_rejection_and_exception_reporting_hooks() {
    let mut core = test_core(Extension::new("core-reporting"));
    install_rejection_handler(&mut core, false, "hook boom");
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

fn bytes_literal(bytes: &[u8]) -> String {
    let values = bytes
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(",");
    format!("new Uint8Array([{values}])")
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the test keeps one cohesive structured-clone scenario and its JS assertions together"
)]
fn core_structured_clone_roundtrips_and_rejects_unsupported_values() {
    let mut core = test_core(Extension::new("clone-roundtrip"));
    core.evaluate(
        r#"
        (() => {
          const core = __thinpack.core;
          const shared = { marker: "shared" };
          const map = new Map();
          map.set(shared, "mapped");
          map.set("primitive", 3);
          const set = new Set();
          set.add(shared);
          set.add(7);
          const raw = new ArrayBuffer(8);
          new Uint8Array(raw).set([0, 1, 2, 3, 4, 5, 6, 7]);
          const view = new Uint8Array(raw, 1, 4);
          const dataView = new DataView(raw, 2, 3);
          const int32 = new Int32Array([7, -8]);
          const root = {
            primitiveSummary: [
              true,
              null,
              true,
              false,
              123.5,
              "text",
              Number.isNaN(NaN),
            ],
            missing: undefined,
            bigint: 123456789012345678901234567890n,
            date: new Date(1700000000000),
            regexp: /a+b/gi,
            map,
            set,
            left: shared,
            right: shared,
            array: [1, "two", { three: [3] }],
            ab: raw,
            view,
            dataView,
            int32,
          };
          root.self = root;
          const bytes = core.serialize(root);
          const out = core.deserialize(bytes);
          const checks = [
            bytes instanceof Uint8Array,
            out !== null && typeof out === "object",
            out.missing === undefined && "missing" in out,
            out.bigint === 123456789012345678901234567890n,
            out.primitiveSummary.join(",") === "true,,true,false,123.5,text,true",
            out.date instanceof Date && out.date.getTime() === 1700000000000,
            out.regexp instanceof RegExp && out.regexp.source === "a+b" &&
              out.regexp.flags === "gi",
            out.map instanceof Map && out.map.get(out.left) === "mapped" &&
              out.map.get("primitive") === 3,
            out.set instanceof Set && out.set.has(out.left) && out.set.has(7),
            out.left === out.right,
            out.self === out,
            Array.isArray(out.array) && out.array[2].three[0] === 3,
            out.ab instanceof ArrayBuffer && out.ab.byteLength === 8 &&
              Array.from(new Uint8Array(out.ab)).join(",") === "0,1,2,3,4,5,6,7",
            out.view instanceof Uint8Array && out.view.byteOffset === 1 &&
              out.view.length === 4 && out.view.buffer === out.ab &&
              Array.from(out.view).join(",") === "1,2,3,4",
            out.dataView instanceof DataView && out.dataView.byteOffset === 2 &&
              out.dataView.byteLength === 3 && out.dataView.buffer === out.ab &&
              out.dataView.getUint8(0) === 2,
            out.int32 instanceof Int32Array && Array.from(out.int32).join(",") === "7,-8",
          ];
          globalThis.cloneSummary = checks.join("|");

          const rejectName = (value) => {
            try { core.serialize(value); return "ok"; }
            catch (error) { return error.name; }
          };
          globalThis.cloneRejectSummary = [
            rejectName(() => {}),
            rejectName(Symbol("x")),
            rejectName(Symbol.for("registry")),
            rejectName(new WeakMap()),
            rejectName(new WeakSet()),
            rejectName(Promise.resolve(1)),
          ].join("|");

          const uncloneable = new WeakSet();
          globalThis.__thinpack_uncloneable = uncloneable;
          const marked = {};
          uncloneable.add(marked);
          let uncloneableNested = "";
          try { core.serialize({ nested: [marked] }); }
          catch (error) { uncloneableNested = error.name; }
          let uncloneableDirect = "";
          try { core.serialize(marked); }
          catch (error) { uncloneableDirect = error.name; }
          globalThis.uncloneableSummary = `${uncloneableNested}|${uncloneableDirect}`;
          delete globalThis.__thinpack_uncloneable;
          globalThis.cloneAfterFailure = core.deserialize(core.serialize({ ok: 1 })).ok;
        })();
        0;
        "#,
    )
    .expect("clone roundtrip script");

    assert_eq!(
        eval_text(&mut core, "globalThis.cloneSummary"),
        "true|true|true|true|true|true|true|true|true|true|true|true|true|true|true|true"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.cloneRejectSummary"),
        "DataCloneError|DataCloneError|DataCloneError|DataCloneError|DataCloneError|\
         DataCloneError"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.uncloneableSummary"),
        "DataCloneError|DataCloneError"
    );
    assert_eq!(
        core.evaluate("globalThis.cloneAfterFailure")
            .expect("clone after failure"),
        OpValue::Number(1.0)
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the test keeps host-object and transferable-clone assertions in one JS fixture"
)]
fn core_structured_clone_host_objects_and_transferables() {
    let mut core = test_core(Extension::new("clone-host-transfer"));
    core.evaluate(
        r#"
        (() => {
          const core = __thinpack.core;
          const brand = core.hostObjectBrand;
          let brandCalls = 0;
          class Port {
            constructor(value) { this.value = value; }
            [brand]() {
              brandCalls++;
              return { type: "Port", value: this.value };
            }
          }
          const port = new Port(42);
          const topBytes = core.serialize(port);
          const deserializers = {
            Port(payload) {
              if (payload.value !== 42 && payload.value !== 7) {
                throw new Error("unexpected payload");
              }
              return { restored: payload.value, type: payload.type };
            },
          };
          const topOut = core.deserialize(topBytes, { deserializers });
          const graph = { first: port, second: port, list: [port, { nested: port }] };
          graph.self = graph;
          const graphBytes = core.serialize(graph);
          const graphOut = core.deserialize(graphBytes, { deserializers });
          let missingError = "";
          try { core.deserialize(graphBytes); }
          catch (error) { missingError = error.message; }
          let wrongTypeError = "";
          try { core.deserialize(graphBytes, { deserializers: {} }); }
          catch (error) { wrongTypeError = error.message; }
          let badDeserializers = "";
          try { core.deserialize(graphBytes, { deserializers: 7 }); }
          catch (error) { badDeserializers = error instanceof TypeError ? "TypeError" : error.name; }

          class Inner {
            constructor(value) { this.value = value; }
            [brand]() { return { type: "Port", value: this.value }; }
          }
          const inner = new Inner(7);
          class Wrapper {
            [brand]() { return { type: "Wrapper", inner }; }
          }
          const wrapperBytes = core.serialize(new Wrapper());
          const wrapperOut = core.deserialize(wrapperBytes, {
            deserializers: {
              Wrapper: (payload) => ({ inner: payload.inner }),
              Port: (payload) => ({ restored: payload.value }),
            },
          });

          class BadPayload {
            [brand]() { return 123; }
          }
          const badPayloadBytes = core.serialize(new BadPayload());
          let badPayloadError = "";
          try { core.deserialize(badPayloadBytes, { deserializers: {} }); }
          catch (error) { badPayloadError = error.message; }

          const listed = { listed: true };
          const listedBytes = core.serialize({ value: listed }, { hostObjects: [listed] });
          const substitute = { replaced: true };
          const listedOut = core.deserialize(listedBytes, { hostObjects: [substitute] });
          let missingHostObject = "";
          try { core.deserialize(listedBytes); }
          catch (error) { missingHostObject = error.message; }

          const transferBuf = new ArrayBuffer(4);
          new Uint8Array(transferBuf).set([1, 2, 3, 4]);
          const transferView = new Uint8Array(transferBuf, 1, 2);
          const transferBytes = core.serialize(
            { buf: transferBuf, view: transferView },
            { transferredArrayBuffers: [transferBuf] },
          );
          const senderDetached = transferBuf.detached === true &&
            transferBuf.byteLength === 0 && transferView.length === 0;
          const restored = core.deserialize(transferBytes);
          const restoredSummary = [
            senderDetached,
            restored.buf instanceof ArrayBuffer,
            !restored.buf.detached,
            Array.from(new Uint8Array(restored.buf)).join(",") === "1,2,3,4",
            restored.view instanceof Uint8Array,
            restored.view.byteOffset === 1,
            restored.view.length === 2,
            restored.view.buffer === restored.buf,
            Array.from(restored.view).join(",") === "2,3",
            restored.buf !== transferBuf,
          ].join("|");

          const unused = new ArrayBuffer(2);
          core.serialize(1, { transferredArrayBuffers: [unused] });
          const unusedDetached = unused.detached === true;
          let nonArrayBuffer = "";
          try {
            core.serialize(1, { transferredArrayBuffers: [new SharedArrayBuffer(4)] });
          } catch (error) {
            nonArrayBuffer = error instanceof TypeError ? "TypeError" : error.name;
          }
          const dupBuf = new ArrayBuffer(1);
          let duplicateError = "";
          try { core.serialize(1, { transferredArrayBuffers: [dupBuf, dupBuf] }); }
          catch (error) { duplicateError = error.name; }
          let alreadyDetached = "";
          try { core.serialize(1, { transferredArrayBuffers: [unused] }); }
          catch (error) { alreadyDetached = error.name; }
          let notArray = "";
          try { core.serialize(1, { transferredArrayBuffers: 3 }); }
          catch (error) { notArray = error instanceof TypeError ? "TypeError" : error.name; }
          let storageSab = "";
          try { core.serialize({ sab: new SharedArrayBuffer(4) }, { forStorage: true }); }
          catch (error) { storageSab = error.name; }
          const transferOptions = core.deserialize(core.serialize({ x: 1 }), {
            transferredArrayBuffers: [7],
          });
          let badTransferOption = "";
          try {
            core.deserialize(core.serialize({ x: 1 }), {
              transferredArrayBuffers: ["bad"],
            });
          } catch (error) {
            badTransferOption = error instanceof TypeError ? "TypeError" : error.name;
          }

          globalThis.hostSummary = [
            brandCalls === 2,
            topOut.restored === 42 && topOut.type === "Port",
            graphOut.first === graphOut.second,
            graphOut.first === graphOut.list[0],
            graphOut.list[1].nested === graphOut.first,
            graphOut.self === graphOut,
            graphOut.first.restored === 42,
            missingError.includes("Failed to deserialize host object"),
            wrongTypeError.includes("Failed to deserialize host object"),
            badDeserializers,
            wrapperOut.inner.restored === 7,
            badPayloadError.includes("Failed to deserialize host object"),
            listedOut.value === substitute,
            missingHostObject.includes("Failed to deserialize host object"),
          ].join("|");
          globalThis.transferSummary = [
            restoredSummary,
            unusedDetached,
            nonArrayBuffer,
            duplicateError,
            alreadyDetached,
            notArray,
            storageSab,
            transferOptions.x === 1,
            badTransferOption,
          ].join("|");
        })();
        0;
        "#,
    )
    .expect("host and transfer script");

    assert_eq!(
        eval_text(&mut core, "globalThis.hostSummary"),
        "true|true|true|true|true|true|true|true|true|TypeError|true|true|true|true"
    );
    assert_eq!(
        eval_text(&mut core, "globalThis.transferSummary"),
        "true|true|true|true|true|true|true|true|true|true|true|TypeError|TypeError|\
         DataCloneError|TypeError|DataCloneError|true|TypeError"
    );
}

#[test]
fn core_structured_clone_rejects_invalid_bytes_without_crashing() {
    let mut core = test_core(Extension::new("clone-invalid"));
    core.evaluate(
        r#"
        (() => {
          const core = __thinpack.core;
          const good = core.serialize({ a: [1, 2, 3], b: "text" });
          const capture = (fn) => {
            try { fn(); return "none"; }
            catch (error) { return `${error.name}:${error.message}`; }
          };
          const empty = capture(() => core.deserialize(new Uint8Array()));
          const notBytes = capture(() => core.deserialize("nope"));
          const badVersion = good.slice();
          badVersion[4] = 99;
          const versionResult = capture(() => core.deserialize(badVersion));
          const truncated = capture(() => core.deserialize(good.slice(0, good.length - 3)));
          const trailingBytes = new Uint8Array(good.length + 1);
          trailingBytes.set(good);
          trailingBytes[good.length] = 7;
          const trailing = capture(() => core.deserialize(trailingBytes));
          const corrupt = good.slice();
          corrupt[corrupt.length - 1] ^= 0xff;
          const corruptResult = capture(() => core.deserialize(corrupt));
          const garbage = capture(
            () => core.deserialize(new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17])),
          );
          const padded = new Uint8Array(good.length + 4);
          padded.set(good, 2);
          const viaView = core.deserialize(new DataView(padded.buffer, 2, good.length));
          globalThis.invalidSummary = [
            empty,
            notBytes,
            versionResult,
            truncated,
            trailing,
            corruptResult,
            garbage,
          ].join("|");
          globalThis.invalidAfter = `${viaView.b}|${core.deserialize(core.serialize([1, 2])).join(",")}`;
        })();
        0;
        "#,
    )
    .expect("invalid bytes script");

    let summary = eval_text(&mut core, "globalThis.invalidSummary");
    for part in summary.split('|') {
        assert!(part.starts_with("TypeError:"), "{part}");
    }
    assert!(summary.contains("truncated header"), "{summary}");
    assert!(summary.contains("unsupported format version"), "{summary}");
    assert!(summary.contains("truncated payload"), "{summary}");
    assert!(summary.contains("trailing data"), "{summary}");
    assert!(summary.contains("invalid header"), "{summary}");
    assert!(summary.contains("checksum"), "{summary}");
    assert!(
        summary.contains("deserialize expects an ArrayBuffer or ArrayBuffer view"),
        "{summary}"
    );
    assert_eq!(eval_text(&mut core, "globalThis.invalidAfter"), "text|1,2");
}

#[test]
fn core_structured_clone_shared_array_buffer_shares_within_process() {
    let mut core = test_core(Extension::new("sab-shared"));
    core.evaluate(
        r#"
        (() => {
          const core = __thinpack.core;
          const sab = new SharedArrayBuffer(8);
          const view = new Int32Array(sab);
          Atomics.store(view, 0, 7);
          const bytes = core.serialize({ sab });
          const out = core.deserialize(bytes);
          const isSab = out.sab instanceof SharedArrayBuffer;
          const tag = Object.prototype.toString.call(out.sab);
          const observed = Atomics.load(new Int32Array(out.sab), 0);
          Atomics.store(view, 0, 8);
          const afterSenderWrite = Atomics.load(new Int32Array(out.sab), 0);
          Atomics.store(new Int32Array(out.sab), 0, 9);
          const afterReceiverWrite = Atomics.load(view, 0);
          const dropBytes = (() => {
            const temporary = new SharedArrayBuffer(8);
            Atomics.store(new Int32Array(temporary), 0, 11);
            return core.serialize({ sab: temporary });
          })();
          const dropped = core.deserialize(dropBytes);
          const droppedValue = Atomics.load(new Int32Array(dropped.sab), 0);
          globalThis.sabSummary = [
            isSab,
            tag === "[object SharedArrayBuffer]",
            observed,
            afterSenderWrite,
            afterReceiverWrite,
            droppedValue,
          ].join("|");
        })();
        0;
        "#,
    )
    .expect("shared array buffer script");
    assert_eq!(
        eval_text(&mut core, "globalThis.sabSummary"),
        "true|true|7|8|9|11"
    );

    let mut main = test_core(Extension::new("sab-main"));
    let wire = match main
        .evaluate(
            r"
            (() => {
              const core = __thinpack.core;
              const sab = new SharedArrayBuffer(8);
              globalThis.sharedSab = sab;
              Atomics.store(new Int32Array(sab), 0, 7);
              return core.serialize({ sab });
            })()
            ",
        )
        .expect("serialize sab from main core")
    {
        OpValue::Bytes(bytes) => bytes,
        other => panic!("expected bytes, got {other:?}"),
    };
    let mut worker = test_core(Extension::new("sab-worker"));
    let worker_script = format!(
        r"
        (() => {{
          const core = __thinpack.core;
          const bytes = {};
          const out = core.deserialize(bytes);
          const view = new Int32Array(out.sab);
          const observed = Atomics.load(view, 0);
          Atomics.store(view, 0, 9);
          return `${{out.sab instanceof SharedArrayBuffer}}:${{observed}}`;
        }})()
        ",
        bytes_literal(&wire)
    );
    assert_eq!(
        worker
            .evaluate(&worker_script)
            .expect("deserialize sab in worker core"),
        OpValue::Text("true:7".to_owned())
    );
    assert_eq!(
        main.evaluate("Atomics.load(new Int32Array(globalThis.sharedSab), 0)")
            .expect("observe worker write"),
        OpValue::Number(9.0)
    );
}

#[test]
fn core_structured_clone_shared_array_buffer_atomics_across_threads() {
    let mut main = test_core(Extension::new("sab-wait-main"));
    let wire = match main
        .evaluate(
            r"
            (() => {
              const core = __thinpack.core;
              const sab = new SharedArrayBuffer(8);
              globalThis.waitSab = sab;
              const view = new Int32Array(sab);
              Atomics.store(view, 0, 0);
              Atomics.store(view, 1, 0);
              return core.serialize({ sab });
            })()
            ",
        )
        .expect("serialize wait sab")
    {
        OpValue::Bytes(bytes) => bytes,
        other => panic!("expected bytes, got {other:?}"),
    };
    let literal = bytes_literal(&wire);
    let status = std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let mut worker_core = test_core(Extension::new("sab-wait-worker"));
            let script = format!(
                r#"
                (() => {{
                  const core = __thinpack.core;
                  const bytes = {literal};
                  const out = core.deserialize(bytes);
                  const view = new Int32Array(out.sab);
                  const deadline = Date.now() + 5000;
                  for (;;) {{
                    Atomics.notify(view, 0, 1);
                    if (Atomics.load(view, 1) === 1 || Date.now() > deadline) break;
                  }}
                  return Atomics.load(view, 1) === 1 ? "ok" : "timeout";
                }})()
                "#
            );
            let result = worker_core.evaluate(&script).expect("worker notify script");
            match result {
                OpValue::Text(text) => text,
                other => panic!("expected text, got {other:?}"),
            }
        });
        let wait_result = main
            .evaluate(
                r"
                (() => {
                  const view = new Int32Array(globalThis.waitSab);
                  const status = Atomics.wait(view, 0, 0, 5000);
                  Atomics.store(view, 1, 1);
                  return status;
                })()
                ",
            )
            .expect("main wait script");
        let worker_result = worker.join().expect("worker thread joined");
        assert_eq!(worker_result, "ok");
        wait_result
    });
    assert_eq!(status, OpValue::Text("ok".to_owned()));
}

#[test]
fn core_structured_clone_travels_through_ops_like_worker_threads() {
    let mailbox = || {
        Extension::new("clone-mailbox")
            .op(test_ops::sync!("mailbox_send", clone_mailbox_send))
            .op(test_ops::sync!("mailbox_take", clone_mailbox_take))
    };
    let mut main = test_core(mailbox());
    assert_eq!(
        main.evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const brand = core.hostObjectBrand;
              const transferred = new ArrayBuffer(4);
              new Uint8Array(transferred).set([5, 6, 7, 8]);
              globalThis.workerTransferred = transferred;
              const sab = new SharedArrayBuffer(8);
              globalThis.workerSab = sab;
              Atomics.store(new Int32Array(sab), 0, 13);
              const port = {
                [brand]() { return { type: "MessagePort", port: 1, peer: 2 }; },
              };
              const bytes = core.serialize(
                { port, transferred, sab, message: "hello" },
                { transferredArrayBuffers: [transferred] },
              );
              core.ops.mailbox_send(bytes);
              return transferred.detached;
            })()
            "#,
        )
        .expect("main send script"),
        OpValue::Bool(true)
    );
    let mut worker = test_core(mailbox());
    let worker_result = worker
        .evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const data = core.deserialize(core.ops.mailbox_take(), {
                deserializers: {
                  MessagePort: (payload) => ({ port: payload.port, peer: payload.peer }),
                },
              });
              const view = new Int32Array(data.sab);
              Atomics.store(view, 0, 21);
              return [
                `${data.port.port}:${data.port.peer}`,
                data.message,
                data.transferred instanceof ArrayBuffer,
                Array.from(new Uint8Array(data.transferred)).join(","),
                data.sab instanceof SharedArrayBuffer,
                Atomics.load(view, 0),
              ].join("|");
            })()
            "#,
        )
        .expect("worker receive script");
    assert_eq!(
        worker_result,
        OpValue::Text("1:2|hello|true|5,6,7,8|true|21".to_owned())
    );
    assert_eq!(
        main.evaluate(
            r#"
            [
              globalThis.workerTransferred.detached,
              Atomics.load(new Int32Array(globalThis.workerSab), 0),
            ].join("|")
            "#,
        )
        .expect("main observe script"),
        OpValue::Text("true|21".to_owned())
    );
}

#[test]
fn core_shared_array_buffer_from_source_shared_interoperates() {
    let mut main = test_core(Extension::new("external-sab"));
    main.runtime().context.with(|ctx| {
        let sab = rquickjs::ArrayBuffer::from_source_shared(ctx.clone(), vec![1_u8, 2, 3, 4])
            .expect("create external shared buffer");
        ctx.globals()
            .set("externalSab", sab)
            .expect("publish external shared buffer");
    });
    let wire = match main
        .evaluate(
            r#"
            (() => {
              const core = __thinpack.core;
              const sab = globalThis.externalSab;
              if (!(sab instanceof SharedArrayBuffer) || sab.byteLength !== 4) {
                return null;
              }
              if (Array.from(new Uint8Array(sab)).join(",") !== "1,2,3,4") {
                return null;
              }
              return core.serialize({ sab });
            })()
            "#,
        )
        .expect("serialize external shared buffer")
    {
        OpValue::Bytes(bytes) => bytes,
        other => panic!("expected bytes, got {other:?}"),
    };
    let mut worker = test_core(Extension::new("external-sab-worker"));
    let script = format!(
        r"
        (() => {{
          const core = __thinpack.core;
          const bytes = {};
          const out = core.deserialize(bytes);
          const sab = out.sab;
          if (!(sab instanceof SharedArrayBuffer)) return 'not-shared';
          const view = new Uint8Array(sab);
          const before = Array.from(view).join(',');
          view[0] = 9;
          return `${{before}}:${{sab.byteLength}}`;
        }})()
        ",
        bytes_literal(&wire)
    );
    assert_eq!(
        worker
            .evaluate(&script)
            .expect("deserialize external shared buffer in worker"),
        OpValue::Text("1,2,3,4:4".to_owned())
    );
    assert_eq!(
        main.evaluate("new Uint8Array(globalThis.externalSab)[0]")
            .expect("observe external shared buffer write"),
        OpValue::Number(9.0)
    );
}

struct SingleModuleLoader(&'static str, &'static str);

impl ModuleLoader for SingleModuleLoader {
    fn resolve(
        &self,
        specifier: &str,
        _referrer: &str,
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        Ok(ResolvedModule::new(specifier))
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
        if specifier == self.0 {
            Ok(ModuleSource::javascript(self.1))
        } else {
            Err(JsError::generic(format!("unknown module `{specifier}`")))
        }
    }
}

struct PathReferrerLoader {
    seen: Rc<RefCell<Vec<(String, String)>>>,
}

impl ModuleLoader for PathReferrerLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        self.seen
            .borrow_mut()
            .push((specifier.to_owned(), referrer.to_owned()));
        if specifier == "./dep.mjs" && referrer == "file:///app/main.js" {
            Ok(ResolvedModule::new("file:///app/dep.mjs"))
        } else {
            Err(JsError::generic(format!(
                "unexpected import `{specifier}` from `{referrer}`"
            )))
        }
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
        if specifier == "file:///app/dep.mjs" {
            Ok(ModuleSource::javascript("export default 42;"))
        } else {
            Err(JsError::generic(format!("unknown module `{specifier}`")))
        }
    }
}

#[tokio::test]
async fn eval_context_path_filename_keeps_stack_paths_and_resolves_relative_imports() {
    let mut core = test_core(Extension::new("callsite"));
    let seen = Rc::new(RefCell::new(Vec::new()));
    core.set_module_loader(Rc::new(PathReferrerLoader {
        seen: Rc::clone(&seen),
    }))
    .expect("install loader");
    core.evaluate(
        r#"
        const [fn, error] = __thinpack.core.evalContext(`
          (function () {
            const previous = Error.prepareStackTrace;
            try {
              Error.prepareStackTrace = (_, frames) => frames;
              const frames = new Error("probe").stack;
              globalThis.__evalStackName = frames.find(
                (frame) => frame.getFileName() === "/app/main.js",
              ).getFileName();
            } finally {
              Error.prepareStackTrace = previous;
            }
            globalThis.__pathImport = import("./dep.mjs").then((module) => {
              globalThis.__pathImport = module.default;
            });
          })
        `, "/app/main.js");
        if (error !== null) throw error.thrown;
        fn();
        0;
        "#,
    )
    .expect("evaluate path-named script");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.__evalStackName"),
        "/app/main.js"
    );
    assert_eq!(
        core.evaluate("globalThis.__pathImport")
            .expect("import result"),
        OpValue::Number(42.0)
    );
    assert_eq!(
        *seen.borrow(),
        vec![("./dep.mjs".to_owned(), "file:///app/main.js".to_owned())]
    );
}

#[test]
fn typed_array_views_round_trip_empty_generic_and_detached_cases() {
    fn mirror(args: &[OpValue]) -> OpValue {
        match args {
            [value] => value.clone(),
            _ => OpValue::error(JsError::new("TypeError", "mirror expects one value")),
        }
    }

    let mut core = test_core(Extension::new("typed-arrays").op(test_ops::sync!("mirror", mirror)));
    assert_eq!(
        core.evaluate(
            r#"
            (() => {
              const ops = __thinpack.ops;
              const emptyU8 = ops.mirror(new Uint8Array(0));
              const emptyI16 = ops.mirror(new Int16Array(0));
              const int16 = ops.mirror(new Int16Array([0x0102, 0x0304]));
              const detached = new Uint8Array([1, 2]);
              __thinpack.core.serialize(detached.buffer, {
                transferredArrayBuffers: [detached.buffer],
              });
              let detachedError = "none";
              try {
                ops.mirror(detached);
              } catch (error) {
                detachedError = `${error.name}:${error.message}`;
              }
              return [
                emptyU8 instanceof Uint8Array && emptyU8.length === 0,
                emptyI16 instanceof ArrayBuffer && emptyI16.byteLength === 0,
                int16 instanceof ArrayBuffer && new Uint8Array(int16).length === 4,
                detachedError,
              ].join("|");
            })()
            "#,
        )
        .expect("typed array conversions"),
        OpValue::Text("true|true|true|TypeError:detached Uint8Array".to_owned())
    );
}

#[tokio::test]
async fn converting_object_results_does_not_leave_a_pending_exception() {
    let mut core = test_core(Extension::new("conversion"));
    assert_eq!(
        core.evaluate("new Uint8Array([1, 2, 3])")
            .expect("typed array result"),
        OpValue::Bytes(vec![1, 2, 3])
    );
    assert_eq!(
        core.evaluate("({ value: 7 })").expect("object result"),
        OpValue::Object(vec![("value".to_owned(), OpValue::Number(7.0))])
    );
    core.set_module_loader(Rc::new(SingleModuleLoader(
        "file:///virtual/imported.js",
        "export default 42;",
    )))
    .expect("install loader");
    core.evaluate(
        r"
        globalThis.__pendingImport = undefined;
        import('file:///virtual/imported.js').then((module) => {
          globalThis.__pendingImport = module.default;
        });
        0;
        ",
    )
    .expect("start dynamic import");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.__pendingImport")
            .expect("observe import result"),
        OpValue::Number(42.0)
    );
}

struct AttributeLoader {
    attributes: Rc<RefCell<Vec<(String, String)>>>,
}

impl ModuleLoader for AttributeLoader {
    fn resolve(
        &self,
        specifier: &str,
        _referrer: &str,
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        Ok(ResolvedModule::new(specifier))
    }

    fn resolve_with_attributes(
        &self,
        specifier: &str,
        _referrer: &str,
        attributes: &[(String, String)],
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        self.attributes
            .borrow_mut()
            .extend(attributes.iter().cloned());
        Ok(ResolvedModule::new(specifier))
    }

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
        if specifier == "file:///attrs/data.json" {
            Ok(ModuleSource::json("{\"value\":7}"))
        } else {
            Err(JsError::generic(format!("unknown module `{specifier}`")))
        }
    }
}

#[test]
fn forwards_import_attributes_to_the_host_loader() {
    let attributes = Rc::new(RefCell::new(Vec::new()));
    let mut core = test_core(Extension::new("attrs"));
    core.set_module_loader(Rc::new(AttributeLoader {
        attributes: Rc::clone(&attributes),
    }))
    .expect("install loader");
    let main = core
        .register_module(
            "file:///attrs/main.js",
            r#"
            import data from "file:///attrs/data.json" with { type: "json" };
            globalThis.attrValue = data.value;
            export default data.value;
            "#,
        )
        .expect("register main");
    core.evaluate_module("file:///attrs/main.js")
        .expect("evaluate main");
    assert_eq!(
        core.module_status(main).expect("main status"),
        ModuleStatus::Evaluated
    );
    assert_eq!(
        core.evaluate("globalThis.attrValue")
            .expect("observe attribute module"),
        OpValue::Number(7.0)
    );
    assert_eq!(
        *attributes.borrow(),
        vec![("type".to_owned(), "json".to_owned())]
    );
}

struct PropertyErrorLoader;

impl ModuleLoader for PropertyErrorLoader {
    fn resolve(
        &self,
        specifier: &str,
        _referrer: &str,
        _host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, JsError> {
        Err(
            JsError::new("TypeError", format!("cannot resolve `{specifier}`"))
                .with_code("ERR_MODULE_NOT_FOUND")
                .with_property("url", "file:///missing.js")
                .with_property("detail", "extra"),
        )
    }

    fn load(&self, _specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
        Ok(ModuleSource::javascript(""))
    }
}

#[tokio::test]
async fn module_error_properties_reach_exceptions_and_rejections() {
    let mut core = test_core(Extension::new("module-errors"));
    core.set_module_loader(Rc::new(PropertyErrorLoader))
        .expect("install loader");
    let id = core
        .evaluate_host_module("missing.js")
        .expect("host evaluation");
    match core.module_status(id).expect("status") {
        ModuleStatus::Rejected(exception) => {
            assert_eq!(exception.name, "TypeError");
            assert_eq!(exception.message, "cannot resolve `missing.js`");
            assert_eq!(exception.code.as_deref(), Some("ERR_MODULE_NOT_FOUND"));
            assert_eq!(exception.property("url"), Some("file:///missing.js"));
            assert_eq!(exception.property("detail"), Some("extra"));
        }
        other => panic!("expected rejection, got {other:?}"),
    }
    core.evaluate(
        r"
        globalThis.__moduleError = undefined;
        import('dynamic-missing.js').catch((error) => {
          globalThis.__moduleError = [
            error.name, error.message, error.code, error.url, error.detail,
          ].join('|');
        });
        0;
        ",
    )
    .expect("start dynamic import failure");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.__moduleError"),
        "TypeError|cannot resolve `dynamic-missing.js`|ERR_MODULE_NOT_FOUND|file:///missing.js|extra"
    );
}

#[cfg(feature = "wasm")]
const WASM_MAIN: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 26, 5, 96, 2, 127, 127, 1, 127, 96, 1, 127, 1, 127, 96, 0, 0,
    96, 0, 2, 127, 126, 96, 2, 126, 126, 1, 126, 2, 11, 1, 3, 101, 110, 118, 3, 108, 111, 103, 0,
    1, 3, 7, 6, 0, 1, 2, 3, 4, 1, 5, 3, 1, 0, 1, 7, 67, 7, 6, 109, 101, 109, 111, 114, 121, 2, 0,
    3, 97, 100, 100, 0, 1, 8, 99, 97, 108, 108, 95, 108, 111, 103, 0, 2, 11, 117, 110, 114, 101,
    97, 99, 104, 97, 98, 108, 101, 0, 3, 5, 109, 117, 108, 116, 105, 0, 4, 7, 105, 54, 52, 95, 97,
    100, 100, 0, 5, 5, 108, 111, 97, 100, 56, 0, 6, 10, 46, 6, 7, 0, 32, 0, 32, 1, 106, 11, 9, 0,
    32, 0, 16, 0, 65, 1, 106, 11, 3, 0, 0, 11, 6, 0, 65, 7, 66, 9, 11, 7, 0, 32, 0, 32, 1, 124, 11,
    7, 0, 32, 0, 45, 0, 0, 11,
];

#[cfg(feature = "wasm")]
const WASM_GROW: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 10, 2, 96, 1, 127, 1, 127, 96, 0, 1, 127, 3, 3, 2, 0, 1, 5, 4,
    1, 1, 1, 3, 7, 24, 3, 6, 109, 101, 109, 111, 114, 121, 2, 0, 4, 103, 114, 111, 119, 0, 0, 4,
    115, 105, 122, 101, 0, 1, 10, 13, 2, 6, 0, 32, 0, 64, 0, 11, 4, 0, 63, 0, 11,
];

#[cfg(feature = "wasm")]
const WASM_GLOBAL: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 1, 5, 1, 96, 0, 1, 127, 2, 10, 1, 3, 101, 110, 118, 1, 103, 3,
    127, 0, 3, 3, 2, 0, 0, 6, 6, 1, 127, 1, 65, 5, 11, 7, 25, 3, 4, 114, 101, 97, 100, 0, 0, 4, 98,
    117, 109, 112, 0, 1, 7, 99, 111, 117, 110, 116, 101, 114, 3, 1, 10, 18, 2, 4, 0, 35, 0, 11, 11,
    0, 35, 1, 65, 1, 106, 36, 1, 35, 1, 11,
];

#[cfg(feature = "wasm")]
const WASM_CUSTOM_SECTION: &[u8] = &[
    0, 97, 115, 109, 1, 0, 0, 0, 0, 7, 3, 102, 111, 111, 98, 97, 114,
];

#[cfg(feature = "wasm")]
const WASM_INVALID: &[u8] = &[0, 97, 115, 109, 2, 0, 0, 0];

#[cfg(feature = "wasm")]
fn wasm_library_available() -> bool {
    std::env::var_os("THINPACK_WAMR_LIB").is_some_and(|path| std::path::Path::new(&path).is_file())
}

#[cfg(feature = "wasm")]
#[test]
fn pending_wasm_library_slot_is_first_write_wins_and_flushes_once() {
    use super::{PendingWasmLibrary, PendingWasmLibrarySlot};

    let mut slot = PendingWasmLibrarySlot::new();
    slot.set(PendingWasmLibrary::Path(std::path::PathBuf::from(
        "/first/libiwasm.so",
    )));
    slot.set(PendingWasmLibrary::Embedded(vec![1, 2, 3]));

    let mut seen = Vec::new();
    slot.flush(|config| match config {
        PendingWasmLibrary::Path(path) => seen.push(path.to_string_lossy().into_owned()),
        PendingWasmLibrary::Embedded(_) => seen.push("embedded".to_owned()),
        PendingWasmLibrary::EmbeddedLazy(_) => seen.push("lazy".to_owned()),
    });
    assert_eq!(seen, vec!["/first/libiwasm.so"]);

    // Subsequent writes and flushes after installation are no-ops.
    slot.set(PendingWasmLibrary::EmbeddedLazy(Box::new(|| {
        panic!("late wasm library loader must not be invoked")
    })));
    slot.flush(|_| panic!("second flush must not invoke consumer"));
}

#[cfg(feature = "wasm")]
#[test]
fn webassembly_is_absent_without_wasm_extension() {
    let mut core = test_core(Extension::new("empty"));
    let script = r#"
      const [id, realmGlobal] = __thinpack.core.realmCreate();
      const [threw, realmType] = __thinpack.core.realmRun(id, "typeof WebAssembly", "<realm>", 0, 0, 0);
      __thinpack.core.realmDestroy(id);
      globalThis.__wasmAbsent = [
        typeof globalThis.WebAssembly,
        typeof realmGlobal.WebAssembly,
        threw,
        realmType,
      ].join("|");
    "#;
    core.evaluate(script)
        .expect("check WebAssembly absent without wasm extension");
    assert_eq!(
        eval_text(&mut core, "globalThis.__wasmAbsent"),
        "undefined|undefined|false|undefined"
    );
}

#[cfg(feature = "wasm")]
#[test]
fn webassembly_installs_with_expected_node_surface() {
    let mut core = test_core(crate::wasm_extension());
    let script = r#"
      const descriptor = Object.getOwnPropertyDescriptor(globalThis, "WebAssembly");
      const memory = new WebAssembly.Memory({ initial: 2, maximum: 4 });
      const view = new Uint8Array(memory.buffer);
      view[0] = 42;
      const oldBuffer = memory.buffer;
      const oldPages = memory.grow(1);
      const global = new WebAssembly.Global({ value: "i32", mutable: true }, 7);
      global.value = 9;
      const table = new WebAssembly.Table({ initial: 2, element: "anyfunc" });
      const compileError = new WebAssembly.CompileError("bad");
      globalThis.__wasmStandalone = [
        typeof WebAssembly,
        descriptor.enumerable,
        descriptor.writable,
        Object.prototype.toString.call(WebAssembly),
        memory instanceof WebAssembly.Memory,
        Object.prototype.toString.call(memory),
        memory.buffer.byteLength,
        oldBuffer.byteLength,
        oldPages,
        new Uint8Array(memory.buffer)[0],
        global instanceof WebAssembly.Global,
        global.value,
        global.valueOf(),
        table instanceof WebAssembly.Table,
        table.length,
        table.get(0),
        compileError instanceof Error,
        compileError.name,
        new WebAssembly.RuntimeError("x") instanceof WebAssembly.RuntimeError,
      ].join("|");
    "#;
    core.evaluate(script)
        .expect("standalone WebAssembly script");
    assert_eq!(
        eval_text(&mut core, "globalThis.__wasmStandalone"),
        "object|false|true|[object WebAssembly]|true|[object WebAssembly.Memory]|196608|0|2|42|true|9|9|true|2||true|CompileError|true"
    );
}

#[cfg(feature = "wasm")]
#[test]
fn webassembly_installs_in_vm_realms_and_hides_init_op() {
    let mut core = test_core(crate::wasm_extension());
    let script = r#"
      const hasInitOp = Object.prototype.hasOwnProperty.call(
        __thinpack.ops,
        "op_thinpack_wasm_install",
      );
      const [id] = __thinpack.core.realmCreate();
      const [threw, result] = __thinpack.core.realmRun(
        id,
        `(() => {
          const memory = new WebAssembly.Memory({ initial: 1, maximum: 2 });
          const view = new Uint8Array(memory.buffer);
          view[0] = 17;
          const global = new WebAssembly.Global({ value: "i32", mutable: true }, 5);
          global.value = 11;
          return [
            typeof WebAssembly,
            Object.prototype.toString.call(WebAssembly),
            memory instanceof WebAssembly.Memory,
            memory.buffer.byteLength,
            view[0],
            global.value,
            new WebAssembly.CompileError("x") instanceof Error,
          ].join("|");
        })()`,
        "<wasm-realm>",
        0,
        0,
        0,
      );
      const [threwSame, sameGlobal] = __thinpack.core.realmRun(
        id,
        "WebAssembly",
        "<wasm-realm-ref>",
        0,
        0,
        0,
      );
      __thinpack.core.realmDestroy(id);
      globalThis.__wasmRealmResult = [
        hasInitOp,
        threw,
        result,
        threwSame,
        sameGlobal !== globalThis.WebAssembly,
      ].join("::");
    "#;
    core.evaluate(script).expect("vm realm WebAssembly script");
    assert_eq!(
        eval_text(&mut core, "globalThis.__wasmRealmResult"),
        "false::false::object|[object WebAssembly]|true|65536|17|11|true::false::true"
    );
}

#[cfg(feature = "wasm")]
#[test]
fn webassembly_missing_library_reports_wamr_env_hint() {
    if std::env::var_os("THINPACK_WAMR_LIB").is_some() {
        return;
    }
    let mut core = test_core(crate::wasm_extension());
    core.evaluate(
        r#"
        globalThis.__wasmMissingResult = (() => {
          try {
            WebAssembly.validate(new Uint8Array([0,97,115,109,1,0,0,0]));
            return "loaded";
          } catch (error) {
            return error.name + ":" + error.message;
          }
        })();
        "#,
    )
    .expect("missing library probe");
    let result = eval_text(&mut core, "globalThis.__wasmMissingResult");
    if result == "loaded" {
        // A compatible WAMR library was found through the default search path.
        return;
    }
    assert!(
        result.contains("THINPACK_WAMR_LIB"),
        "missing library error must mention THINPACK_WAMR_LIB: {result}"
    );
    assert!(
        result.starts_with("Error:"),
        "missing library error should be a plain Error: {result}"
    );
}

#[cfg(feature = "wasm")]
#[tokio::test]
async fn webassembly_validates_compiles_instantiates_and_marshals_values() {
    if !wasm_library_available() {
        return;
    }
    let mut core = test_core(crate::wasm_extension());
    let script = format!(
        r#"
        const mainBytes = {};
        const invalidBytes = {};
        const logCalls = [];
        const module = new WebAssembly.Module(mainBytes);
        const instance = new WebAssembly.Instance(module, {{
          env: {{ log(value) {{ logCalls.push(value); return value * 3; }} }},
        }});
        const ex = instance.exports;
        const results = [];
        const push = (value) => results.push(String(value));
        push(WebAssembly.validate(mainBytes));
        push(WebAssembly.validate(invalidBytes));
        push(module instanceof WebAssembly.Module);
        push(Object.prototype.toString.call(module));
        push(WebAssembly.Module.imports(module).map((x) => `${{x.module}}.${{x.name}}:${{x.kind}}`).join(","));
        push(WebAssembly.Module.exports(module).map((x) => `${{x.name}}:${{x.kind}}`).join(","));
        let compileError = "";
        try {{ new WebAssembly.Module(invalidBytes); }} catch (error) {{
          compileError = `${{error instanceof WebAssembly.CompileError}}:${{error.name}}`;
        }}
        push(compileError);
        let linkError = "";
        try {{ new WebAssembly.Instance(module, {{ env: {{}} }}); }} catch (error) {{
          linkError = `${{error instanceof WebAssembly.LinkError}}:${{error.name}}`;
        }}
        push(linkError);
        let typeError = "";
        try {{ new WebAssembly.Instance(module, {{}}); }} catch (error) {{ typeError = error.name; }}
        push(typeError);
        push(instance instanceof WebAssembly.Instance);
        push(Object.prototype.toString.call(instance));
        push(ex.add(2, 3));
        push(ex.add(1.9, "2"));
        push(ex.call_log(4));
        push(logCalls.join(","));
        push(ex.multi().join(":"));
        push(ex.i64_add(7n, 8n) === 15n);
        push(ex.add.name);
        push(ex.add.length);
        let trap = "";
        try {{ ex.unreachable(); }} catch (error) {{
          trap = `${{error instanceof WebAssembly.RuntimeError}}:${{error.name}}:${{error.message}}`;
        }}
        push(trap);
        const throwing = new WebAssembly.Instance(module, {{
          env: {{ log() {{ throw new RangeError("boom"); }} }},
        }});
        let hostThrow = "";
        try {{ throwing.exports.call_log(1); }} catch (error) {{
          hostThrow = `${{error.name}}:${{error.message}}`;
        }}
        push(hostThrow);
        const memory = ex.memory;
        push(memory instanceof WebAssembly.Memory);
        push(Object.prototype.toString.call(memory));
        push(memory.buffer.byteLength);
        const view = new Uint8Array(memory.buffer);
        view[5] = 77;
        push(ex.load8(5));
        push(memory.buffer === memory.buffer);
        push(Object.keys(ex.memory).length);
        globalThis.__wasmSyncResults = results;
        Promise.all([
          WebAssembly.compile(mainBytes).then((m) => m instanceof WebAssembly.Module),
          WebAssembly.compile(invalidBytes).then(() => "resolved", (e) => e.name),
          WebAssembly.compile("not-buffer").then(() => "resolved", (e) => e.name),
          WebAssembly.instantiate(mainBytes, {{ env: {{ log: (x) => x }} }}).then((r) =>
            `${{r.module instanceof WebAssembly.Module}}:${{r.instance.exports.add(1, 2)}}`),
          WebAssembly.instantiate(module, {{ env: {{ log: (x) => x }} }}).then((r) =>
            `${{r instanceof WebAssembly.Instance}}:${{r.exports.call_log(5)}}`),
          WebAssembly.instantiate(invalidBytes).then(() => "resolved", (e) => e.name),
          WebAssembly.instantiate("not-buffer").then(() => "resolved", (e) => e.name),
        ]).then((values) => {{ globalThis.__wasmAsyncResults = values; }}, (error) => {{ globalThis.__wasmAsyncResults = [`REJECTED:${{error.name}}:${{error.message}}`]; }});
        0;
        "#,
        bytes_literal(WASM_MAIN),
        bytes_literal(WASM_INVALID),
    );
    core.evaluate(&script).expect("wasm main script");
    assert_eq!(
        eval_text(&mut core, "globalThis.__wasmSyncResults.join('|')"),
        concat!(
            "true|false|true|[object WebAssembly.Module]|env.log:function|",
            "memory:memory,add:function,call_log:function,unreachable:function,multi:function,i64_add:function,load8:function|",
            "true:CompileError|true:LinkError|TypeError|true|[object WebAssembly.Instance]|",
            "5|3|13|4|7:9|true|1|2|true:RuntimeError:unreachable|RangeError:boom|",
            "true|[object WebAssembly.Memory]|65536|77|true|0"
        )
    );
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.__wasmAsyncResults.join('|')"),
        "true|CompileError|TypeError|true:3|true:6|CompileError|TypeError"
    );
}

#[cfg(feature = "wasm")]
#[test]
fn webassembly_exported_memory_growth_refreshes_and_detaches_buffer() {
    if !wasm_library_available() {
        return;
    }
    let mut core = test_core(crate::wasm_extension());
    let script = format!(
        r#"
        const module = new WebAssembly.Module({});
        const instance = new WebAssembly.Instance(module);
        const exports = instance.exports;
        const memory = exports.memory;
        const before = memory.buffer;
        new Uint8Array(before)[0] = 99;
        const view = new Uint8Array(before);
        const initialSize = exports.size();
        const previousPages = exports.grow(1);
        const after = memory.buffer;
        let hostGrowPrev = -1;
        let hostGrowOverflow = "";
        let afterHost = after;
        try {{
          hostGrowPrev = memory.grow(1);
          afterHost = memory.buffer;
          try {{ memory.grow(1); }} catch (error) {{ hostGrowOverflow = error.name; }}
        }} catch (error) {{
          // Older unpatched WAMR returns false from wasm_memory_grow; it must
          // still surface as a spec-compliant RangeError.
          hostGrowOverflow = error.name;
        }}
        const hostGrowWorked = hostGrowPrev === 2
          && after.byteLength === 0
          && afterHost.byteLength === 196608
          && exports.size() === 3
          && new Uint8Array(afterHost)[0] === 99;
        globalThis.__wasmGrowResult = [
          initialSize,
          previousPages,
          before.byteLength,
          before === after,
          view.length,
          new Uint8Array(afterHost)[0],
          hostGrowPrev === -1 || hostGrowWorked,
          hostGrowOverflow,
        ].join("|");
        "#,
        bytes_literal(WASM_GROW)
    );
    core.evaluate(&script).expect("wasm grow script");
    assert_eq!(
        eval_text(&mut core, "globalThis.__wasmGrowResult"),
        "1|1|0|false|0|99|true|RangeError"
    );
}

#[cfg(feature = "wasm")]
#[test]
fn webassembly_globals_imports_and_custom_sections_work() {
    if !wasm_library_available() {
        return;
    }
    let mut core = test_core(crate::wasm_extension());
    let script = format!(
        r#"
        const module = new WebAssembly.Module({});
        const instance = new WebAssembly.Instance(module, {{ env: {{ g: 10 }} }});
        const ex = instance.exports;
        const globalInstance = new WebAssembly.Instance(module, {{
          env: {{ g: new WebAssembly.Global({{ value: "i32" }}, 20) }},
        }});
        let mutabilityError = "";
        try {{
          new WebAssembly.Instance(module, {{
            env: {{ g: new WebAssembly.Global({{ value: "i32", mutable: true }}, 1) }},
          }});
        }} catch (error) {{ mutabilityError = error.name; }}
        const customModule = new WebAssembly.Module({});
        const custom = WebAssembly.Module.customSections(customModule, "foo");
        globalThis.__wasmGlobalResult = [
          ex.read(),
          ex.counter instanceof WebAssembly.Global,
          ex.counter.value,
          ex.bump(),
          ex.counter.value,
          ex.counter.valueOf(),
          globalInstance.exports.read(),
          mutabilityError,
          custom.length,
          new Uint8Array(custom[0]).join(","),
        ].join("|");
        "#,
        bytes_literal(WASM_GLOBAL),
        bytes_literal(WASM_CUSTOM_SECTION)
    );
    core.evaluate(&script).expect("wasm global script");
    assert_eq!(
        eval_text(&mut core, "globalThis.__wasmGlobalResult"),
        "10|true|5|6|6|6|20|LinkError|1|98,97,114"
    );
}

#[test]
fn resized_resizable_array_buffer_views_read_and_write_live_length() {
    fn read_bytes(
        ctx: &rquickjs::Ctx<'_>,
        args: &[rquickjs::qjs::JSValue],
    ) -> Result<rquickjs::qjs::JSValue, JsError> {
        let Some(&arg) = args.first() else {
            return Err(JsError::new("TypeError", "read_bytes expects a buffer"));
        };
        let raw = super::typed_array_raw_inner(ctx, arg, false)
            .ok_or_else(|| JsError::new("TypeError", "read_bytes expects a live buffer"))?;
        // SAFETY: `raw` points to the live backing bytes of `arg` in `ctx`, and
        // `TypedArray::new_copy` copies them before returning to JavaScript.
        let array = rquickjs::TypedArray::<u8>::new_copy(ctx.clone(), unsafe { raw.as_ref() })
            .map_err(|error| JsError::generic(error.to_string()))?;
        Ok(super::value_into_raw(ctx, array.into_value()))
    }

    fn increment_bytes(
        ctx: &rquickjs::Ctx<'_>,
        args: &[rquickjs::qjs::JSValue],
    ) -> Result<rquickjs::qjs::JSValue, JsError> {
        let Some(&arg) = args.first() else {
            return Err(JsError::new(
                "TypeError",
                "increment_bytes expects a mutable buffer",
            ));
        };
        let mut raw = super::typed_array_raw_inner(ctx, arg, true).ok_or_else(|| {
            JsError::new("TypeError", "increment_bytes expects a live mutable buffer")
        })?;
        // SAFETY: `raw` points to the live, mutable backing bytes of `arg` in `ctx`
        // and does not run JavaScript or escape this scope.
        let bytes = unsafe { raw.as_mut() };
        for byte in &mut *bytes {
            *byte = byte.wrapping_add(1);
        }
        let len = i32::try_from(bytes.len()).expect("test buffer length fits i32");
        Ok(super::value_into_raw(
            ctx,
            rquickjs::Value::new_int(ctx.clone(), len),
        ))
    }

    let mut core = test_core(
        Extension::new("rab")
            .op(OpDecl::direct_sync("read_bytes", read_bytes))
            .op(OpDecl::direct_sync("increment_bytes", increment_bytes)),
    );

    let result = eval_text(
        &mut core,
        r#"
        const rab = new ArrayBuffer(8, { maxByteLength: 16 });
        const view = new Uint8Array(rab);
        view.set([1, 2, 3, 4, 5, 6, 7, 8]);

        // Shrink the resizable buffer and verify both read and mutable ops use the live length.
        rab.resize(3);
        const shrunkRead = Array.from(__thinpack.ops.read_bytes(view)).join(",");
        const shrunkMutLen = __thinpack.ops.increment_bytes(view);
        const shrunkAfter = Array.from(view).join(",");

        // Grow the resizable buffer beyond its initial length and verify both read and mutable ops.
        rab.resize(10);
        view[9] = 40;
        const grownRead = Array.from(__thinpack.ops.read_bytes(view)).join(",");
        const grownMutLen = __thinpack.ops.increment_bytes(view);
        const grownAfter = Array.from(view).join(",");

        // Resize to 0 bytes.
        rab.resize(0);
        const emptyRead = __thinpack.ops.read_bytes(view).length;
        const emptyMutLen = __thinpack.ops.increment_bytes(view);

        // Non-zero offset view shrunk out-of-bounds must be rejected.
        rab.resize(6);
        const offsetView = new Uint8Array(rab, 4);
        rab.resize(2);
        let oobReadErr = "";
        try { __thinpack.ops.read_bytes(offsetView); } catch (error) { oobReadErr = error.name; }
        let oobMutErr = "";
        try { __thinpack.ops.increment_bytes(offsetView); } catch (error) { oobMutErr = error.name; }

        [
          shrunkRead,
          shrunkMutLen,
          shrunkAfter,
          grownRead,
          grownMutLen,
          grownAfter,
          emptyRead,
          emptyMutLen,
          oobReadErr,
          oobMutErr,
        ].join("|");
        "#,
    );

    assert_eq!(
        result,
        concat!(
            "1,2,3|3|2,3,4|",
            "2,3,4,0,0,0,0,0,0,40|10|3,4,5,1,1,1,1,1,1,41|",
            "0|0|TypeError|TypeError"
        )
    );
}

#[test]
fn immutable_array_buffer_rejects_mutable_buffer_op_without_mutating() {
    fn fill_bytes(
        ctx: &rquickjs::Ctx<'_>,
        args: &[rquickjs::qjs::JSValue],
    ) -> Result<rquickjs::qjs::JSValue, JsError> {
        let Some(&arg) = args.first() else {
            return Err(JsError::new(
                "TypeError",
                "fill_bytes expects a mutable buffer",
            ));
        };
        let mut raw = super::typed_array_raw_inner(ctx, arg, true)
            .ok_or_else(|| JsError::new("TypeError", "fill_bytes expects a live mutable buffer"))?;
        // SAFETY: `raw` points to the live, mutable backing bytes of `arg` in `ctx`
        // and does not run JavaScript or escape this scope.
        unsafe { raw.as_mut() }.fill(0xff);
        Ok(rquickjs::qjs::JS_UNDEFINED)
    }

    let mut core =
        test_core(Extension::new("immutable").op(OpDecl::direct_sync("fill_bytes", fill_bytes)));

    let result = eval_text(
        &mut core,
        r#"
        const source = new Uint8Array([10, 20, 30, 40]);
        const immutable = source.buffer.transferToImmutable();
        const view = new Uint8Array(immutable);
        let errorName = "";
        try {
          __thinpack.ops.fill_bytes(view);
        } catch (error) {
          errorName = error.name;
        }
        `${errorName}|${Array.from(view).join(",")}`;
        "#,
    );

    assert_eq!(result, "TypeError|10,20,30,40");
}

#[tokio::test]
async fn queued_microtask_chain_compacts_and_preserves_order() {
    let mut core = test_core(Extension::new("empty"));
    core.evaluate(
        r"
        globalThis.__mtCount = 0;
        globalThis.__mtDone = false;
        const step = () => {
          globalThis.__mtCount += 1;
          if (globalThis.__mtCount < 3000) {
            queueMicrotask(step);
          } else {
            globalThis.__mtDone = true;
          }
        };
        queueMicrotask(step);
        queueMicrotask(() => {});
        ",
    )
    .expect("schedule chained microtasks");
    assert_eq!(run_idle(&mut core).await, LoopExit::Idle);
    assert_eq!(
        eval_text(
            &mut core,
            "`${globalThis.__mtCount}|${globalThis.__mtDone}`"
        ),
        "3000|true"
    );
}

#[test]
fn realm_run_enforces_timeout_and_restores_handler() {
    let mut core = test_core(Extension::new("empty"));
    let started = std::time::Instant::now();
    let result = eval_text(
        &mut core,
        r#"
        (() => {
          const core = __thinpack.core;
          const started = Date.now();
          const [threw, error] = core.realmRun(
            0,
            "try { while (true) {} } catch (caught) { caught }",
            "timeout.js",
            0,
            0,
            50,
          );
          if (!threw) return "returned";
          if (!(error instanceof Error)) return "not-error";
          if (error.name !== "Error") return "name:" + error.name;
          if (error.code !== "ERR_SCRIPT_EXECUTION_TIMEOUT") return "code:" + error.code;
          if (error.message !== "Script execution timed out after 50ms") {
            return "message:" + error.message;
          }
          if (Date.now() - started > 2000) return "too-slow";

          const [threwAfter, valueAfter] = core.realmRun(
            0,
            "6 * 7",
            "after-timeout.js",
            0,
            0,
            0,
          );
          if (threwAfter || valueAfter !== 42) {
            return "after-timeout:" + threwAfter + ":" + valueAfter;
          }

          const nestedStarted = Date.now();
          const [nestedThrew, nestedError] = core.realmRun(
            0,
            `const core = __thinpack.core;
             core.realmRun(
               0,
               "while (true) {}",
               "inner.js",
               0,
               0,
               5000,
             );
             "done"`,
            "outer.js",
            0,
            0,
            50,
          );
          if (!nestedThrew) return "nested-returned";
          if (nestedError.code !== "ERR_SCRIPT_EXECUTION_TIMEOUT") {
            return "nested-code:" + nestedError.code;
          }
          if (nestedError.message !== "Script execution timed out after 50ms") {
            return "nested-message:" + nestedError.message;
          }
          if (Date.now() - nestedStarted > 2000) return "nested-too-slow";
          return "ok";
        })()
        "#,
    );
    assert_eq!(result, "ok");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "timeout test took {:?}",
        started.elapsed()
    );
}

#[test]
fn cjs_wrapper_unshifts_line_one_columns_and_deduplicates_exception_display() {
    let mut core = test_core(Extension::new("cjs-columns"));
    let prefix = "(function (exports, require, module, __filename, __dirname) {";
    let error = core
        .evaluate_named("/app/raw.js", "throw new Error('raw boom')")
        .expect_err("raw script throws");
    let raw_display = error.exception().expect("js exception").to_string();
    assert_eq!(
        raw_display.matches("Error: raw boom").count(),
        1,
        "header must not repeat: {raw_display}"
    );
    assert!(
        raw_display.contains("/app/raw.js:1:11"),
        "expected unshifted raw column 11: {raw_display}"
    );

    let callsite_body = r#"const prev = Error.prepareStackTrace; try { Error.prepareStackTrace = (_, f) => f; return new Error("cs").stack; } finally { Error.prepareStackTrace = prev; }"#;
    let expected_callsite_col = callsite_body.find("Error(\"cs\")").expect("find Error") + 1;
    let result = eval_text(
        &mut core,
        &format!(
            r#"
            (() => {{
              const prefix = "{prefix}";
              const [fn, err] = __thinpack.core.evalContext(
                prefix + 'return new Error("line1");\n}})',
                "/app/cjs-line1.js",
              );
              if (err !== null) throw err.thrown;
              const line1Stack = fn().stack;

              const [fn2, err2] = __thinpack.core.evalContext(
                prefix + '\nreturn new Error("line2");\n}})',
                "/app/cjs-line2.js",
              );
              if (err2 !== null) throw err2.thrown;
              const line2Stack = fn2().stack;

              const [fnCallSite, errCallSite] = __thinpack.core.evalContext(
                prefix + '{callsite_body}\n}})',
                "/app/cjs-callsite.js",
              );
              if (errCallSite !== null) throw errCallSite.thrown;
              const frames = fnCallSite();
              const frame = frames.find((entry) => entry.getFileName() === "/app/cjs-callsite.js");

              const [, syntaxErr] = __thinpack.core.evalContext(
                prefix + 'const x = ;\n}})',
                "/app/cjs-syntax.js",
              );

              return JSON.stringify({{
                line1HasCol12: line1Stack.includes("/app/cjs-line1.js:1:12)"),
                line1HasShifted: line1Stack.includes("/app/cjs-line1.js:1:73)"),
                line2HasCol12: line2Stack.includes("/app/cjs-line2.js:2:12)"),
                callSiteLine: frame.getLineNumber(),
                callSiteCol: frame.getColumnNumber(),
                syntaxStack: syntaxErr.thrown.stack,
              }});
            }})()
            "#
        ),
    );
    assert!(result.contains("\"line1HasCol12\":true"), "{result}");
    assert!(result.contains("\"line1HasShifted\":false"), "{result}");
    assert!(result.contains("\"line2HasCol12\":true"), "{result}");
    assert!(result.contains("\"callSiteLine\":1"), "{result}");
    assert!(
        result.contains(&format!("\"callSiteCol\":{expected_callsite_col}")),
        "expected unshifted callsite column {expected_callsite_col}: {result}"
    );
    assert!(
        result.contains("/app/cjs-syntax.js:1:11"),
        "expected unshifted line 1 syntax error column: {result}"
    );
}

#[test]
fn formats_non_error_throws_and_rich_errors_like_node() {
    let mut core = test_core(Extension::new("error-formatting"));

    for (source, expected) in [
        ("throw 'oops'", "oops"),
        ("throw 42", "42"),
        ("throw { a: 1, b: 'hi' }", "{ a: 1, b: 'hi' }"),
        ("throw null", "null"),
        ("throw undefined", "undefined"),
        ("throw 123n", "123"),
        ("throw Symbol('s')", "Symbol(s)"),
    ] {
        let error = core.evaluate(source).unwrap_err();
        let exception = error.exception().expect("thrown exception");
        assert_eq!(exception.name, "", "source={source}");
        assert_eq!(exception.to_string(), expected, "source={source}");
    }

    let _ = core
        .evaluate("const e = new Error('fail'); e.code = 'E_CUSTOM'; e.extra = { x: 1 }; throw e")
        .unwrap_err();
    let custom_text = core
        .take_formatted_exception()
        .expect("formatted custom err");
    assert!(custom_text.starts_with("Error: fail\n"), "{custom_text}");
    assert!(
        !custom_text.starts_with("Error [E_CUSTOM]:"),
        "plain user code must render in properties block, not header: {custom_text}"
    );
    assert!(custom_text.contains("code: 'E_CUSTOM'"), "{custom_text}");
    assert!(custom_text.contains("extra: { x: 1 }"), "{custom_text}");

    let _ = core
        .evaluate("throw new Error('outer', { cause: new Error('inner') })")
        .unwrap_err();
    let cause_text = core
        .take_formatted_exception()
        .expect("formatted cause err");
    assert!(cause_text.contains("Error: outer"), "{cause_text}");
    assert!(cause_text.contains("[cause]: Error: inner"), "{cause_text}");

    let _ = core
        .evaluate("throw new AggregateError([new Error('a'), new TypeError('b')], 'many')")
        .unwrap_err();
    let agg_text = core.take_formatted_exception().expect("formatted agg err");
    assert!(agg_text.contains("AggregateError: many"), "{agg_text}");
    assert!(agg_text.contains("[errors]: ["), "{agg_text}");
    assert!(agg_text.contains("Error: a"), "{agg_text}");
    assert!(agg_text.contains("TypeError: b"), "{agg_text}");
}

#[test]
fn js_module_host_invokes_global_helpers_and_reports_errors() {
    let runtime = rquickjs::Runtime::new().expect("runtime");
    let context = rquickjs::Context::full(&runtime).expect("context");
    context.with(|ctx| {
        ctx.eval::<(), _>(
            r#"
            globalThis.__ok = (a, b) => `${a}:${b}`;
            globalThis.__notFn = 42;
            globalThis.__nonString = () => 123;
            globalThis.__throws = () => {
              const err = new RangeError("bad arg");
              err.code = "ERR_BAD";
              throw err;
            };
            "#,
        )
        .expect("setup globals");

        let host = crate::JsModuleHost::new(&ctx);
        assert_eq!(
            host.call_global("__ok", &["hello", "world"]).expect("ok"),
            "hello:world"
        );

        let missing = host.call_global("__missing", &[]).unwrap_err();
        assert_eq!(missing.name, "TypeError");
        assert!(missing.message.contains("not defined"), "{missing}");

        let not_fn = host.call_global("__notFn", &[]).unwrap_err();
        assert_eq!(not_fn.name, "TypeError");
        assert!(not_fn.message.contains("not a function"), "{not_fn}");

        let non_str = host.call_global("__nonString", &[]).unwrap_err();
        assert_eq!(non_str.name, "TypeError");
        assert!(
            non_str.message.contains("must return a string"),
            "{non_str}"
        );

        let thrown = host.call_global("__throws", &[]).unwrap_err();
        assert_eq!(thrown.name, "RangeError");
        assert_eq!(thrown.message, "bad arg");
        assert_eq!(thrown.code.as_deref(), Some("ERR_BAD"));
    });
}

#[test]
fn review_regressions_prepare_stack_trace_ab_ctor_regexp_snapshot_and_frozen_import_meta() {
    let mut core = test_core(Extension::new("review-regressions"));
    core.evaluate(
        r#"
        // 1. Lazy Error.prepareStackTrace survives non-function assignment before function assignment.
        Error.prepareStackTrace = undefined;
        Error.prepareStackTrace = null;
        let sawPatchedMethods = false;
        Error.prepareStackTrace = (_err, callsites) => {
          const site = callsites[0];
          sawPatchedMethods =
            typeof site.getEvalOrigin === "function" &&
            typeof site.isEval === "function" &&
            typeof site.getThis === "function";
          return callsites;
        };
        const _sites = new Error("probe").stack;
        if (!sawPatchedMethods) throw new Error("CallSite prototype was not patched");

        // 2. ArrayBuffer constructor evaluates length & maxByteLength strictly once on 0-length.
        let lenReads = 0;
        let maxReads = 0;
        const lenObj = { valueOf() { lenReads += 1; return lenReads === 1 ? 0 : 1024; } };
        const optsObj = { get maxByteLength() { maxReads += 1; return maxReads === 1 ? 0 : 1024; } };
        const rab0 = new ArrayBuffer(lenObj, optsObj);
        if (lenReads !== 1 || maxReads !== 1) {
          throw new Error(`double arg eval: len=${lenReads}, max=${maxReads}`);
        }
        if (!rab0.resizable || rab0.byteLength !== 0 || rab0.maxByteLength !== 0) {
          throw new Error("0-length resizable ArrayBuffer lost resizable flag");
        }
        let fixedReads = 0;
        const fixedObj = { valueOf() { fixedReads += 1; return fixedReads === 1 ? 0 : 2048; } };
        const ab0 = new ArrayBuffer(fixedObj);
        if (fixedReads !== 1 || ab0.resizable || ab0.byteLength !== 0) {
          throw new Error(`fixed 0-length AB mismatch: reads=${fixedReads}`);
        }

        // 3. Mutating RegExp.prototype.exec result cannot corrupt legacy RegExp statics.
        const match = /(\w+)-(\d+)/.exec("pre-abc-123-post");
        match.shift();
        match[0] = "mutated";
        match.length = 0;
        match.input = "wrong";
        match.index = 999;
        if (
          RegExp.lastMatch !== "abc-123" ||
          RegExp.$1 !== "abc" ||
          RegExp.$2 !== "123" ||
          RegExp.lastParen !== "123" ||
          RegExp.input !== "pre-abc-123-post" ||
          RegExp.leftContext !== "pre-" ||
          RegExp.rightContext !== "-post"
        ) {
          throw new Error("RegExp legacy statics mutated via exec result array");
        }
        "#,
    )
    .expect("bootstrap regressions");

    // 4. Frozen import.meta throws TypeError on assignment to lazy import.meta.resolve.
    core.register_module(
        "file:///app/frozen_meta.mjs",
        r#"
        Object.freeze(import.meta);
        if (typeof import.meta.resolve !== "function") {
          throw new Error("reading resolve on frozen import.meta failed");
        }
        let threwTypeError = false;
        try {
          import.meta.resolve = 1;
        } catch (error) {
          threwTypeError = error instanceof TypeError;
        }
        if (!threwTypeError) {
          throw new Error("assigning import.meta.resolve on frozen import.meta did not throw TypeError");
        }
        "#,
    )
    .expect("register frozen import.meta module");
    core.evaluate_module("file:///app/frozen_meta.mjs")
        .expect("evaluate frozen import.meta module");
}

#[test]
fn load_native_addon_throws_clear_error_without_napi_extension() {
    let mut core = test_core(Extension::new("no-napi"));
    let message = eval_text(
        &mut core,
        r#"
        (() => {
          try {
            __thinpack.core.loadNativeAddon("/app/native.node", new Uint8Array([1, 2, 3]));
            return "unexpected-success";
          } catch (error) {
            return String(error.message);
          }
        })()
        "#,
    );
    assert!(
        message.contains("/app/native.node"),
        "missing filename: {message}"
    );
    assert!(
        message.contains(
            "native addons (.node) require the `napi` capability; re-pack with --with napi"
        ),
        "unexpected error message: {message}"
    );
}

#[cfg(feature = "napi")]
#[test]
fn load_native_addon_uses_napi_bridge_only_after_napi_extension_is_registered() {
    let mut core = test_core(crate::napi_extension());
    let message = eval_text(
        &mut core,
        r#"
        (() => {
          if ("op_thinpack_napi_install" in __thinpack.ops) {
            return "install-op-leaked";
          }
          try {
            __thinpack.core.loadNativeAddon("/app/bad.node", new Uint8Array([0, 1, 2, 3]));
            return "unexpected-success";
          } catch (error) {
            return String(error.message);
          }
        })()
        "#,
    );
    assert!(
        message.contains("/app/bad.node"),
        "missing filename: {message}"
    );
    assert!(
        !message.contains("require the `napi` capability"),
        "expected napi loader to run instead of capability error: {message}"
    );
}
