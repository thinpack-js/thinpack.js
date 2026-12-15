#![allow(
    unused_crate_dependencies,
    reason = "integration tests only link the dependencies they exercise"
)]
#![allow(
    clippy::boxed_local,
    clippy::missing_const_for_fn,
    clippy::needless_pass_by_value,
    clippy::single_option_map,
    clippy::too_many_lines,
    reason = "op fixtures exercise the ABI shapes capability crates pass through #[op2]"
)]
use std::cell::{Cell, RefCell};
use std::io;
use std::rc::Rc;
use std::time::Duration;
use thinpack_engine::{Extension, LoopExit, OpMode, OpOutcome, ResourceId, RuntimeCore};
use thinpack_engine_rquickjs::RQuickJsBackend;
use thinpack_ops::serde::{Deserialize, Serialize};
use thinpack_ops::{
    JsBuffer, JsErrorBox, OpError, OpState, OpValue, ToJsBuffer, from_serde, op2, to_serde,
};
#[derive(Debug)]
struct Counter {
    value: u32,
}
#[derive(Debug)]
struct ResourceIds {
    counter: ResourceId,
}

#[thinpack_ops::op2(fast)]
fn op_mul(a: f64, b: f64) -> f64 {
    a * b
}
#[op2(fast)]
fn op_not(value: bool) -> bool {
    !value
}
#[op2(nofast, reentrant)]
#[number]
fn op_numbers(#[smi] a: u32, #[number] b: usize) -> usize {
    a as usize + b
}
#[op2]
fn op_noop() {}
#[op2]
#[bigint]
fn op_bigint(#[bigint] a: Option<i64>, #[bigint] b: Option<i64>) -> Result<Option<i64>, OpError> {
    match (a, b) {
        (Some(a), Some(b)) => a
            .checked_add(b)
            .map(Some)
            .ok_or_else(|| OpError::named("RangeError", "overflow")),
        _ => Ok(None),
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
fn op_checksum(#[buffer] data: &[u8]) -> u32 {
    data.iter()
        .fold(0_u32, |sum, byte| sum.wrapping_add(u32::from(*byte)))
}
#[op2]
#[buffer]
fn op_echo_bytes(#[buffer(copy)] data: Option<Vec<u8>>) -> Option<Vec<u8>> {
    data.map(|mut bytes| {
        for b in &mut bytes {
            *b = b.wrapping_add(1);
        }
        bytes
    })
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
fn op_counter_add(state: &mut OpState, delta: u32) -> Result<u32, OpError> {
    let id = state.get::<ResourceIds>().map(|ids| ids.counter);
    let id = id.ok_or_else(|| OpError::new("missing ids"))?;
    let counter = state.get_resource_mut::<Counter>(id);
    let counter = counter.ok_or_else(|| OpError::new("missing counter"))?;
    let value = counter.value.checked_add(delta);
    counter.value = value.ok_or_else(|| OpError::named("RangeError", "overflow"))?;
    Ok(counter.value)
}
#[op2]
fn op_counter_get(state: &OpState) -> Result<u32, OpError> {
    let id = state.get::<ResourceIds>().map(|ids| ids.counter);
    let id = id.ok_or_else(|| OpError::new("missing ids"))?;
    state
        .get_resource::<Counter>(id)
        .map(|counter| counter.value)
        .ok_or_else(|| OpError::new("missing counter"))
}
fn shared_counter_add(state: &Rc<RefCell<OpState>>, delta: u32) -> Result<u32, OpError> {
    let id = state
        .borrow()
        .try_borrow::<ResourceIds>()
        .map(|ids| ids.counter)
        .ok_or_else(|| OpError::new("missing ids"))?;
    let mut guard = state.borrow_mut();
    let counter = guard
        .get_resource_mut::<Counter>(id)
        .ok_or_else(|| OpError::new("missing counter"))?;
    let value = counter.value.checked_add(delta);
    counter.value = value.ok_or_else(|| OpError::named("RangeError", "overflow"))?;
    Ok(counter.value)
}
#[op2]
fn op_shared_counter_add(state: Rc<RefCell<OpState>>, delta: u32) -> Result<u32, OpError> {
    shared_counter_add(&state, delta)
}
#[op2(async(lazy))]
async fn op_shared_counter_add_async(
    state: Rc<RefCell<OpState>>,
    delta: u32,
) -> Result<u32, OpError> {
    tokio::task::yield_now().await;
    shared_counter_add(&state, delta)
}
#[op2(async)]
async fn op_async_double(value: u32) -> u32 {
    let cell = Rc::new(Cell::new(value));
    tokio::task::yield_now().await;
    cell.get() * 2
}
#[op2(async(lazy), fast)]
async fn op_async_add(a: i32, b: i32) -> Result<i32, OpError> {
    tokio::time::sleep(Duration::from_millis(1)).await;
    a.checked_add(b)
        .ok_or_else(|| OpError::named("RangeError", "overflow"))
}
#[op2(async(lazy))]
#[string]
async fn op_async_text(#[string] name: &str, #[buffer] data: &[u8]) -> String {
    tokio::task::yield_now().await;
    format!("{name}:{}", data.len())
}
#[op2(async(lazy))]
#[bigint]
async fn op_async_bigint(#[bigint] value: Option<i64>) -> Option<i64> {
    tokio::task::yield_now().await;
    value.map(|value| value + 1)
}

fn test_core(extension: Extension) -> RuntimeCore<RQuickJsBackend> {
    let mut core = RuntimeCore::new(RQuickJsBackend::new()).expect("runtime creation");
    core.register_extension(extension).expect("registration");
    core
}

#[test]
fn sync_ops_convert_values_errors_strings_and_buffers() {
    let mut core = test_core(
        Extension::new("sync")
            .op(op_mul())
            .op(op_not())
            .op(op_numbers())
            .op(op_noop())
            .op(op_bigint())
            .op(op_io_fail())
            .op(op_greet())
            .op(op_checksum())
            .op(op_echo_bytes())
            .op(op_box_bytes()),
    );
    let numbers = core.op_id("op_numbers").expect("id");
    assert_eq!(core.op_decl(numbers).expect("decl").mode(), OpMode::Sync);
    let args = vec![
        OpValue::Number(2.0),
        OpValue::Number(5.0),
        OpValue::Number(99.0),
    ];
    assert_eq!(
        core.invoke(numbers, args).expect("invoke"),
        OpOutcome::Value(OpValue::Number(7.0))
    );
    let result = core
        .evaluate(
            r#"
            const ops = __thinpack.ops;
            const ok = (v, n) => { if (!v) throw new Error(n); };
            const err = (fn, n) => { try { fn(); } catch (e) { ok(e.name === n, n); return; } throw new Error(n); };
            const bytes = (v) => Array.from(new Uint8Array(v)).join(",");
            ok(ops.op_mul(1.5, 2) === 3, "mul"); ok(ops.op_not(true) === false, "not");
            ok(ops.op_noop() === undefined, "noop"); ok(ops.op_numbers(3, 4) === 7, "numbers");
            ok(ops.op_bigint(10n, 20n) === 30n, "bigint"); ok(ops.op_bigint() === null, "none");
            err(() => ops.op_bigint(1, 2), "TypeError");
            err(() => ops.op_bigint(9223372036854775808n, 0n), "RangeError");
            err(() => ops.op_bigint(4611686018427387904n, 4611686018427387904n), "RangeError");
            err(() => ops.op_io_fail(false), "Error"); ok(ops.op_io_fail(true) === "ok", "io ok");
            err(() => ops.op_mul("bad", 1), "TypeError"); err(() => ops.op_numbers(1), "TypeError");
            err(() => ops.op_numbers(1.5, 2), "TypeError");
            ok(ops.op_greet("bob", "hi") === "hi:bob", "greet");
            ok(ops.op_checksum(new Uint8Array([1, 2, 3])) === 6, "checksum");
            err(() => ops.op_checksum("bad"), "TypeError"); ok(ops.op_echo_bytes(null) === null, "none");
            ok(bytes(ops.op_echo_bytes(new Uint8Array([1, 2, 3]))) === "2,3,4", "echo");
            ok(bytes(ops.op_box_bytes(new Uint8Array([1, 2, 3]))) === "3,2,1", "box");
            "ok";
            "#,
        )
        .expect("sync script");
    assert_eq!(result, OpValue::Text("ok".to_owned()));
}

#[test]
fn state_ops_use_resources() {
    let mut core = RuntimeCore::new(RQuickJsBackend::new()).expect("runtime creation");
    let counter_id = core.op_state_mut().insert_resource(Counter { value: 10 });
    core.op_state_mut().put(ResourceIds {
        counter: counter_id,
    });
    core.register_extension(
        Extension::new("state")
            .op(op_counter_add())
            .op(op_counter_get())
            .op(op_shared_counter_add()),
    )
    .expect("registration");
    let script = r#"
            const ops = __thinpack.ops;
            if (ops.op_counter_get() !== 10) throw new Error("initial");
            if (ops.op_counter_add(5) !== 15) throw new Error("increment");
            if (ops.op_shared_counter_add(2) !== 17) throw new Error("shared increment");
            if (ops.op_counter_get() !== 17) throw new Error("read back");
            "ok";
            "#;
    assert_eq!(
        core.evaluate(script).expect("state"),
        OpValue::Text("ok".into())
    );
    let state = core.op_state();
    assert_eq!(
        state.get_resource::<Counter>(counter_id).map(|c| c.value),
        Some(17)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_shared_state_op_retains_handle() {
    let mut core = RuntimeCore::new(RQuickJsBackend::new()).expect("runtime creation");
    let counter_id = core.op_state_mut().insert_resource(Counter { value: 20 });
    core.op_state_mut().put(ResourceIds {
        counter: counter_id,
    });
    core.register_extension(Extension::new("shared").op(op_shared_counter_add_async()))
        .expect("registration");
    core.evaluate(
        r#"
        globalThis.sharedStateResult = null;
        __thinpack.ops.op_shared_counter_add_async(22).then((value) => {
          sharedStateResult = value;
        });
        "started";
        "#,
    )
    .expect("start script");
    assert_eq!(
        core.evaluate("globalThis.sharedStateResult")
            .expect("before loop"),
        OpValue::Null
    );
    let exit = tokio::time::timeout(Duration::from_secs(2), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.sharedStateResult")
            .expect("result"),
        OpValue::Number(42.0)
    );
    assert_eq!(
        core.op_state()
            .get_resource::<Counter>(counter_id)
            .map(|counter| counter.value),
        Some(42)
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_and_lazy_ops_settle_through_hidden_ops() {
    let mut core = test_core(
        Extension::new("async")
            .op(op_async_double())
            .op(op_async_add())
            .op(op_async_text())
            .op(op_async_bigint()),
    );
    for (name, mode) in [
        ("op_async_double", OpMode::Async),
        ("op_async_add", OpMode::Lazy),
    ] {
        let id = core.op_id(name).expect("id");
        assert_eq!(core.op_decl(id).expect("decl").mode(), mode);
    }
    core.evaluate(
        r#"
        const ops = __thinpack.ops;
        const err = async (fn) => { try { await fn(); } catch (e) { return e.name; } return "none"; };
        globalThis.asyncResults = null;
        (async () => {
          const results = [
            await ops.op_async_double(21) === 42,
            await ops.op_async_add(4, 6) === 10,
            await ops.op_async_text("bob", new Uint8Array([1, 2, 3])) === "bob:3",
            await ops.op_async_bigint(2n) === 3n,
            await ops.op_async_bigint(null) === null,
            await err(() => ops.op_async_add("bad", 1)) === "TypeError",
            await err(() => ops.op_async_add(2147483647, 1)) === "RangeError",
          ];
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
        core.evaluate("globalThis.asyncResults").expect("results"),
        OpValue::Text("true|true|true|true|true|true|true".to_owned())
    );
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(crate = "thinpack_ops::serde", rename_all = "camelCase")]
struct SerdeRequest {
    name: String,
    #[serde(default)]
    count: u32,
    tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    data: ToJsBuffer,
    mode: Mode,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(crate = "thinpack_ops::serde", tag = "type", rename_all = "kebab-case")]
enum Mode {
    Fast,
    Detailed { level: u32 },
}

#[derive(Debug, Serialize)]
#[serde(crate = "thinpack_ops::serde", rename_all = "camelCase")]
struct SerdeSummary {
    label: String,
    payload: ToJsBuffer,
    mode: Mode,
}

#[op2]
#[serde]
fn op_serde_echo(#[serde] request: SerdeRequest) -> Result<SerdeRequest, JsErrorBox> {
    match request.name.as_str() {
        "fail" => Err(JsErrorBox::new("RangeError", "ERR_BAD_INPUT\0bad request")),
        "type-fail" => Err(JsErrorBox::type_error("bad type")),
        "generic-fail" => Err(JsErrorBox::generic("generic failure")),
        _ => Ok(request),
    }
}

#[op2]
#[serde]
fn op_serde_summary(#[serde] request: SerdeRequest) -> SerdeSummary {
    let label = format!("{}:{}", request.name, request.count);
    SerdeSummary {
        label,
        payload: request.data,
        mode: request.mode,
    }
}

#[op2]
#[string]
fn op_buffer_describe(#[buffer] data: JsBuffer) -> String {
    let bytes = data.iter().map(u8::to_string).collect::<Vec<_>>().join(",");
    format!("{}:{bytes}", data.len())
}

#[op2]
fn op_buffer_len_optional(#[buffer] data: Option<JsBuffer>) -> usize {
    data.as_ref().map_or(0, |buffer| buffer.len())
}

#[op2]
#[buffer]
fn op_buffer_reverse(#[buffer] data: JsBuffer) -> JsBuffer {
    let mut bytes = data.into_vec();
    bytes.reverse();
    JsBuffer::from(bytes)
}

#[test]
fn serde_ops_round_trip_structs_enums_buffers_and_errors() {
    let mut core = test_core(
        Extension::new("serde")
            .op(op_serde_echo())
            .op(op_serde_summary()),
    );
    let script = r#"
        const ops = __thinpack.ops;
        const request = {
          name: "bob",
          count: 3,
          tags: ["a", "b"],
          note: "hello",
          data: new Uint8Array([1, 2, 3]),
          mode: { type: "detailed", level: 7 },
        };
        const echoed = ops.op_serde_echo(request);
        if (echoed.name !== "bob" || echoed.count !== 3 || echoed.note !== "hello") {
          throw new Error("scalar fields");
        }
        if (echoed.tags.join(",") !== "a,b") throw new Error("sequence");
        if (!(echoed.data instanceof Uint8Array) ||
            Array.from(echoed.data).join(",") !== "1,2,3") {
          throw new Error("bytes");
        }
        if (echoed.mode.type !== "detailed" || echoed.mode.level !== 7) {
          throw new Error("enum");
        }
        const summary = ops.op_serde_summary(request);
        if (summary.label !== "bob:3") throw new Error("summary label");
        if (!(summary.payload instanceof Uint8Array) ||
            Array.from(summary.payload).join(",") !== "1,2,3") {
          throw new Error("summary bytes");
        }
        if (summary.mode.type !== "detailed" || summary.mode.level !== 7) {
          throw new Error("summary enum");
        }
        const describe = (fn) => {
          try { fn(); } catch (error) { return `${error.name}:${error.message}`; }
          return "none";
        };
        const coded = describe(() => ops.op_serde_echo({ ...request, name: "fail" }));
        if (coded !== "RangeError:ERR_BAD_INPUT\0bad request") {
          throw new Error("coded error: " + JSON.stringify(coded));
        }
        if (describe(() => ops.op_serde_echo({ ...request, name: "type-fail" })) !==
            "TypeError:bad type") {
          throw new Error("type error");
        }
        if (describe(() => ops.op_serde_echo({ ...request, name: "generic-fail" })) !==
            "Error:generic failure") {
          throw new Error("generic error");
        }
        if (describe(() => ops.op_serde_echo({ name: 42 })) !== "TypeError:invalid type: number, expected string") {
          throw new Error("invalid field error");
        }
        "ok";
    "#;
    assert_eq!(
        core.evaluate(script).expect("serde script"),
        OpValue::Text("ok".to_owned())
    );

    let echo_id = core.op_id("op_serde_echo").expect("echo id");
    let input = OpValue::Object(vec![
        ("name".into(), OpValue::Text("host".into())),
        ("count".into(), OpValue::Number(2.0)),
        (
            "tags".into(),
            OpValue::Array(vec![OpValue::Text("x".into())]),
        ),
        ("data".into(), OpValue::Bytes(vec![9, 8, 7])),
        (
            "mode".into(),
            OpValue::Object(vec![("type".into(), OpValue::Text("fast".into()))]),
        ),
    ]);
    let expected = OpValue::Object(vec![
        ("name".into(), OpValue::Text("host".into())),
        ("count".into(), OpValue::Number(2.0)),
        (
            "tags".into(),
            OpValue::Array(vec![OpValue::Text("x".into())]),
        ),
        ("data".into(), OpValue::Bytes(vec![9, 8, 7])),
        (
            "mode".into(),
            OpValue::Object(vec![("type".into(), OpValue::Text("fast".into()))]),
        ),
    ]);
    assert_eq!(
        core.invoke(echo_id, vec![input]).expect("host invoke"),
        OpOutcome::Value(expected)
    );

    let failing = OpValue::Object(vec![
        ("name".into(), OpValue::Text("fail".into())),
        ("tags".into(), OpValue::Array(Vec::new())),
        ("data".into(), OpValue::Bytes(Vec::new())),
        (
            "mode".into(),
            OpValue::Object(vec![("type".into(), OpValue::Text("fast".into()))]),
        ),
    ]);
    assert_eq!(
        core.invoke(echo_id, vec![failing])
            .expect("host error invoke"),
        OpOutcome::Value(OpValue::Error(OpError::named(
            "RangeError",
            "ERR_BAD_INPUT\0bad request"
        )))
    );
}

#[test]
fn jsbuffer_ops_accept_owned_and_optional_buffers() {
    let mut core = test_core(
        Extension::new("buffers")
            .op(op_buffer_describe())
            .op(op_buffer_len_optional())
            .op(op_buffer_reverse()),
    );
    let script = r#"
        const ops = __thinpack.ops;
        if (ops.op_buffer_describe(new Uint8Array([1, 2, 255])) !== "3:1,2,255") {
          throw new Error("describe");
        }
        if (ops.op_buffer_len_optional(null) !== 0) throw new Error("null");
        if (ops.op_buffer_len_optional() !== 0) throw new Error("missing");
        if (ops.op_buffer_len_optional(new Uint8Array([1, 2])) !== 2) {
          throw new Error("optional");
        }
        const reversed = ops.op_buffer_reverse(new Uint8Array([1, 2, 3]));
        if (!(reversed instanceof Uint8Array) ||
            Array.from(reversed).join(",") !== "3,2,1") {
          throw new Error("reverse");
        }
        "ok";
    "#;
    assert_eq!(
        core.evaluate(script).expect("buffer script"),
        OpValue::Text("ok".to_owned())
    );
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(crate = "thinpack_ops::serde", tag = "kind")]
enum Flattened {
    #[serde(rename = "with")]
    With {
        id: u32,
        #[serde(flatten)]
        detail: Detail,
    },
    #[serde(rename = "none")]
    None,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(crate = "thinpack_ops::serde")]
struct Detail {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extra: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(crate = "thinpack_ops::serde", rename_all = "kebab-case")]
enum External {
    Unit,
    Newtype(ToJsBuffer),
    Tuple(u32, String),
    Struct { value: Option<i64> },
}

#[test]
fn serde_bridge_supports_tagged_flattened_maps_external_enums_and_large_ints() {
    let flattened = Flattened::With {
        id: 7,
        detail: Detail {
            name: "a".into(),
            extra: Some(true),
        },
    };
    let value = to_serde(&flattened).expect("flatten serialize");
    let OpValue::Object(entries) = &value else {
        panic!("expected object, got {value:?}");
    };
    let keys = entries
        .iter()
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>();
    assert!(keys.contains(&"kind"));
    assert!(keys.contains(&"id"));
    assert!(keys.contains(&"name"));
    assert!(keys.contains(&"extra"));
    assert_eq!(
        from_serde::<Flattened>(&value).expect("flatten deserialize"),
        flattened
    );
    assert_eq!(
        to_serde(&Flattened::None).expect("unit tagged"),
        OpValue::Object(vec![("kind".into(), OpValue::Text("none".into()))])
    );

    for (variant, expected) in [
        (External::Unit, OpValue::Text("unit".into())),
        (
            External::Newtype(ToJsBuffer::from(vec![1_u8, 2])),
            OpValue::Object(vec![("newtype".into(), OpValue::Bytes(vec![1, 2]))]),
        ),
        (
            External::Tuple(3, "x".into()),
            OpValue::Object(vec![(
                "tuple".into(),
                OpValue::Array(vec![OpValue::Number(3.0), OpValue::Text("x".into())]),
            )]),
        ),
        (
            External::Struct { value: Some(5) },
            OpValue::Object(vec![(
                "struct".into(),
                OpValue::Object(vec![("value".into(), OpValue::Number(5.0))]),
            )]),
        ),
    ] {
        let value = to_serde(&variant).expect("external serialize");
        assert_eq!(value, expected, "variant {variant:?}");
        assert_eq!(
            from_serde::<External>(&value).expect("external deserialize"),
            variant
        );
    }

    let map = std::collections::BTreeMap::from([("a".to_owned(), 1_u32), ("b".to_owned(), 2)]);
    let value = to_serde(&map).expect("map serialize");
    assert_eq!(
        value,
        OpValue::Object(vec![
            ("a".into(), OpValue::Number(1.0)),
            ("b".into(), OpValue::Number(2.0)),
        ])
    );
    assert_eq!(
        from_serde::<std::collections::BTreeMap<String, u32>>(&value).expect("map deserialize"),
        map
    );

    let large = 9_007_199_254_740_992_i64;
    assert_eq!(
        to_serde(&large).expect("large int"),
        OpValue::BigInt("9007199254740992".into())
    );
    assert_eq!(
        from_serde::<i64>(&OpValue::BigInt("9007199254740992".into())).expect("large int"),
        large
    );
    assert_eq!(to_serde(&Option::<u32>::None).expect("none"), OpValue::Null);
    assert_eq!(to_serde(&()).expect("unit"), OpValue::Null);
    assert_eq!(
        from_serde::<Option<u32>>(&OpValue::Null).expect("none"),
        None
    );
    assert_eq!(from_serde::<()>(&OpValue::Void).expect("unit"), ());
}
