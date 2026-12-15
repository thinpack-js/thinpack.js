use thinpack_engine::{
    CoreError, EngineBackend, Extension, ModuleId, ModuleStatus, OpDecl, OpValue,
};

use crate::support::{
    self, check_exception, ensure, eval, eval_text, new_core, register_extension, run_idle_ok,
};

#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end contract case combining module registration, import, caching and rejection assertions"
)]
pub(crate) async fn check_registration_and_evaluation<B: EngineBackend>(
    backend: B,
) -> Result<(), String> {
    let mut core = new_core(backend)?;
    let dep_source = r#"
    globalThis.moduleCounterEvals = (globalThis.moduleCounterEvals || 0) + 1;
    globalThis.moduleOrder = globalThis.moduleOrder || [];
    globalThis.moduleOrder.push("dep");
    export let count = globalThis.moduleCounterEvals;
    export function increment() {
      return count + 1;
    }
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

    let dep = core
        .register_module("mod/dep.js", dep_source)
        .map_err(|error| format!("dependency registration failed: {error}"))?;
    let first = core
        .register_module("mod/first.js", first_source)
        .map_err(|error| format!("first registration failed: {error}"))?;
    let second = core
        .register_module("mod/second.js", second_source)
        .map_err(|error| format!("second registration failed: {error}"))?;
    ensure!(
        dep != first && first != second && dep != second,
        "distinct modules must receive distinct ids"
    );
    ensure!(
        dep == ModuleId(0) && first == ModuleId(1) && second == ModuleId(2),
        "module ids must be assigned in registration order"
    );
    ensure!(
        core.register_module("mod/dep.js", dep_source)
            .map_err(|error| format!("idempotent registration failed: {error}"))?
            == dep,
        "identical module registration must be idempotent"
    );
    match core.register_module("mod/dep.js", "export const count = 999;") {
        Err(CoreError::ConflictingModuleSource(specifier)) => ensure!(
            specifier == "mod/dep.js",
            "conflicting registration reported specifier `{specifier}`"
        ),
        Err(other) => return Err(format!("unexpected conflicting module error: {other}")),
        Ok(id) => {
            return Err(format!(
                "conflicting module registration must fail, got {id:?}"
            ));
        }
    }
    match core.evaluate_module("mod/missing.js") {
        Err(CoreError::UnknownModuleSpecifier(specifier)) => ensure!(
            specifier == "mod/missing.js",
            "unknown specifier reported `{specifier}`"
        ),
        Err(other) => return Err(format!("unexpected unknown specifier error: {other}")),
        Ok(id) => {
            return Err(format!(
                "evaluating an unregistered specifier must fail, got {id:?}"
            ));
        }
    }
    match core.module_status(ModuleId(999)) {
        Err(CoreError::UnknownModule(id)) => {
            ensure!(id == ModuleId(999), "unknown module id reported {id:?}");
        }
        Err(other) => return Err(format!("unexpected unknown module error: {other}")),
        Ok(status) => {
            return Err(format!(
                "querying an unregistered module must fail, got {status:?}"
            ));
        }
    }

    ensure!(
        core.evaluate_module("mod/first.js")
            .map_err(|error| format!("first evaluation failed: {error}"))?
            == first,
        "evaluation must return the registered module id"
    );
    ensure!(
        core.evaluate_module("mod/second.js")
            .map_err(|error| format!("second evaluation failed: {error}"))?
            == second,
        "evaluation must return the registered module id"
    );
    run_idle_ok(&mut core).await?;
    ensure!(
        core.module_status(first)
            .map_err(|error| format!("first status failed: {error}"))?
            == ModuleStatus::Evaluated,
        "first module must report Evaluated"
    );
    ensure!(
        core.module_status(second)
            .map_err(|error| format!("second status failed: {error}"))?
            == ModuleStatus::Evaluated,
        "second module must report Evaluated"
    );
    let dep = core
        .evaluate_module("mod/dep.js")
        .map_err(|error| format!("dependency evaluation failed: {error}"))?;
    run_idle_ok(&mut core).await?;
    ensure!(
        core.module_status(dep)
            .map_err(|error| format!("dependency status after evaluation failed: {error}"))?
            == ModuleStatus::Evaluated,
        "dependency must be Evaluated after explicit evaluation"
    );
    let first_again = core
        .evaluate_module("mod/first.js")
        .map_err(|error| format!("repeated first evaluation failed: {error}"))?;
    ensure!(
        first_again == first,
        "repeated evaluation must return the cached id"
    );
    ensure!(
        core.register_module("mod/dep.js", dep_source)
            .map_err(|error| format!("idempotent registration failed: {error}"))?
            == dep,
        "conflicting registration must not replace the original source"
    );
    run_idle_ok(&mut core).await?;

    ensure!(
        eval_text(&mut core, "String(globalThis.moduleCounterEvals)")? == "1",
        "module side effects must execute exactly once"
    );
    ensure!(
        eval_text(&mut core, "globalThis.moduleOrder.join(',')")? == "dep,first,second",
        "relative imports must evaluate dependencies once in import order"
    );
    ensure!(
        eval_text(&mut core, "globalThis.firstResult")? == "1:2",
        "relative ESM import must observe the shared dependency binding"
    );
    ensure!(
        eval(&mut core, "globalThis.secondResult")? == OpValue::Number(1.0),
        "second importer must observe the cached dependency binding"
    );
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end contract case combining top-level await, timers and module rejection assertions"
)]
pub(crate) async fn check_lifecycle<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("modules")
            .op(OpDecl::async_op("delayed_value", support::delayed_value))
            .op(OpDecl::lazy_async("lazy_ready", support::lazy_ready))
            .op(OpDecl::async_op("failing_async", support::failing_async)),
    )?;

    core.register_module("tla/dep.js", "export const suffix = '!';")
        .map_err(|error| format!("tla dependency registration failed: {error}"))?;
    let main = core
        .register_module(
            "tla/main.js",
            r#"
            import { suffix } from "./dep.js";
            globalThis.tlaDone = false;
            const timerPart = await new Promise((resolve) => {
              setTimeout(() => resolve("+timer"), 2);
            });
            const value = await __thinpack.ops.delayed_value();
            const flag = await __thinpack.ops.lazy_ready();
            globalThis.tlaValue = `${value}${suffix}${timerPart}|${flag}`;
            globalThis.tlaDone = true;
            export const finalValue = globalThis.tlaValue;
            "#,
        )
        .map_err(|error| format!("tla module registration failed: {error}"))?;
    let sync_reject = core
        .register_module("tla/reject_sync.js", "throw new TypeError('module boom');")
        .map_err(|error| format!("sync reject module registration failed: {error}"))?;
    let tla_reject = core
        .register_module(
            "tla/reject_tla.js",
            r"
            const value = await __thinpack.ops.failing_async();
            globalThis.tlaUnreachable = value;
            ",
        )
        .map_err(|error| format!("tla reject module registration failed: {error}"))?;
    let syntax_reject = core
        .register_module("tla/reject_syntax.js", "export const = ;")
        .map_err(|error| format!("syntax reject module registration failed: {error}"))?;

    ensure!(
        core.evaluate_module("tla/main.js")
            .map_err(|error| format!("tla evaluation start failed: {error}"))?
            == main,
        "evaluation must return the registered module id"
    );
    ensure!(
        core.module_status(main)
            .map_err(|error| format!("tla pending status failed: {error}"))?
            == ModuleStatus::Pending,
        "a module awaiting an async op must remain Pending"
    );
    ensure!(
        eval(&mut core, "globalThis.tlaDone")? == OpValue::Bool(false),
        "top-level await must suspend the module"
    );
    core.evaluate_module("tla/reject_sync.js")
        .map_err(|error| format!("sync reject evaluation failed: {error}"))?;
    ensure!(
        core.evaluate_module("tla/reject_tla.js")
            .map_err(|error| format!("tla reject evaluation failed: {error}"))?
            == tla_reject,
        "evaluation must return the registered module id"
    );
    ensure!(
        core.module_status(tla_reject)
            .map_err(|error| format!("tla reject pending status failed: {error}"))?
            == ModuleStatus::Pending,
        "a module awaiting a failing async op must start Pending"
    );
    core.evaluate_module("tla/reject_syntax.js")
        .map_err(|error| format!("syntax reject evaluation failed: {error}"))?;

    run_idle_ok(&mut core).await?;
    ensure!(
        core.module_status(main)
            .map_err(|error| format!("tla evaluated status failed: {error}"))?
            == ModuleStatus::Evaluated,
        "module awaiting async ops and a timer must evaluate after the loop drains"
    );
    ensure!(
        eval(&mut core, "globalThis.tlaDone")? == OpValue::Bool(true),
        "top-level await module must resume"
    );
    ensure!(
        eval_text(&mut core, "globalThis.tlaValue")? == "done!+timer|true",
        "top-level await module must observe settled op and timer values"
    );

    match core
        .module_status(sync_reject)
        .map_err(|error| format!("sync reject status failed: {error}"))?
    {
        ModuleStatus::Rejected(exception) => {
            check_exception(Some(&exception), "TypeError", "module boom")?;
        }
        other => {
            return Err(format!(
                "synchronously throwing module must be Rejected, got {other:?}"
            ));
        }
    }
    match core
        .module_status(tla_reject)
        .map_err(|error| format!("tla reject status failed: {error}"))?
    {
        ModuleStatus::Rejected(exception) => {
            check_exception(Some(&exception), "RangeError", "async boom")?;
        }
        other => {
            return Err(format!(
                "top-level await rejection must be Rejected, got {other:?}"
            ));
        }
    }
    ensure!(
        eval(&mut core, "typeof globalThis.tlaUnreachable")?
            == OpValue::Text("undefined".to_owned()),
        "code after a rejected top-level await must not execute"
    );
    match core
        .module_status(syntax_reject)
        .map_err(|error| format!("syntax reject status failed: {error}"))?
    {
        ModuleStatus::Rejected(exception) => {
            support::check_exception_name(Some(&exception), "SyntaxError")?;
        }
        other => {
            return Err(format!(
                "syntax error module must be Rejected, got {other:?}"
            ));
        }
    }
    ensure!(
        core.unhandled_rejections()
            .map_err(|error| format!("unhandled rejection snapshot failed: {error}"))?
            .is_empty(),
        "rejected module evaluations must not leak as unhandled rejections"
    );
    Ok(())
}
