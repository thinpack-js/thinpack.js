use std::cell::RefCell;
use std::rc::Rc;

use thinpack_engine::{
    CoreError, EngineBackend, Extension, ModuleError, ModuleHost, ModuleId, ModuleLoader,
    ModuleSource, ModuleStatus, OpDecl, OpValue, ResolvedModule,
};

use crate::support::{
    CaseResult, Engine, check_rejected, delayed_value, ensure, ensure_eq, failing_async, lazy_ready,
};

pub(crate) async fn modules_registration_and_evaluation<B: EngineBackend>(
    backend: B,
) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    let dep_source = r#"
    globalThis.moduleCounterEvals = (globalThis.moduleCounterEvals || 0) + 1;
    globalThis.moduleOrder = globalThis.moduleOrder || []; globalThis.moduleOrder.push("dep");
    export let count = globalThis.moduleCounterEvals;
    export function increment() { return count + 1; }
    "#;
    let first_source = r#"
    import { count, increment } from "./dep.js";
    globalThis.moduleOrder.push("first");
    globalThis.firstResult = `${count}:${increment()}`;
    export const value = globalThis.firstResult;
    "#;
    let second_source = r#"
    import { count } from "./dep.js";
    globalThis.moduleOrder.push("second");
    globalThis.secondResult = count;
    export const value = globalThis.secondResult;
    "#;

    let dep = engine.register_module("mod/dep.js", dep_source)?;
    let first = engine.register_module("mod/first.js", first_source)?;
    let second = engine.register_module("mod/second.js", second_source)?;
    let distinct = dep != first && first != second && dep != second;
    ensure!(distinct, "distinct module ids");
    let ids = (dep, first, second);
    let expected = (ModuleId(0), ModuleId(1), ModuleId(2));
    ensure_eq!(ids, expected, "registration id order");
    let again = engine.register_module("mod/dep.js", dep_source)?;
    ensure_eq!(again, dep, "idempotent registration");
    let conflict = engine
        .core
        .register_module("mod/dep.js", "export const count = 999;");
    match conflict {
        Err(CoreError::ConflictingModuleSource(s)) => ensure_eq!(s, "mod/dep.js", "specifier"),
        other => return Err(format!("conflict must fail, got {other:?}")),
    }
    let missing = engine.core.evaluate_module("mod/missing.js");
    match missing {
        Err(CoreError::UnknownModuleSpecifier(s)) => ensure_eq!(s, "mod/missing.js", "spec"),
        other => return Err(format!("missing module must fail, got {other:?}")),
    }
    match engine.core.module_status(ModuleId(999)) {
        Err(CoreError::UnknownModule(ModuleId(999))) => {}
        other => return Err(format!("unknown module id must fail, got {other:?}")),
    }

    engine.evaluate_module_is("mod/first.js", first)?;
    engine.evaluate_module_is("mod/second.js", second)?;
    engine.idle().await?;
    engine.module_is(first, &ModuleStatus::Evaluated)?;
    engine.module_is(second, &ModuleStatus::Evaluated)?;
    let dep = engine.evaluate_module("mod/dep.js")?;
    engine.idle().await?;
    engine.module_is(dep, &ModuleStatus::Evaluated)?;
    engine.evaluate_module_is("mod/first.js", first)?;
    let again = engine.register_module("mod/dep.js", dep_source)?;
    ensure_eq!(again, dep, "conflict preserves source");
    engine.idle().await?;
    engine.text_is(
        r#"[String(globalThis.moduleCounterEvals), globalThis.moduleOrder.join(","), typeof globalThis.firstResult, globalThis.firstResult, typeof globalThis.secondResult, String(globalThis.secondResult)].join("|")"#,
        "1|dep,first,second|string|1:2|number|1",
    )?;
    Ok(())
}

#[derive(Default)]
struct HostLoaderState {
    resolved: RefCell<Vec<String>>,
    loaded: RefCell<Vec<String>>,
}

