use std::time::Duration;

use thinpack_engine::{
    CoreError, EngineBackend, Extension, OpDecl, OpError, OpFuture, OpId, OpMode, OpOutcome,
    OpState, OpValue, ResourceId, Turn,
};

use crate::support::{
    CaseResult, Engine, delayed_add, ensure, ensure_eq, install_probe, lazy_ready, numbers,
    probe_eager, probe_lazy, probe_polls, ready_value, sync_add,
};

pub(crate) async fn op_installation_and_hidden_namespace<B: EngineBackend>(
    backend: B,
) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(Extension::new("base").op(OpDecl::sync("add", sync_add)))?;
    ensure_eq!(engine.core.op_id("add"), Some(OpId(0)), "first op id");
    let Some(declaration) = engine.core.op_decl(OpId(0)) else {
        return Err("missing op declaration".into());
    };
    ensure_eq!(declaration.name(), "add", "op declaration name");
    ensure_eq!(declaration.mode(), OpMode::Sync, "op declaration mode");
    let name = engine.core.op_id("missing");
    let id = engine.core.op_decl(OpId(1));
    ensure!(name.is_none(), "unknown op name resolves");
    ensure!(id.is_none(), "unknown op id resolves");
    engine.text_is(
        r#"
        (() => {
          const d = Object.getOwnPropertyDescriptor(globalThis, "__thinpack");
          return [
            typeof __thinpack, typeof __thinpack.ops, typeof __thinpack.ops.add,
            d !== undefined && d.enumerable === false,
            Object.keys(globalThis).includes("__thinpack") ? "visible" : "hidden",
            typeof Deno, __thinpack.ops.add(2, 5) === 7,
          ].join("|");
        })()
        "#,
        "object|object|function|true|hidden|undefined|true",
    )?;

    let duplicate = Extension::new("duplicate").op(OpDecl::sync("add", sync_add));
    match engine.core.register_extension(duplicate) {
        Err(CoreError::DuplicateOp("add")) => {}
        other => return Err(format!("duplicate op must fail, got {other:?}")),
    }
    ensure_eq!(engine.core.op_id("add"), Some(OpId(0)), "op intact");
    let decl = engine.core.op_decl(OpId(1));
    ensure!(decl.is_none(), "duplicate consumed id");

    let batch = Extension::new("duplicate-batch");
    let batch = batch.op(OpDecl::sync("temp", sync_add));
    let batch = batch.op(OpDecl::sync("temp", sync_add));
    match engine.core.register_extension(batch) {
        Err(CoreError::DuplicateOp("temp")) => {}
        other => return Err(format!("duplicate batch must fail, got {other:?}")),
    }
    let temp = engine.core.op_id("temp");
    ensure!(temp.is_none(), "failed batch registered op");
    engine.text_is("typeof __thinpack.ops.temp", "undefined")?;
    engine.install(Extension::new("empty"))?;
    engine.install(Extension::new("after").op(OpDecl::sync("after_add", sync_add)))?;
    let after = engine.core.op_id("after_add");
    ensure_eq!(after, Some(OpId(1)), "failed batch consumed id");
    engine.eval_is("__thinpack.ops.add(2, 5)", &OpValue::Number(7.0))?;
    match engine.core.turn().await {
        Ok(Turn::Idle) => {}
        other => return Err(format!("idle turn failed: {other:?}")),
    }
    Ok(())
}

