use thinpack_engine::{
    CoreError, EngineBackend, Extension, OpDecl, OpId, OpMode, OpOutcome, OpState, OpValue,
    ResourceId,
};

use crate::support::{
    self, ensure, eval, eval_text, host_invoke, new_core, probe_eager, probe_lazy, ready_value,
    register_extension, run_idle_ok, sync_add,
};

#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end contract case combining installation, namespace, duplicate and id assertions"
)]
pub(crate) async fn check_installation<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("base").op(OpDecl::sync("add", sync_add)),
    )?;

    ensure!(
        core.op_id("add") == Some(OpId(0)),
        "first registered op must receive OpId(0), got {:?}",
        core.op_id("add")
    );
    let declaration = core
        .op_decl(OpId(0))
        .ok_or_else(|| "missing op declaration for OpId(0)".to_owned())?;
    ensure!(
        declaration.name() == "add",
        "unexpected op declaration name `{}`",
        declaration.name()
    );
    ensure!(
        declaration.mode() == OpMode::Sync,
        "unexpected op mode {:?}",
        declaration.mode()
    );
    ensure!(
        core.op_id("missing").is_none(),
        "unknown op name must not resolve"
    );
    ensure!(
        core.op_decl(OpId(1)).is_none(),
        "unknown op id must not resolve"
    );

    let summary = eval_text(
        &mut core,
        r#"
        (() => {
          const descriptor = Object.getOwnPropertyDescriptor(globalThis, "__thinpack");
          return [
            typeof globalThis.__thinpack,
            typeof globalThis.__thinpack.ops,
            typeof globalThis.__thinpack.ops.add,
            descriptor !== undefined && descriptor.enumerable === false,
            Object.keys(globalThis).includes("__thinpack") ? "visible" : "hidden",
            typeof globalThis.Deno,
            __thinpack.ops.add(2, 5) === 7,
          ].join("|");
        })()
        "#,
    )?;
    ensure!(
        summary == "object|object|function|true|hidden|undefined|true",
        "unexpected hidden namespace summary `{summary}`"
    );

    let duplicate =
        core.register_extension(Extension::new("duplicate").op(OpDecl::sync("add", sync_add)));
    match duplicate {
        Err(CoreError::DuplicateOp(name)) => {
            ensure!(name == "add", "unexpected duplicate op name `{name}`");
        }
        Err(other) => return Err(format!("unexpected duplicate op error: {other}")),
        Ok(()) => return Err("duplicate op registration must fail".to_owned()),
    }
    ensure!(
        core.op_id("add") == Some(OpId(0)),
        "duplicate registration must leave the original op intact"
    );
    ensure!(
        core.op_decl(OpId(1)).is_none(),
        "failed duplicate registration must not consume an op id"
    );

    let duplicate_batch = Extension::new("duplicate-batch")
        .op(OpDecl::sync("temp", sync_add))
        .op(OpDecl::sync("temp", sync_add));
    match core.register_extension(duplicate_batch) {
        Err(CoreError::DuplicateOp(name)) => ensure!(
            name == "temp",
            "unexpected duplicate batch op name `{name}`"
        ),
        Err(other) => return Err(format!("unexpected duplicate batch error: {other}")),
        Ok(()) => return Err("duplicate op name within one extension must fail".to_owned()),
    }
    ensure!(
        core.op_id("temp").is_none(),
        "failed duplicate batch must not register any op"
    );
    ensure!(
        eval_text(&mut core, "typeof __thinpack.ops.temp")? == "undefined",
        "failed duplicate batch must not expose any op"
    );
    register_extension(&mut core, Extension::new("empty"))?;
    register_extension(
        &mut core,
        Extension::new("after").op(OpDecl::sync("after_add", sync_add)),
    )?;
    ensure!(
        core.op_id("after_add") == Some(OpId(1)),
        "failed duplicate batch must not consume op ids, got {:?}",
        core.op_id("after_add")
    );
    ensure!(
        eval(&mut core, "__thinpack.ops.add(2, 5)")? == OpValue::Number(7.0),
        "previously installed op must remain callable"
    );
    let turn = core
        .turn()
        .await
        .map_err(|error| format!("idle turn failed: {error}"))?;
    ensure!(
        turn == thinpack_engine::Turn::Idle,
        "unexpected turn {turn:?}"
    );
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end contract case combining JS dispatch, host invoke and promise settlement assertions"
)]
pub(crate) async fn check_dispatch<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
        Extension::new("dispatch")
            .op(OpDecl::sync("sync_add", sync_add))
            .op(OpDecl::async_op("ready_value", ready_value))
            .op(OpDecl::async_op("delayed_add", support::delayed_add))
            .op(OpDecl::async_op("probe_eager", probe_eager))
            .op(OpDecl::lazy_async("probe_lazy", probe_lazy))
            .op(OpDecl::lazy_async("lazy_ready", support::lazy_ready)),
    )?;
    let probe = support::install_probe();

    let result = eval_text(
        &mut core,
        r#"
        globalThis.dispatchEvents = {};
        const syncResult = __thinpack.ops.sync_add(2, 5);
        const readyPromise = __thinpack.ops.ready_value();
        const delayedPromise = __thinpack.ops.delayed_add(1, 2);
        const eagerProbe = __thinpack.ops.probe_eager();
        const lazyProbe = __thinpack.ops.probe_lazy();
        globalThis.dispatchKinds = [
          syncResult === 7,
          readyPromise instanceof Promise,
          delayedPromise instanceof Promise,
          eagerProbe instanceof Promise,
          lazyProbe instanceof Promise,
        ].join("|");
        readyPromise.then((value) => { dispatchEvents.ready = value; });
        delayedPromise.then((value) => { dispatchEvents.delayed = value; });
        eagerProbe.then((value) => { dispatchEvents.eager = value; });
        lazyProbe.then((value) => { dispatchEvents.lazy = value; });
        globalThis.beforeLoop = Object.keys(dispatchEvents).length;
        "started";
        "#,
    )?;
    ensure!(
        result == "started",
        "unexpected dispatch script result `{result}`"
    );
    ensure!(
        eval_text(&mut core, "globalThis.dispatchKinds")? == "true|true|true|true|true",
        "sync/async/lazy dispatch must return direct values and real promises"
    );
    ensure!(
        eval(&mut core, "globalThis.beforeLoop")? == OpValue::Number(0.0),
        "promises must not settle before the event loop turns"
    );
    ensure!(
        probe.polls() == 1,
        "eager async op must be polled once on invocation and lazy op not at all; got {} polls",
        probe.polls()
    );

    let sync_id = core.op_id("sync_add").ok_or("sync_add registered")?;
    ensure!(
        host_invoke(
            &mut core,
            sync_id,
            vec![OpValue::Number(1.0), OpValue::Number(2.0)]
        )? == OpOutcome::Value(OpValue::Number(3.0)),
        "host sync invocation must return a direct value"
    );
    let ready_id = core.op_id("ready_value").ok_or("ready_value registered")?;
    let ready_outcome = host_invoke(&mut core, ready_id, Vec::new())?;
    let OpOutcome::Promise(ready_promise) = ready_outcome else {
        return Err(format!(
            "host async invocation must return a promise, got {ready_outcome:?}"
        ));
    };
    let delayed_id = core.op_id("delayed_add").ok_or("delayed_add registered")?;
    let delayed_outcome = host_invoke(
        &mut core,
        delayed_id,
        vec![OpValue::Number(4.0), OpValue::Number(6.0)],
    )?;
    let OpOutcome::Promise(delayed_promise) = delayed_outcome else {
        return Err(format!(
            "host async invocation must return a promise, got {delayed_outcome:?}"
        ));
    };
    ensure!(
        core.take_promise_result(delayed_promise).is_none(),
        "pending host promise must not have a result"
    );
    let lazy_id = core.op_id("lazy_ready").ok_or("lazy_ready registered")?;
    let lazy_outcome = host_invoke(&mut core, lazy_id, Vec::new())?;
    let OpOutcome::Promise(lazy_promise) = lazy_outcome else {
        return Err(format!(
            "host lazy invocation must return a promise, got {lazy_outcome:?}"
        ));
    };
    ensure!(
        core.take_promise_result(lazy_promise).is_none(),
        "pending lazy host promise must not have a result"
    );
    match core.invoke(OpId(99), Vec::new()) {
        Err(CoreError::UnknownOp(id)) => ensure!(id == OpId(99), "unexpected unknown op id {id:?}"),
        Err(other) => return Err(format!("unexpected unknown op error: {other}")),
        Ok(outcome) => {
            return Err(format!(
                "unknown op id invocation must fail, got {outcome:?}"
            ));
        }
    }

    run_idle_ok(&mut core).await?;
    ensure!(
        probe.polls() == 2,
        "eager and lazy ops must each poll their future once; got {} polls",
        probe.polls()
    );
    let events = eval_text(
        &mut core,
        r#"
        Object.keys(dispatchEvents)
          .sort()
          .map((key) => `${key}:${dispatchEvents[key]}`)
          .join("|")
        "#,
    )?;
    ensure!(
        events == "delayed:3|eager:eager|lazy:lazy|ready:ready",
        "unexpected async/lazy settlement events `{events}`"
    );
    ensure!(
        core.take_promise_result(ready_promise) == Some(Ok(OpValue::Text("ready".to_owned()))),
        "host eager async promise result missing"
    );
    ensure!(
        core.take_promise_result(delayed_promise) == Some(Ok(OpValue::Number(10.0))),
        "host delayed async promise result missing"
    );
    ensure!(
        core.take_promise_result(lazy_promise) == Some(Ok(OpValue::Bool(true))),
        "host lazy async promise result missing"
    );
    ensure!(
        core.take_promise_result(delayed_promise).is_none(),
        "host promise results must be one-shot"
    );
    Ok(())
}