struct HostLoader {
    state: Rc<HostLoaderState>,
}

impl HostLoader {
    fn resolve_test_specifier(specifier: &str, referrer: &str) -> String {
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

impl ModuleLoader for HostLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        host: &dyn ModuleHost,
    ) -> Result<ResolvedModule, ModuleError> {
        let resolved = Self::resolve_test_specifier(specifier, referrer);
        let canonical =
            host.call_global("__thinpack_test_resolve_hook__", &[&resolved, referrer])?;
        self.state.resolved.borrow_mut().push(canonical.clone());
        match canonical.as_str() {
            "host/resolve-fail.js" => {
                Err(ModuleError::new("RangeError", "resolve boom").with_code("ERR_RESOLVE_BOOM"))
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

    fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, ModuleError> {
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
                r#"
                import { increment } from "./counter.js";
                export const label = `alias-${increment()}`;
                "#,
            )),
            "host/dynamic.js" => Ok(ModuleSource::javascript(
                r#"
                import { value, increment } from "./counter.js";
                export const dynamicValue = `${value}:${increment()}`;
                "#,
            )),
            "host/data.json" => Ok(ModuleSource::json(
                r#"{"name":"host-data","items":[1,2,3]}"#,
            )),
            "host/bad.json" => Ok(ModuleSource::json("{ invalid")),
            "host/load-fail.js" => {
                Err(ModuleError::new("TypeError", "load boom").with_code("ERR_LOAD_BOOM"))
            }
            other => Err(ModuleError::generic(format!(
                "unknown host module `{other}`"
            ))),
        }
    }
}

fn check_module_rejected<B: EngineBackend>(
    engine: &mut Engine<B>,
    id: ModuleId,
    name: &str,
    message: &str,
    code: &str,
) -> CaseResult {
    match engine.module_status(id)? {
        ModuleStatus::Rejected(exception) => {
            ensure_eq!(exception.name.as_str(), name, "module rejection name");
            ensure_eq!(
                exception.message.as_str(),
                message,
                "module rejection message"
            );
            ensure_eq!(
                exception.code.as_deref(),
                Some(code),
                "module rejection code"
            );
            Ok(())
        }
        other => Err(format!("expected Rejected, got {other:?}")),
    }
}

pub(crate) async fn modules_host_loader<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.exec(
        r#"
        globalThis.hostResolveHookCalls = 0;
        globalThis.__thinpack_test_resolve_hook__ = (specifier, referrer) => {
          globalThis.hostResolveHookCalls += 1;
          if (specifier === "virtual:alias") return "host/alias.js";
          return specifier;
        };
        0
        "#,
    )?;
    let state = Rc::new(HostLoaderState::default());
    engine.set_module_loader(Rc::new(HostLoader {
        state: Rc::clone(&state),
    }))?;
    let registered = engine.register_module(
        "host/registered.js",
        r#"export const registered = "registered";"#,
    )?;

    let main = engine.evaluate_host_module("host/main.js")?;
    let again = engine.evaluate_host_module("host/main.js")?;
    ensure_eq!(again, main, "cached host module id");
    engine.idle().await?;
    engine.module_is(main, &ModuleStatus::Evaluated)?;
    ensure_eq!(
        engine.evaluate_host_module("host/main.js")?,
        main,
        "repeated host evaluation id"
    );
    engine.idle().await?;
    engine.module_is(main, &ModuleStatus::Evaluated)?;
    engine.text_is(
        "globalThis.hostMainResult",
        "3|2|host-data|3|alias-1|preloaded|registered|2:3|TypeError:load boom:ERR_LOAD_BOOM",
    )?;
    engine.text_is("String(globalThis.hostCounterEvals)", "1")?;
    engine.text_is("String(globalThis.hostMainEvals)", "1")?;
    engine.text_is("String(globalThis.hostPreloadedEvals)", "1")?;
    engine.eval_is("globalThis.hostResolveHookCalls > 0", &OpValue::Bool(true))?;
    ensure!(
        !state
            .resolved
            .borrow()
            .iter()
            .any(|specifier| specifier == "host/registered.js"),
        "registered module must bypass host resolve"
    );
    ensure!(
        !state
            .loaded
            .borrow()
            .iter()
            .any(|specifier| specifier == "host/registered.js"),
        "registered module must bypass host load"
    );
    ensure!(
        !state
            .loaded
            .borrow()
            .iter()
            .any(|specifier| specifier == "host/preloaded.js"),
        "preloaded source must bypass host load"
    );
    ensure!(
        state
            .loaded
            .borrow()
            .iter()
            .any(|specifier| specifier == "host/main.js"),
        "host load path must run"
    );
    let _ = registered;

    check_host_loader_rejections(&mut engine).await?;
    engine.rejections_empty()?;
    Ok(())
}