pub(crate) async fn op_dispatch_modes_and_host_invoke<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(
        Extension::new("dispatch")
            .op(OpDecl::sync("sync_add", sync_add))
            .op(OpDecl::async_op("ready_value", ready_value))
            .op(OpDecl::async_op("delayed_add", delayed_add))
            .op(OpDecl::async_op("probe_eager", probe_eager))
            .op(OpDecl::lazy_async("probe_lazy", probe_lazy))
            .op(OpDecl::lazy_async("lazy_ready", lazy_ready)),
    )?;
    install_probe();

    engine.text_is(
        r#"
        globalThis.dispatchEvents = {};
        const syncResult = __thinpack.ops.sync_add(2, 5);
        const ready = __thinpack.ops.ready_value();
        const delayed = __thinpack.ops.delayed_add(1, 2);
        const eager = __thinpack.ops.probe_eager();
        const lazy = __thinpack.ops.probe_lazy();
        ready.then((v) => { dispatchEvents.ready = v; });
        delayed.then((v) => { dispatchEvents.delayed = v; });
        eager.then((v) => { dispatchEvents.eager = v; });
        lazy.then((v) => { dispatchEvents.lazy = v; });
        [
          "started", syncResult === 7,
          ready instanceof Promise, delayed instanceof Promise,
          eager instanceof Promise, lazy instanceof Promise,
          Object.keys(dispatchEvents).length,
        ].join("|");
        "#,
        "started|true|true|true|true|true|0",
    )?;
    ensure_eq!(probe_polls(), 1, "eager polled, lazy not yet");

    let sync = engine.invoke("sync_add", numbers(&[1.0, 2.0]))?;
    let expected = OpOutcome::Value(OpValue::Number(3.0));
    ensure_eq!(sync, expected, "host sync value");
    let ready_promise = engine.invoke_promise("ready_value", Vec::new())?;
    let delayed_promise = engine.invoke_promise("delayed_add", numbers(&[4.0, 6.0]))?;
    let lazy_promise = engine.invoke_promise("lazy_ready", Vec::new())?;
    let pending = [
        engine.core.take_promise_result(delayed_promise),
        engine.core.take_promise_result(lazy_promise),
    ];
    ensure!(pending.iter().all(Option::is_none), "pending host result");
    match engine.core.invoke(OpId(99), Vec::new()) {
        Err(CoreError::UnknownOp(OpId(99))) => {}
        other => return Err(format!("unknown op must fail, got {other:?}")),
    }

    engine.idle().await?;
    ensure_eq!(probe_polls(), 2, "eager and lazy polled once each");
    engine.text_is(
        r#"Object.keys(dispatchEvents).sort().map((k) => `${k}:${dispatchEvents[k]}`).join("|")"#,
        "delayed:3|eager:eager|lazy:lazy|ready:ready",
    )?;
    ensure_eq!(
        [
            engine.core.take_promise_result(ready_promise),
            engine.core.take_promise_result(delayed_promise),
            engine.core.take_promise_result(lazy_promise),
            engine.core.take_promise_result(delayed_promise),
        ],
        [
            Some(Ok(OpValue::Text("ready".into()))),
            Some(Ok(OpValue::Number(10.0))),
            Some(Ok(OpValue::Bool(true))),
            None,
        ],
        "host promise results"
    );
    Ok(())
}

struct CounterResource(f64);

#[derive(Clone, Copy)]
struct CounterKey(ResourceId);

struct TokenResource(String);

#[derive(Clone, Copy)]
struct TokenKeys {
    async_token: ResourceId,
    lazy_token: ResourceId,
}

fn error(message: &str) -> OpValue {
    OpValue::Error(OpError::new(message))
}

fn state_increment(state: &mut OpState, args: &[OpValue]) -> OpValue {
    let Some(CounterKey(counter_id)) = state.get::<CounterKey>().copied() else {
        return error("counter is not configured");
    };
    let Some(counter) = state.get_resource_mut::<CounterResource>(counter_id) else {
        return error("counter resource is missing");
    };
    let [OpValue::Number(delta)] = args else {
        return OpValue::Error(OpError::named("TypeError", "increment expects one number"));
    };
    counter.0 += delta;
    OpValue::Number(counter.0)
}

fn state_take_counter(state: &mut OpState, _args: &[OpValue]) -> OpValue {
    let Some(CounterKey(counter_id)) = state.get::<CounterKey>().copied() else {
        return error("counter is not configured");
    };
    let Some(counter) = state.take_resource::<CounterResource>(counter_id) else {
        return error("counter resource is missing");
    };
    OpValue::Number(counter.0)
}

