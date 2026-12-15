#![allow(
    unused_crate_dependencies,
    reason = "integration tests only link the dependencies they exercise"
)]
#![allow(
    clippy::boxed_local,
    clippy::missing_const_for_fn,
    clippy::needless_pass_by_value,
    clippy::redundant_closure_for_method_calls,
    clippy::single_option_map,
    clippy::too_many_lines,
    clippy::unused_async,
    reason = "op fixtures intentionally exercise the op ABI shapes capability crates pass through #[op2]"
)]

use std::borrow::Cow;
use std::cell::Cell;
use std::io;
use std::rc::Rc;
use std::time::Duration;

use thinpack_engine::{Extension, LoopExit, OpMode, OpOutcome, ResourceId, RuntimeCore};
use thinpack_engine_rquickjs::RQuickJsBackend;
use thinpack_ops::{OpError, OpState, OpValue, op2};

#[derive(Debug)]
struct Counter {
    value: u32,
}

#[derive(Debug)]
struct ResourceIds {
    counter: ResourceId,
}

#[op2]
fn op_add(a: i32, b: i32) -> i32 {
    a + b
}

#[op2(fast)]
fn op_mul(a: f64, b: f64) -> f64 {
    a * b
}

#[op2(fast)]
fn op_not(value: bool) -> bool {
    !value
}

#[op2]
fn op_noop() {}

#[op2(nofast, reentrant)]
fn op_reentrant_echo(value: u32) -> u32 {
    value
}

#[op2]
#[number]
fn op_number_usize(#[number] value: usize) -> usize {
    value
}

#[op2]
fn op_smi(#[smi] value: u32) -> u32 {
    value
}

#[op2]
#[bigint]
fn op_bigint_add(#[bigint] a: i64, #[bigint] b: i64) -> Result<i64, OpError> {
    a.checked_add(b)
        .ok_or_else(|| OpError::named("RangeError", "bigint overflow"))
}

#[op2]
#[bigint]
fn op_bigint_opt(#[bigint] value: Option<i64>) -> Option<i64> {
    value.map(|value| value + 1)
}

#[op2]
fn op_div(a: i32, b: i32) -> Result<i32, OpError> {
    if b == 0 {
        Err(OpError::named("RangeError", "division by zero"))
    } else {
        Ok(a / b)
    }
}

#[op2]
#[string]
fn op_io_fail(ok: bool) -> Result<String, io::Error> {
    if ok {
        Ok("ok".to_owned())
    } else {
        Err(io::Error::other("io boom"))
    }
}

#[op2]
#[string]
fn op_greet(#[string] name: &str, #[string] prefix: String) -> String {
    format!("{prefix}:{name}")
}

#[op2]
#[string]
fn op_cow_wrap(#[string] value: Cow<'_, str>) -> Cow<'_, str> {
    Cow::Owned(format!("<{value}>"))
}

#[op2]
#[string]
fn op_opt_string(#[string] value: Option<&str>) -> Option<String> {
    value.map(|value| value.to_uppercase())
}

#[op2]
fn op_checksum(#[buffer] data: &[u8]) -> u32 {
    data.iter()
        .fold(0_u32, |sum, byte| sum.wrapping_add(u32::from(*byte)))
}

#[op2]
#[buffer]
fn op_echo_bytes(#[buffer(copy)] mut data: Vec<u8>) -> Vec<u8> {
    for byte in &mut data {
        *byte = byte.wrapping_add(1);
    }
    data
}