struct CounterResource {
    value: f64,
}

#[derive(Clone, Copy)]
struct CounterKey(ResourceId);

struct TokenResource {
    value: String,
}

#[derive(Clone, Copy)]
struct TokenKeys {
    async_token: ResourceId,
    lazy_token: ResourceId,
}

fn state_increment(state: &mut OpState, args: &[OpValue]) -> OpValue {
    let Some(CounterKey(counter_id)) = state.get::<CounterKey>().copied() else {
        return OpValue::Error(thinpack_engine::OpError::new("counter is not configured"));
    };
    let Some(counter) = state.get_resource_mut::<CounterResource>(counter_id) else {
        return OpValue::Error(thinpack_engine::OpError::new("counter resource is missing"));
    };
    let [OpValue::Number(delta)] = args else {
        return OpValue::Error(thinpack_engine::OpError::named(
            "TypeError",
            "increment expects one number",
        ));
    };
    counter.value += delta;
    OpValue::Number(counter.value)
}

fn state_take_counter(state: &mut OpState, _args: &[OpValue]) -> OpValue {
    let Some(CounterKey(counter_id)) = state.get::<CounterKey>().copied() else {
        return OpValue::Error(thinpack_engine::OpError::new("counter is not configured"));
    };
    state
        .take_resource::<CounterResource>(counter_id)
        .map_or_else(
            || OpValue::Error(thinpack_engine::OpError::new("counter resource is missing")),
            |counter| OpValue::Number(counter.value),
        )
}