fn token(
    state: &mut OpState,
    pick: fn(&TokenKeys) -> ResourceId,
    kind: &'static str,
    delay: Option<Duration>,
) -> OpFuture {
    let Some(keys) = state.get::<TokenKeys>().copied() else {
        return Box::pin(async { error("tokens are not configured") });
    };
    let Some(TokenResource(value)) = state.take_resource::<TokenResource>(pick(&keys)) else {
        return Box::pin(
            async move { OpValue::Error(OpError::new(format!("{kind} token missing"))) },
        );
    };
    Box::pin(async move {
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        OpValue::Text(format!("{kind}:{value}"))
    })
}

fn async_token(state: &mut OpState, _args: Vec<OpValue>) -> OpFuture {
    token(
        state,
        |k| k.async_token,
        "async",
        Some(Duration::from_millis(5)),
    )
}

fn lazy_token(state: &mut OpState, _args: Vec<OpValue>) -> OpFuture {
    token(state, |k| k.lazy_token, "lazy", None)
}

fn counter_value<B: EngineBackend>(engine: &Engine<B>, id: ResourceId) -> Option<f64> {
    engine
        .core
        .op_state()
        .get_resource::<CounterResource>(id)
        .map(|c| c.0)
}

pub(crate) async fn op_state_resources_and_state_ops<B: EngineBackend>(backend: B) -> CaseResult {
    let mut engine = Engine::new(backend)?;
    engine.install(
        Extension::new("state")
            .op(OpDecl::sync_with_state("increment", state_increment))
            .op(OpDecl::sync_with_state("take_counter", state_take_counter))
            .op(OpDecl::async_op_with_state("async_token", async_token))
            .op(OpDecl::lazy_async_with_state("lazy_token", lazy_token)),
    )?;
    let (counter_id, async_id, lazy_id) = {
        let mut state = engine.core.op_state_mut();
        let counter_id = state.insert_resource(CounterResource(5.0));
        state.put(CounterKey(counter_id));
        let async_id = state.insert_resource(TokenResource("11".into()));
        let lazy_id = state.insert_resource(TokenResource("22".into()));
        state.put(TokenKeys {
            async_token: async_id,
            lazy_token: lazy_id,
        });
        (counter_id, async_id, lazy_id)
    };

    engine.text_is(
        r#"
        globalThis.stateTrace = [];
        const incrementOk = __thinpack.ops.increment(7) === 12;
        const asyncToken = __thinpack.ops.async_token();
        const lazyToken = __thinpack.ops.lazy_token();
        Promise.all([asyncToken, lazyToken]).then((v) => stateTrace.push(v.join("|")));
        `started|${incrementOk}|${globalThis.stateTrace.length}`;
        "#,
        "started|true|0",
    )?;
    ensure_eq!(counter_value(&engine, counter_id), Some(12.0), "sync state");
    {
        let state = engine.core.op_state();
        ensure!(!state.contains_resource(async_id), "async resource moved");
        ensure!(!state.contains_resource(lazy_id), "lazy resource moved");
    }
    let outcome = engine.invoke("increment", numbers(&[1.0]))?;
    let expected = OpOutcome::Value(OpValue::Number(13.0));
    ensure_eq!(outcome, expected, "host state");
    let value = counter_value(&engine, counter_id);
    ensure_eq!(value, Some(13.0), "host mutation");

    engine.idle().await?;
    engine.text_is("globalThis.stateTrace.join('|')", "async:11|lazy:22")?;

    engine.text_is(
        r#"
        const value = __thinpack.ops.take_counter();
        let takeError = "";
        try { __thinpack.ops.take_counter(); }
        catch (error) { takeError = `${error.name}:${error.message}`; }
        `${value}|${takeError}`;
        "#,
        "13|Error:counter resource is missing",
    )?;
    let taken = engine.core.op_state().contains_resource(counter_id);
    ensure!(!taken, "resource still present");
    Ok(())
}