#[op2]
#[buffer]
fn op_box_bytes(#[buffer(copy)] data: Box<[u8]>) -> Box<[u8]> {
    data.iter()
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[op2]
#[buffer]
fn op_opt_bytes(#[buffer] data: Option<&[u8]>) -> Option<Vec<u8>> {
    data.map(|bytes| bytes.iter().rev().copied().collect())
}

#[op2]
#[buffer]
fn op_opt_box(#[buffer(copy)] data: Option<Box<[u8]>>) -> Option<Box<[u8]>> {
    data.map(|bytes| {
        bytes
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .into_boxed_slice()
    })
}

#[thinpack_ops::op2(fast)]
fn op_path_attr(value: u32) -> u32 {
    value + 1
}

#[op2]
fn op_counter_add(state: &mut OpState, delta: u32) -> Result<u32, OpError> {
    let id = state
        .get::<ResourceIds>()
        .map(|ids| ids.counter)
        .ok_or_else(|| OpError::new("resource ids are not configured"))?;
    let counter = state
        .get_resource_mut::<Counter>(id)
        .ok_or_else(|| OpError::new("counter resource is missing"))?;
    counter.value = counter
        .value
        .checked_add(delta)
        .ok_or_else(|| OpError::named("RangeError", "counter overflow"))?;
    Ok(counter.value)
}

#[op2]
fn op_counter_get(state: &OpState) -> Result<u32, OpError> {
    let id = state
        .get::<ResourceIds>()
        .map(|ids| ids.counter)
        .ok_or_else(|| OpError::new("resource ids are not configured"))?;
    state
        .get_resource::<Counter>(id)
        .map(|counter| counter.value)
        .ok_or_else(|| OpError::new("counter resource is missing"))
}

#[op2(async)]
async fn op_async_double(value: u32) -> u32 {
    value * 2
}

#[op2(async(lazy), fast)]
async fn op_async_add(a: i32, b: i32) -> Result<i32, OpError> {
    tokio::time::sleep(Duration::from_millis(1)).await;
    a.checked_add(b)
        .ok_or_else(|| OpError::named("RangeError", "async overflow"))
}

#[op2(async(lazy))]
#[string]
async fn op_async_greet(#[string] name: &str) -> String {
    tokio::task::yield_now().await;
    format!("hello {name}")
}

#[op2(async(lazy))]
#[buffer]
async fn op_async_echo_bytes(#[buffer] data: &[u8]) -> Vec<u8> {
    tokio::task::yield_now().await;
    data.iter().rev().copied().collect()
}

#[op2(async(lazy))]
#[bigint]
async fn op_async_bigint(#[bigint] value: Option<i64>) -> Option<i64> {
    tokio::task::yield_now().await;
    value.map(|value| value + 1)
}

#[op2(async(lazy))]
async fn op_async_with_local(value: u32) -> u32 {
    // OpFuture is !Send, so async bodies may hold !Send locals across awaits.
    let cell = Rc::new(Cell::new(value));
    tokio::task::yield_now().await;
    cell.get() + 1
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

fn sync_extension() -> Extension {
    Extension::new("sync")
        .op(op_add())
        .op(op_mul())
        .op(op_not())
        .op(op_noop())
        .op(op_reentrant_echo())
        .op(op_number_usize())
        .op(op_smi())
        .op(op_bigint_add())
        .op(op_bigint_opt())
        .op(op_div())
        .op(op_io_fail())
        .op(op_greet())
        .op(op_cow_wrap())
        .op(op_opt_string())
        .op(op_checksum())
        .op(op_echo_bytes())
        .op(op_box_bytes())
        .op(op_opt_bytes())
        .op(op_opt_box())
        .op(op_path_attr())
}

#[test]
fn sync_ops_convert_values_and_report_errors() {
    let mut core = test_core(sync_extension());
    let add = core.op_id("op_add").expect("op_add registered");
    assert_eq!(core.op_decl(add).expect("decl").mode(), OpMode::Sync);
    assert_eq!(
        core.invoke(
            add,
            vec![
                OpValue::Number(2.0),
                OpValue::Number(5.0),
                OpValue::Number(99.0)
            ]
        )
        .expect("host invoke"),
        OpOutcome::Value(OpValue::Number(7.0))
    );
    let OpOutcome::Value(OpValue::Error(error)) = core
        .invoke(
            add,
            vec![OpValue::Text("bad".to_owned()), OpValue::Number(1.0)],
        )
        .expect("host invoke")
    else {
        panic!("expected TypeError");
    };
    assert_eq!(error.name, "TypeError");

    let bigint = core.op_id("op_bigint_add").expect("bigint op");
    let OpOutcome::Value(OpValue::Error(error)) = core
        .invoke(
            bigint,
            vec![
                OpValue::BigInt("9223372036854775808".to_owned()),
                OpValue::BigInt("0".to_owned()),
            ],
        )
        .expect("host invoke")
    else {
        panic!("expected RangeError");
    };
    assert_eq!(error.name, "RangeError");
    assert_eq!(
        core.invoke(core.op_id("op_bigint_opt").expect("opt op"), vec![])
            .expect("missing option"),
        OpOutcome::Value(OpValue::Null)
    );

    let result = core
        .evaluate(
            r#"
            const ops = __thinpack.ops;
            const check = (condition, message) => {
              if (!condition) throw new Error(message);
            };
            const errorOf = (fn) => {
              try { fn(); } catch (error) { return error; }
              throw new Error("expected an exception");
            };
            const bytesOf = (value) => Array.from(new Uint8Array(value)).join(",");

            check(ops.op_add(2, 5) === 7, "add");
            check(ops.op_mul(1.5, 2) === 3, "mul");
            check(ops.op_not(true) === false, "not");
            check(ops.op_noop() === undefined, "noop");
            check(ops.op_reentrant_echo(9) === 9, "reentrant");
            check(ops.op_path_attr(4) === 5, "path attr");
            check(ops.op_number_usize(7) === 7, "number");
            check(ops.op_smi(12) === 12, "smi");
            check(ops.op_bigint_add(10n, 20n) === 30n, "bigint add");
            check(ops.op_bigint_opt(5n) === 6n, "bigint option");
            check(ops.op_bigint_opt() === null, "bigint option missing");

            const divError = errorOf(() => ops.op_div(7, 0));
            check(divError instanceof RangeError && divError.message === "division by zero", "div");
            const ioError = errorOf(() => ops.op_io_fail(false));
            check(ioError.name === "Error" && ioError.message === "io boom", "io error");
            check(ops.op_io_fail(true) === "ok", "io ok");

            check(ops.op_greet("bob", "hi") === "hi:bob", "greet");
            check(ops.op_cow_wrap("x") === "<x>", "cow");
            check(ops.op_opt_string("ab") === "AB", "opt string");
            check(ops.op_opt_string() === null, "opt string missing");

            check(ops.op_checksum(new Uint8Array([1, 2, 3])) === 6, "checksum");
            check(bytesOf(ops.op_echo_bytes(new Uint8Array([1, 2, 3]))) === "2,3,4", "echo bytes");
            check(bytesOf(ops.op_box_bytes(new Uint8Array([1, 2, 3]))) === "3,2,1", "box bytes");
            check(ops.op_opt_bytes() === null, "opt bytes missing");
            check(bytesOf(ops.op_opt_bytes(new Uint8Array([4, 5]))) === "5,4", "opt bytes");
            check(ops.op_opt_box(null) === null, "opt box null");
            check(bytesOf(ops.op_opt_box(new Uint8Array([6, 7]))) === "7,6", "opt box");

            check(errorOf(() => ops.op_add("bad", 1)).name === "TypeError", "wrong number");
            check(errorOf(() => ops.op_checksum("bad")).name === "TypeError", "wrong buffer");
            check(errorOf(() => ops.op_greet(1, "x")).name === "TypeError", "wrong string");
            check(errorOf(() => ops.op_bigint_add(1, 2)).name === "TypeError", "wrong bigint");
            check(
              errorOf(() => ops.op_bigint_add(9223372036854775808n, 0n)).name === "RangeError",
              "bigint range",
            );
            "ok";
            "#,
        )
        .expect("sync script");
    assert_eq!(result, OpValue::Text("ok".to_owned()));
}

#[test]
fn state_aware_sync_ops_use_resources() {
    let mut core = RuntimeCore::new(RQuickJsBackend::new()).expect("runtime creation");
    let counter_id = core.op_state_mut().insert_resource(Counter { value: 10 });
    core.op_state_mut().put(ResourceIds {
        counter: counter_id,
    });
    core.register_extension(
        Extension::new("state-sync")
            .op(op_counter_add())
            .op(op_counter_get()),
    )
    .expect("registration");

    let result = core
        .evaluate(
            r#"
            const ops = __thinpack.ops;
            if (ops.op_counter_get() !== 10) throw new Error("initial counter");
            if (ops.op_counter_add(5) !== 15) throw new Error("increment counter");
            if (ops.op_counter_get() !== 15) throw new Error("read back counter");
            "ok";
            "#,
        )
        .expect("state script");
    assert_eq!(result, OpValue::Text("ok".to_owned()));
    assert_eq!(
        core.op_state()
            .get_resource::<Counter>(counter_id)
            .map(|counter| counter.value),
        Some(15)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_and_lazy_ops_settle_through_hidden_ops() {
    let mut core = test_core(
        Extension::new("async")
            .op(op_async_double())
            .op(op_async_add())
            .op(op_async_greet())
            .op(op_async_echo_bytes())
            .op(op_async_bigint())
            .op(op_async_with_local()),
    );
    assert_eq!(
        core.op_decl(core.op_id("op_async_double").expect("id"))
            .expect("decl")
            .mode(),
        OpMode::Async
    );
    assert_eq!(
        core.op_decl(core.op_id("op_async_add").expect("id"))
            .expect("decl")
            .mode(),
        OpMode::Lazy
    );

    core.evaluate(
        r#"
        const ops = __thinpack.ops;
        const bytesOf = (value) => Array.from(new Uint8Array(value)).join(",");
        globalThis.asyncResults = null;
        (async () => {
          const results = [];
          results.push(await ops.op_async_double(21) === 42);
          results.push(await ops.op_async_add(4, 6) === 10);
          results.push(await ops.op_async_greet("bob") === "hello bob");
          results.push(bytesOf(await ops.op_async_echo_bytes(new Uint8Array([1, 2, 3]))) === "3,2,1");
          results.push(await ops.op_async_bigint(2n) === 3n);
          results.push(await ops.op_async_bigint(null) === null);
          results.push(await ops.op_async_with_local(4) === 5);
          let wrongType = null;
          try { await ops.op_async_add("bad", 1); } catch (error) { wrongType = error.name; }
          results.push(wrongType === "TypeError");
          let rangeError = null;
          try { await ops.op_async_add(2147483647, 1); } catch (error) { rangeError = error.name; }
          results.push(rangeError === "RangeError");
          globalThis.asyncResults = results.join("|");
        })();
        "started";
        "#,
    )
    .expect("async script");
    assert_eq!(
        core.evaluate("globalThis.asyncResults")
            .expect("before loop"),
        OpValue::Null
    );
    let exit = tokio::time::timeout(Duration::from_secs(2), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        eval_text(&mut core, "globalThis.asyncResults"),
        "true|true|true|true|true|true|true|true|true"
    );
}