async fn check_host_loader_rejections<B: EngineBackend>(engine: &mut Engine<B>) -> CaseResult {
    let resolve_fail = engine.evaluate_host_module("host/resolve-fail.js")?;
    let load_fail = engine.evaluate_host_module("host/load-fail.js")?;
    let bad_json = engine.evaluate_host_module("host/bad.json")?;
    ensure_eq!(
        engine.evaluate_host_module("host/bad.json")?,
        bad_json,
        "rejected host module id caching"
    );
    engine.idle().await?;
    check_module_rejected(
        engine,
        resolve_fail,
        "RangeError",
        "resolve boom",
        "ERR_RESOLVE_BOOM",
    )?;
    check_module_rejected(engine, load_fail, "TypeError", "load boom", "ERR_LOAD_BOOM")?;
    check_rejected(engine, bad_json, "SyntaxError", None)
}

pub(crate) async fn modules_top_level_await_and_rejection<B: EngineBackend>(
    backend: B,
) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(
        Extension::new("modules")
            .op(OpDecl::async_op("delayed_value", delayed_value))
            .op(OpDecl::lazy_async("lazy_ready", lazy_ready))
            .op(OpDecl::async_op("failing_async", failing_async)),
    )?;

    engine.register_module("tla/dep.js", "export const suffix = '!';")?;
    let main = engine.register_module(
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
    )?;
    let sync_reject =
        engine.register_module("tla/reject_sync.js", "throw new TypeError('module boom');")?;
    let tla_reject = engine.register_module(
        "tla/reject_tla.js",
        "const value = await __thinpack.ops.failing_async();\nglobalThis.tlaUnreachable = value;",
    )?;
    let syntax_reject = engine.register_module("tla/reject_syntax.js", "export const = ;")?;

    engine.evaluate_module_is("tla/main.js", main)?;
    engine.module_is(main, &ModuleStatus::Pending)?;
    engine.eval_is("globalThis.tlaDone", &OpValue::Bool(false))?;
    engine.evaluate_module("tla/reject_sync.js")?;
    engine.evaluate_module_is("tla/reject_tla.js", tla_reject)?;
    engine.module_is(tla_reject, &ModuleStatus::Pending)?;
    engine.evaluate_module("tla/reject_syntax.js")?;

    engine.idle().await?;
    engine.module_is(main, &ModuleStatus::Evaluated)?;
    engine.eval_is("globalThis.tlaDone", &OpValue::Bool(true))?;
    engine.text_is("globalThis.tlaValue", "done!+timer|true")?;
    check_rejected(&mut engine, sync_reject, "TypeError", Some("module boom"))?;
    check_rejected(&mut engine, tla_reject, "RangeError", Some("async boom"))?;
    engine.text_is("typeof globalThis.tlaUnreachable", "undefined")?;
    check_rejected(&mut engine, syntax_reject, "SyntaxError", None)?;
    engine.rejections_empty()?;
    Ok(())
}