fn state_async_token(state: &mut OpState, _args: Vec<OpValue>) -> thinpack_engine::OpFuture {
    let Some(keys) = state.get::<TokenKeys>().copied() else {
        return Box::pin(async {
            OpValue::Error(thinpack_engine::OpError::new("tokens are not configured"))
        });
    };
    let Some(token) = state.take_resource::<TokenResource>(keys.async_token) else {
        return Box::pin(async {
            OpValue::Error(thinpack_engine::OpError::new("async token is missing"))
        });
    };
    Box::pin(async move {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        OpValue::Text(format!("async:{}", token.value))
    })
}

fn state_lazy_token(state: &mut OpState, _args: Vec<OpValue>) -> thinpack_engine::OpFuture {
    let Some(keys) = state.get::<TokenKeys>().copied() else {
        return Box::pin(async {
            OpValue::Error(thinpack_engine::OpError::new("tokens are not configured"))
        });
    };
    let Some(token) = state.take_resource::<TokenResource>(keys.lazy_token) else {
        return Box::pin(async {
            OpValue::Error(thinpack_engine::OpError::new("lazy token is missing"))
        });
    };
    Box::pin(async move { OpValue::Text(format!("lazy:{}", token.value)) })
}

#[expect(
    clippy::too_many_lines,
    reason = "single end-to-end contract case combining state-aware sync/async/lazy ops and resource assertions"
)]
pub(crate) async fn check_state<B: EngineBackend>(backend: B) -> Result<(), String> {
    let mut core = new_core(backend)?;
    register_extension(
        &mut core,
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
    )?;

    let counter_id = core
        .op_state_mut()
        .insert_resource(CounterResource { value: 5.0 });
    core.op_state_mut().put(CounterKey(counter_id));
    let async_token = core.op_state_mut().insert_resource(TokenResource {
        value: "11".to_owned(),
    });
    let lazy_token = core.op_state_mut().insert_resource(TokenResource {
        value: "22".to_owned(),
    });
    core.op_state_mut().put(TokenKeys {
        async_token,
        lazy_token,
    });

    let result = eval_text(
        &mut core,
        r#"
        globalThis.stateChecks = [];
        globalThis.stateChecks.push(__thinpack.ops.increment(7) === 12);
        globalThis.stateTrace = [];
        const asyncToken = __thinpack.ops.async_token();
        const lazyToken = __thinpack.ops.lazy_token();
        Promise.all([asyncToken, lazyToken]).then((values) => {
          globalThis.stateTrace.push(values.join("|"));
        });
        "started";
        "#,
    )?;
    ensure!(
        result == "started",
        "unexpected state script result `{result}`"
    );
    ensure!(
        eval_text(&mut core, "globalThis.stateTrace.join('|')")?.is_empty(),
        "state-aware async promises must not settle before the loop turns"
    );
    ensure!(
        eval_text(&mut core, "globalThis.stateChecks.join('|')")? == "true",
        "state-aware sync op must see and mutate core-owned resources"
    );
    ensure!(
        core.op_state()
            .get_resource::<CounterResource>(counter_id)
            .is_some_and(|counter| (counter.value - 12.0).abs() < f64::EPSILON),
        "state-aware sync op must mutate the core-owned resource"
    );
    ensure!(
        !core.op_state().contains_resource(async_token),
        "async state op must move its resource before the future is polled"
    );
    ensure!(
        !core.op_state().contains_resource(lazy_token),
        "lazy state op must move its resource before the future is polled"
    );
    let increment_id = core.op_id("increment").ok_or("increment registered")?;
    ensure!(
        host_invoke(&mut core, increment_id, vec![OpValue::Number(1.0)])?
            == OpOutcome::Value(OpValue::Number(13.0)),
        "host invocation must share the core-owned op state"
    );
    ensure!(
        core.op_state()
            .get_resource::<CounterResource>(counter_id)
            .is_some_and(|counter| (counter.value - 13.0).abs() < f64::EPSILON),
        "host state-aware op must mutate the core-owned resource"
    );

    run_idle_ok(&mut core).await?;
    ensure!(
        eval_text(&mut core, "globalThis.stateTrace.join('|')")? == "async:11|lazy:22",
        "state-aware async/lazy ops must settle their moved resources"
    );

    let result = eval(
        &mut core,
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
    )?;
    ensure!(
        result == OpValue::Number(0.0),
        "unexpected take script result {result:?}"
    );
    let take_result = eval_text(&mut core, "globalThis.takeResult")?;
    ensure!(
        take_result == "13|Error:counter resource is missing",
        "unexpected resource take result `{take_result}`"
    );
    ensure!(
        !core.op_state().contains_resource(counter_id),
        "taking a resource must remove it from the state"
    );
    Ok(())
}
