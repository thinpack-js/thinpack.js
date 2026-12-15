use thinpack_engine::{
    CoreError, EngineBackend, Extension, ModuleId, ModuleStatus, OpDecl, OpValue,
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
