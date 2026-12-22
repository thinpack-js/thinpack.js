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
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::fmt;
use std::io;
use std::rc::Rc;
use std::time::Duration;
use thinpack_engine::rquickjs::{Context, Runtime};
use thinpack_engine::{
    Extension, LoopExit, OpDecl, OpMode, OpOutcome, ResourceId, RuntimeCore, js_value_to_op_value,
    op_value_to_js,
};
use thinpack_ops::serde::{Deserialize, Serialize};
use thinpack_ops::{
    JsBuffer, JsError, JsErrorBox, JsErrorClass, OpState, OpValue, from_serde_js, op2, to_serde_js,
};
#[derive(Debug)]
struct Counter {
    value: u32,
}
#[derive(Debug)]
struct ResourceIds {
    counter: ResourceId,
}

#[thinpack_ops::op2]
fn op_mul(a: f64, b: f64) -> f64 {
    a * b
}
#[op2]
fn op_not(value: bool) -> bool {
    !value
}
#[op2]
#[number]
fn op_numbers(#[smi] a: u32, #[number] b: usize) -> usize {
    a as usize + b
}
#[op2]
fn op_noop() {}
#[op2]
#[bigint]
fn op_bigint(#[bigint] a: Option<i64>, #[bigint] b: Option<i64>) -> Result<Option<i64>, JsError> {
    match (a, b) {
        (Some(a), Some(b)) => a
            .checked_add(b)
            .map(Some)
            .ok_or_else(|| JsError::new("RangeError", "overflow")),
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
fn op_counter_add(state: &mut OpState, delta: u32) -> Result<u32, JsError> {
    let id = state.get::<ResourceIds>().map(|ids| ids.counter);
    let id = id.ok_or_else(|| JsError::generic("missing ids"))?;
    let counter = state.get_resource_mut::<Counter>(id);
    let counter = counter.ok_or_else(|| JsError::generic("missing counter"))?;
    let value = counter.value.checked_add(delta);
    counter.value = value.ok_or_else(|| JsError::new("RangeError", "overflow"))?;
    Ok(counter.value)
}
#[op2]
fn op_counter_get(state: &OpState) -> Result<u32, JsError> {
    let id = state.get::<ResourceIds>().map(|ids| ids.counter);
    let id = id.ok_or_else(|| JsError::generic("missing ids"))?;
    state
        .get_resource::<Counter>(id)
        .map(|counter| counter.value)
        .ok_or_else(|| JsError::generic("missing counter"))
}
fn shared_counter_add(state: &Rc<RefCell<OpState>>, delta: u32) -> Result<u32, JsError> {
    let id = state
        .borrow()
        .try_borrow::<ResourceIds>()
        .map(|ids| ids.counter)
        .ok_or_else(|| JsError::generic("missing ids"))?;
    let mut guard = state.borrow_mut();
    let counter = guard
        .get_resource_mut::<Counter>(id)
        .ok_or_else(|| JsError::generic("missing counter"))?;
    let value = counter.value.checked_add(delta);
    counter.value = value.ok_or_else(|| JsError::new("RangeError", "overflow"))?;
    Ok(counter.value)
}
#[op2]
fn op_shared_counter_add(state: Rc<RefCell<OpState>>, delta: u32) -> Result<u32, JsError> {
    shared_counter_add(&state, delta)
}
#[op2(async(lazy))]
async fn op_shared_counter_add_async(
    state: Rc<RefCell<OpState>>,
    delta: u32,
) -> Result<u32, JsError> {
    tokio::task::yield_now().await;
    shared_counter_add(&state, delta)
}
#[op2(async)]
async fn op_async_double(value: u32) -> u32 {
    let cell = Rc::new(Cell::new(value));
    tokio::task::yield_now().await;
    cell.get() * 2
}
#[op2(async(lazy))]
async fn op_async_add(a: i32, b: i32) -> Result<i32, JsError> {
    tokio::time::sleep(Duration::from_millis(1)).await;
    a.checked_add(b)
        .ok_or_else(|| JsError::new("RangeError", "overflow"))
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
#[op2]
const fn op_const_len(#[buffer] data: &[u8]) -> usize {
    data.len()
}
#[op2(required(2))]
fn op_required_sum(a: u32, b: u32) -> u32 {
    a + b
}
#[op2(required(1))]
fn op_required_len(#[string] name: &str) -> usize {
    name.len()
}
#[op2]
fn op_reentrant(value: u32) -> u32 {
    value + 1
}
#[op2]
fn op_nofast(value: u32) -> u32 {
    value * 2
}
#[op2(async(lazy), required(2))]
async fn op_async_required_sum(a: u32, b: u32) -> u32 {
    tokio::task::yield_now().await;
    a + b
}
#[op2]
fn op_mut_fill(#[buffer] target: &mut [u8], value: u8) -> usize {
    target.fill(value);
    target.len()
}
#[op2]
fn op_mut_swap(#[buffer] left: &mut [u8], #[buffer] right: &mut [u8]) -> usize {
    let mut swapped = 0;
    for (left, right) in left.iter_mut().zip(right.iter_mut()) {
        std::mem::swap(left, right);
        swapped += 1;
    }
    swapped
}
#[op2]
fn op_mut_with_state(state: &OpState, #[buffer] target: &mut [u8]) -> usize {
    let seed = state.get::<u8>().copied().unwrap_or(0);
    target.fill(seed);
    target.len()
}
#[op2]
fn op_mut_fill_then_error(#[buffer] target: &mut [u8], fail: bool) -> Result<usize, JsErrorBox> {
    if let Some(first) = target.first_mut() {
        *first = 42;
    }
    if fail {
        Err(JsErrorBox::new("RangeError", "ERR_MUT\0failed"))
    } else {
        Ok(target.len())
    }
}
#[op2]
fn op_coded_error(fail: bool) -> Result<u32, JsErrorBox> {
    if fail {
        Err(JsErrorBox::new("RangeError", "ERR_TEST\0coded detail")
            .with_property("code", "ERR_TEST")
            .with_property("url", "file:///tmp/demo.js")
            .with_property("stack", "custom stack\n    at demo.js:1:1"))
    } else {
        Ok(7)
    }
}
#[op2(async(lazy))]
async fn op_coded_async_error() -> Result<u32, JsErrorBox> {
    tokio::task::yield_now().await;
    Err(JsErrorBox::type_error("ERR_ASYNC\0async detail")
        .with_property("code", "ERR_ASYNC")
        .with_property("url", "file:///tmp/async.js"))
}
#[derive(Debug)]
struct ClassifiedError {
    class: &'static str,
    message: &'static str,
    properties: Vec<(String, String)>,
}
impl fmt::Display for ClassifiedError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message)
    }
}
impl std::error::Error for ClassifiedError {}
impl JsErrorClass for ClassifiedError {
    fn class(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.class)
    }

    fn message(&self) -> Cow<'static, str> {
        Cow::Borrowed(self.message)
    }

    fn additional_properties(&self) -> Vec<(String, String)> {
        self.properties.clone()
    }
}
#[derive(Debug)]
struct DefaultClassError;
impl fmt::Display for DefaultClassError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("default class failure")
    }
}
impl std::error::Error for DefaultClassError {}
impl JsErrorClass for DefaultClassError {}
#[op2]
fn op_custom_error(classified: bool) -> Result<u32, JsErrorBox> {
    if classified {
        Err(JsErrorBox::from_err(ClassifiedError {
            class: "TypeError",
            message: "classified failure",
            properties: vec![
                ("code".to_owned(), "ERR_CLASS".to_owned()),
                ("url".to_owned(), "file:///class".to_owned()),
            ],
        }))
    } else {
        Err(JsErrorBox::from_err(DefaultClassError))
    }
}
fn op_grow_mutable_buffer(args: &[OpValue]) -> OpValue {
    if let Some(OpValue::MutableBytes(cell)) = args.first() {
        cell.borrow_mut().push(99);
    }
    OpValue::Number(1.0)
}

fn test_core(extension: Extension) -> RuntimeCore {
    let mut core = RuntimeCore::new().expect("runtime creation");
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
    let mut core = RuntimeCore::new().expect("runtime creation");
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
    let mut core = RuntimeCore::new().expect("runtime creation");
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
    data: JsBuffer,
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
    payload: JsBuffer,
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
        OpOutcome::Value(OpValue::error(JsError::new(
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
    Newtype(JsBuffer),
    Tuple(u32, String),
    Struct { value: Option<i64> },
}

const CONST_OP_TABLE: &[OpDecl] = &[op_mul(), op_async_double(), op_shared_counter_add()];

#[test]
fn op_decl_mutable_buffer_mask_round_trips() {
    fn handler(_args: &[OpValue]) -> OpValue {
        OpValue::Void
    }
    assert_eq!(CONST_OP_TABLE.len(), 3);
    assert_eq!(CONST_OP_TABLE[0].name(), "op_mul");
    let masked = OpDecl::sync("masked", handler).with_mutable_buffer_mask(0b101);
    assert_eq!(masked.mutable_buffer_mask(), 0b101);
    assert_eq!(OpDecl::sync("plain", handler).mutable_buffer_mask(), 0);
}

#[test]
fn mutable_buffer_ops_mutate_views_in_place_and_reject_invalid_arguments() {
    let mut core = test_core(
        Extension::new("mutable")
            .op(op_mut_fill())
            .op(op_mut_swap())
            .op(op_mut_with_state())
            .op(op_mut_fill_then_error())
            .op(
                OpDecl::sync("op_grow_mutable_buffer", op_grow_mutable_buffer)
                    .with_mutable_buffer_mask(1),
            )
            .init_state(|state| {
                state.put(10_u8);
            }),
    );
    let fill = core.op_id("op_mut_fill").expect("fill id");
    assert_eq!(
        core.op_decl(fill).expect("fill decl").mutable_buffer_mask(),
        1
    );
    let swap = core.op_id("op_mut_swap").expect("swap id");
    assert_eq!(
        core.op_decl(swap).expect("swap decl").mutable_buffer_mask(),
        0b11
    );
    let state = core.op_id("op_mut_with_state").expect("state id");
    assert_eq!(
        core.op_decl(state)
            .expect("state decl")
            .mutable_buffer_mask(),
        1
    );
    let script = r#"
        const ops = __thinpack.ops;
        const eq = (actual, expected, name) => {
          if (actual !== expected) {
            throw new Error(`${name}: ${actual} !== ${expected}`);
          }
        };
        const bytes = (value) => Array.from(value).join(",");
        const err = (fn, name) => {
          try { fn(); } catch (error) {
            eq(error.name, name, "error name");
            return error;
          }
          throw new Error(`missing ${name}`);
        };

        const whole = new Uint8Array([1, 2, 3, 4]);
        eq(ops.op_mut_fill(whole, 7), 4, "fill count");
        eq(bytes(whole), "7,7,7,7", "whole mutation");

        const backing = new Uint8Array([1, 2, 3, 4, 5]);
        const view = backing.subarray(1, 4);
        eq(ops.op_mut_fill(view, 9), 3, "subarray count");
        eq(bytes(backing), "1,9,9,9,5", "subarray only");
        eq(bytes(view), "9,9,9", "subarray view");

        const dataviewBacking = new Uint8Array([5, 4, 3, 2, 1]);
        const dataview = new DataView(dataviewBacking.buffer, 2, 2);
        eq(ops.op_mut_fill(dataview, 6), 2, "dataview count");
        eq(bytes(dataviewBacking), "5,4,6,6,1", "dataview range");

        const clampedBacking = new Uint8Array([1, 1, 1, 1]);
        const clamped = new Uint8ClampedArray(clampedBacking.buffer, 1, 2);
        eq(ops.op_mut_fill(clamped, 8), 2, "clamped count");
        eq(bytes(clampedBacking), "1,8,8,1", "clamped range");

        const left = new Uint8Array([1, 2, 3]);
        const right = new Uint8Array([4, 5, 6, 7]);
        eq(ops.op_mut_swap(left, right), 3, "swap count");
        eq(bytes(left), "4,5,6", "swap left");
        eq(bytes(right), "1,2,3,7", "swap right");

        const stateBytes = new Uint8Array([0, 0, 0]);
        eq(ops.op_mut_with_state(stateBytes), 3, "state fill count");
        eq(bytes(stateBytes), "10,10,10", "state fill");

        const failBacking = new Uint8Array([1, 2, 3]);
        const failure = err(
          () => ops.op_mut_fill_then_error(failBacking, true),
          "RangeError",
        );
        eq(failure.message, "ERR_MUT\0failed", "partial failure message");
        eq(bytes(failBacking), "42,2,3", "partial mutation survives error");

        const okBacking = new Uint8Array([1]);
        eq(ops.op_mut_fill_then_error(okBacking, false), 1, "partial ok result");
        eq(bytes(okBacking), "42", "partial ok mutation");

        err(() => ops.op_mut_fill("bad", 1), "TypeError");
        err(() => ops.op_mut_fill(new ArrayBuffer(4), 1), "TypeError");
        err(() => ops.op_mut_fill({ length: 4 }, 1), "TypeError");
        err(() => ops.op_mut_fill(null, 1), "TypeError");

        const grownBacking = new Uint8Array([3, 4]);
        const growthError = err(
          () => ops.op_grow_mutable_buffer(grownBacking),
          "Error",
        );
        eq(
          String(growthError.message).includes("length changed"),
          true,
          "mutable length mismatch",
        );
        eq(bytes(grownBacking), "3,4", "length mismatch leaves view untouched");
        "ok";
    "#;
    assert_eq!(
        core.evaluate(script).expect("mutable buffer script"),
        OpValue::Text("ok".to_owned())
    );
}

#[test]
fn required_ops_and_const_and_attribute_combinations_work() {
    let mut core = test_core(
        Extension::new("required")
            .op(op_const_len())
            .op(op_required_sum())
            .op(op_required_len())
            .op(op_reentrant())
            .op(op_nofast()),
    );
    let script = r#"
        const ops = __thinpack.ops;
        const err = (fn, name, fragment) => {
          try { fn(); } catch (error) {
            if (error.name !== name) throw new Error(`name ${error.name}`);
            if (!String(error.message).includes(fragment)) {
              throw new Error(`message ${error.message}`);
            }
            return;
          }
          throw new Error(`missing ${name}`);
        };
        if (ops.op_const_len(new Uint8Array([1, 2, 3])) !== 3) {
          throw new Error("const fn");
        }
        if (ops.op_required_sum(2, 3) !== 5) throw new Error("required sum");
        err(() => ops.op_required_sum(2), "TypeError", "expected at least 2 arguments");
        err(() => ops.op_required_sum(), "TypeError", "expected at least 2 arguments");
        if (ops.op_required_len("abcd") !== 4) throw new Error("required len");
        err(() => ops.op_required_len(), "TypeError", "expected at least 1 arguments");
        if (ops.op_reentrant(4) !== 5) throw new Error("reentrant");
        if (ops.op_nofast(4) !== 8) throw new Error("nofast");
        "ok";
    "#;
    assert_eq!(
        core.evaluate(script).expect("required script"),
        OpValue::Text("ok".to_owned())
    );
}

#[test]
fn sync_errors_carry_structured_properties_and_snapshots() {
    let mut core = test_core(
        Extension::new("errors")
            .op(op_coded_error())
            .op(op_custom_error()),
    );
    let script = r#"
        const ops = __thinpack.ops;
        const capture = (fn) => {
          try { fn(); } catch (error) { return error; }
          return null;
        };
        const coded = capture(() => ops.op_coded_error(true));
        const keys = coded[Symbol.for("errorAdditionalPropertyKeys")];
        const classified = capture(() => ops.op_custom_error(true));
        const defaulted = capture(() => ops.op_custom_error(false));
        globalThis.syncErrorSummary = [
          coded !== null &&
            coded.name === "RangeError" &&
            coded.message === "ERR_TEST\0coded detail" &&
            coded.code === "ERR_TEST" &&
            coded.url === "file:///tmp/demo.js" &&
            coded.stack === "custom stack\n    at demo.js:1:1" &&
            Object.prototype.hasOwnProperty.call(coded, "code") &&
            Object.prototype.hasOwnProperty.call(coded, "url") &&
            Array.isArray(keys) && keys.join(",") === "code,url,stack",
          classified !== null &&
            classified instanceof TypeError &&
            classified.name === "TypeError" &&
            classified.message === "classified failure" &&
            classified.code === "ERR_CLASS" &&
            classified.url === "file:///class",
          defaulted !== null &&
            defaulted.name === "Error" &&
            defaulted.message === "default class failure" &&
            defaulted.code === undefined,
          ops.op_coded_error(false) === 7,
        ].join("|");
        "ok";
    "#;
    assert_eq!(
        core.evaluate(script).expect("sync error script"),
        OpValue::Text("ok".to_owned())
    );
    assert_eq!(
        core.evaluate("globalThis.syncErrorSummary")
            .expect("sync error summary"),
        OpValue::Text("true|true|true|true".to_owned())
    );

    let sync_error = core
        .evaluate("__thinpack.ops.op_coded_error(true)")
        .expect_err("uncaught op error");
    let exception = sync_error.exception().expect("structured exception");
    assert_eq!(exception.name, "RangeError");
    assert_eq!(exception.message, "ERR_TEST\0coded detail");
    assert_eq!(exception.property("code"), Some("ERR_TEST"));
    assert_eq!(exception.property("url"), Some("file:///tmp/demo.js"));
    assert_eq!(
        exception.property("stack"),
        Some("custom stack\n    at demo.js:1:1")
    );

    let js_error = core
        .evaluate(
            "(() => { const error = new Error('js boom'); error.code = 'E_JS'; throw error; })()",
        )
        .expect_err("uncaught JS error");
    let exception = js_error.exception().expect("JS exception snapshot");
    assert_eq!(exception.name, "Error");
    assert_eq!(exception.message, "js boom");
    assert_eq!(exception.property("code"), Some("E_JS"));

    let keyed_error = core
        .evaluate(
            r#"
            (() => {
              const error = new Error("keyed boom");
              error.code = "E_KEYED";
              error.url = "file:///keyed.js";
              error[Symbol.for("errorAdditionalPropertyKeys")] = ["code", "url"];
              throw error;
            })()
            "#,
        )
        .expect_err("uncaught keyed JS error");
    let exception = keyed_error
        .exception()
        .expect("keyed JS exception snapshot");
    assert_eq!(exception.property("code"), Some("E_KEYED"));
    assert_eq!(exception.property("url"), Some("file:///keyed.js"));
}

#[tokio::test(flavor = "current_thread")]
async fn async_rejections_carry_structured_properties_and_required_arity() {
    let mut core = test_core(
        Extension::new("async-errors")
            .op(op_async_required_sum())
            .op(op_coded_async_error()),
    );
    core.evaluate(
        r#"
        const ops = __thinpack.ops;
        const capture = async (fn) => {
          try { await fn(); } catch (error) { return error; }
          return null;
        };
        globalThis.asyncErrorResults = null;
        (async () => {
          const sum = await ops.op_async_required_sum(4, 5);
          const missing = await capture(() => ops.op_async_required_sum(4));
          const coded = await capture(() => ops.op_coded_async_error());
          globalThis.asyncErrorResults = [
            sum === 9,
            missing !== null &&
              missing.name === "TypeError" &&
              String(missing.message).includes("expected at least 2 arguments"),
            coded !== null &&
              coded.name === "TypeError" &&
              coded.message === "ERR_ASYNC\0async detail" &&
              coded.code === "ERR_ASYNC" &&
              coded.url === "file:///tmp/async.js" &&
              Object.prototype.hasOwnProperty.call(coded, "code"),
          ].join("|");
        })();
        "started";
        "#,
    )
    .expect("async error script");
    assert_eq!(
        core.evaluate("globalThis.asyncErrorResults")
            .expect("before loop"),
        OpValue::Null
    );
    let exit = tokio::time::timeout(Duration::from_secs(2), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    assert_eq!(
        core.evaluate("globalThis.asyncErrorResults")
            .expect("async error results"),
        OpValue::Text("true|true|true".to_owned())
    );

    core.evaluate("globalThis.unhandledCoded = __thinpack.ops.op_coded_async_error(); 0;")
        .expect("unhandled async error start");
    let exit = tokio::time::timeout(Duration::from_secs(2), core.run_until_idle())
        .await
        .expect("loop timed out")
        .expect("loop");
    assert_eq!(exit, LoopExit::Idle);
    let rejections = core.unhandled_rejections().expect("rejection snapshot");
    assert!(
        rejections.iter().any(|exception| {
            exception.name == "TypeError"
                && exception.message == "ERR_ASYNC\0async detail"
                && exception.property("code") == Some("ERR_ASYNC")
                && exception.property("url") == Some("file:///tmp/async.js")
        }),
        "async rejection snapshot lost structured properties: {rejections:?}"
    );
}

#[test]
fn serde_bridge_reads_buffer_views() {
    let runtime = Runtime::new().expect("runtime");
    let context = Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let value = ctx
            .eval::<thinpack_engine::rquickjs::Value<'_>, _>("new Uint8Array([1, 2, 3])")
            .expect("view");
        assert_eq!(
            from_serde_js::<Vec<u8>>(&ctx, &value).expect("vector"),
            vec![1, 2, 3]
        );
        assert_eq!(
            from_serde_js::<(u8, u8, u8)>(&ctx, &value).expect("tuple"),
            (1, 2, 3)
        );
        assert_eq!(
            from_serde_js::<JsBuffer>(&ctx, &value)
                .expect("byte buffer")
                .to_vec(),
            vec![1, 2, 3]
        );
        let dataview = ctx
            .eval::<thinpack_engine::rquickjs::Value<'_>, _>(
                "new DataView(new Uint8Array([9, 1, 9, 3]).buffer, 1, 3)",
            )
            .expect("dataview");
        assert_eq!(
            from_serde_js::<Vec<u8>>(&ctx, &dataview).expect("dataview vector"),
            vec![1, 9, 3]
        );
    });
}

#[test]
fn serde_bridge_supports_tagged_flattened_maps_external_enums_and_large_ints() {
    let runtime = Runtime::new().expect("runtime");
    let context = Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let flattened = Flattened::With {
            id: 7,
            detail: Detail {
                name: "a".into(),
                extra: Some(true),
            },
        };
        let value = to_serde_js(&ctx, &flattened).expect("flatten serialize");
        let op_value = js_value_to_op_value(value.clone()).expect("op value");
        let OpValue::Object(entries) = &op_value else {
            panic!("expected object, got {op_value:?}");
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
            from_serde_js::<Flattened>(&ctx, &value).expect("flatten deserialize"),
            flattened
        );
        let unit_tagged = to_serde_js(&ctx, &Flattened::None).expect("unit tagged");
        assert_eq!(
            js_value_to_op_value(unit_tagged).expect("op value"),
            OpValue::Object(vec![("kind".into(), OpValue::Text("none".into()))])
        );

        for (variant, expected) in [
            (External::Unit, OpValue::Text("unit".into())),
            (
                External::Newtype(JsBuffer::from(vec![1_u8, 2])),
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
            let value = to_serde_js(&ctx, &variant).expect("external serialize");
            assert_eq!(
                js_value_to_op_value(value.clone()).expect("op value"),
                expected,
                "variant {variant:?}"
            );
            assert_eq!(
                from_serde_js::<External>(&ctx, &value).expect("external deserialize"),
                variant
            );
        }

        let map = std::collections::BTreeMap::from([("a".to_owned(), 1_u32), ("b".to_owned(), 2)]);
        let value = to_serde_js(&ctx, &map).expect("map serialize");
        assert_eq!(
            js_value_to_op_value(value.clone()).expect("op value"),
            OpValue::Object(vec![
                ("a".into(), OpValue::Number(1.0)),
                ("b".into(), OpValue::Number(2.0)),
            ])
        );
        assert_eq!(
            from_serde_js::<std::collections::BTreeMap<String, u32>>(&ctx, &value)
                .expect("map deserialize"),
            map
        );

        let large = 9_007_199_254_740_992_i64;
        let large_js = to_serde_js(&ctx, &large).expect("large int");
        assert!(large_js.is_big_int());
        assert_eq!(
            from_serde_js::<i64>(&ctx, &large_js).expect("large int"),
            large
        );
        let null_js = to_serde_js(&ctx, &Option::<u32>::None).expect("none");
        assert!(null_js.is_null());
        let unit_js = to_serde_js(&ctx, &()).expect("unit");
        assert!(unit_js.is_null());
        assert_eq!(
            from_serde_js::<Option<u32>>(&ctx, &null_js).expect("none"),
            None
        );
        let void_js = op_value_to_js(&ctx, OpValue::Void).expect("void");
        assert_eq!(from_serde_js::<()>(&ctx, &void_js).expect("unit"), ());
    });
}

#[test]
fn serde_bridge_map_serializer_keeps_order_and_overwrites_duplicate_keys() {
    struct DuplicateKeys;

    impl Serialize for DuplicateKeys {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: thinpack_ops::serde::Serializer,
        {
            use thinpack_ops::serde::ser::SerializeMap;
            let mut map = serializer.serialize_map(Some(4))?;
            map.serialize_entry("first", &1_u32)?;
            map.serialize_entry("second", &2_u32)?;
            map.serialize_entry("first", &3_u32)?;
            map.serialize_entry("second", &4_u32)?;
            map.end()
        }
    }

    let runtime = Runtime::new().expect("runtime");
    let context = Context::full(&runtime).expect("context");
    context.with(|ctx| {
        let js = to_serde_js(&ctx, &DuplicateKeys).expect("duplicate keys");
        assert_eq!(
            js_value_to_op_value(js).expect("op value"),
            OpValue::Object(vec![
                ("first".into(), OpValue::Number(3.0)),
                ("second".into(), OpValue::Number(4.0)),
            ])
        );
    });
}

#[op2]
fn op_mut_copy_from(#[buffer] dst: &mut [u8], #[buffer] src: &[u8]) -> usize {
    let n = dst.len().min(src.len());
    dst[..n].copy_from_slice(&src[..n]);
    n
}

#[op2]
fn op_shared_pair(#[buffer] left: &[u8], #[buffer] right: &[u8]) -> usize {
    left.len() + right.len()
}

#[op2]
#[bigint]
fn op_bigint_u64(#[bigint] value: u64) -> u64 {
    value
}

#[op2]
#[string]
fn op_str_echo(#[string] borrowed: &str, #[string] owned: String) -> String {
    format!("{borrowed}|{owned}")
}

#[test]
fn overlapping_views_immutable_buffers_u64_bigints_and_invalid_utf8() {
    let mut core = test_core(
        Extension::new("c3-edge-cases")
            .op(op_mut_swap())
            .op(op_mut_copy_from())
            .op(op_shared_pair())
            .op(op_mut_fill())
            .op(op_bigint_u64())
            .op(op_str_echo()),
    );
    let script = r#"
        const ops = __thinpack.ops;
        const eq = (actual, expected, name) => {
          if (actual !== expected) throw new Error(`${name}: ${actual} !== ${expected}`);
        };
        const err = (fn, name, fragment) => {
          try { fn(); } catch (error) {
            eq(error.name, name, "error name");
            if (fragment && !String(error.message).includes(fragment)) {
              throw new Error(`missing fragment ${fragment} in ${error.message}`);
            }
            return;
          }
          throw new Error(`expected ${name}`);
        };

        const backing = new Uint8Array([1, 2, 3, 4, 5, 6]);
        // Overlapping &mut / &mut rejected.
        err(
          () => ops.op_mut_swap(backing.subarray(0, 4), backing.subarray(3, 6)),
          "TypeError",
          "overlapping ArrayBuffer views",
        );
        // Overlapping &mut / & rejected.
        err(
          () => ops.op_mut_copy_from(backing.subarray(1, 5), backing.subarray(0, 2)),
          "TypeError",
          "overlapping ArrayBuffer views",
        );
        // Overlapping & / & allowed.
        eq(ops.op_shared_pair(backing.subarray(0, 4), backing.subarray(2, 6)), 8, "shared overlap");
        // Non-overlapping &mut / & allowed.
        eq(ops.op_mut_copy_from(backing.subarray(3, 6), backing.subarray(0, 3)), 3, "disjoint copy");
        eq(Array.from(backing).join(","), "1,2,3,1,2,3", "disjoint result");
        // Empty views never overlap.
        eq(ops.op_mut_swap(backing.subarray(0, 0), backing.subarray(0, 4)), 0, "empty view");

        // Immutable ArrayBuffer view rejected for &mut [u8].
        const immutable = new Uint8Array(new Uint8Array([1, 2, 3]).buffer.transferToImmutable());
        err(() => ops.op_mut_fill(immutable, 9), "TypeError");

        // u64::MAX bigint roundtrip and range rejections.
        eq(ops.op_bigint_u64(18446744073709551615n), 18446744073709551615n, "u64 max");
        eq(ops.op_bigint_u64(0n), 0n, "u64 zero");
        err(() => ops.op_bigint_u64(-1n), "RangeError");
        err(() => ops.op_bigint_u64(18446744073709551616n), "RangeError");

        // Invalid UTF-8 (lone surrogate) falls back cleanly via wtf8_to_string.
        const lone = "a\uD800b";
        const echoed = ops.op_str_echo(lone, lone);
        eq(echoed, "a\uFFFDb|a\uFFFDb", "lone surrogate replacement");
        "ok";
    "#;
    assert_eq!(
        core.evaluate(script).expect("edge case script"),
        OpValue::Text("ok".to_owned())
    );
}

#[derive(Debug, Deserialize)]
#[serde(crate = "thinpack_ops::serde")]
struct ReentrantMeta {
    value: u32,
}

#[op2]
fn op_mut_then_serde(#[buffer] target: &mut [u8], #[serde] meta: ReentrantMeta) -> usize {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "test fixture stores low byte"
    )]
    target.fill(meta.value as u8);
    target.len()
}

#[op2]
fn op_stateful_with_serde(
    state: &mut OpState,
    #[serde] meta: ReentrantMeta,
) -> Result<u32, JsError> {
    let id = state
        .get::<ResourceIds>()
        .map(|ids| ids.counter)
        .ok_or_else(|| JsError::generic("missing ids"))?;
    let counter = state
        .get_resource_mut::<Counter>(id)
        .ok_or_else(|| JsError::generic("missing counter"))?;
    counter.value = counter.value.saturating_add(meta.value);
    Ok(counter.value)
}

#[test]
fn review_regressions_sab_shadowed_getters_and_reentrancy() {
    let mut core = RuntimeCore::new().expect("runtime creation");
    let counter_id = core.op_state_mut().insert_resource(Counter { value: 10 });
    core.op_state_mut().put(ResourceIds {
        counter: counter_id,
    });
    core.register_extension(
        Extension::new("review-regressions")
            .op(op_checksum())
            .op(op_mut_fill())
            .op(op_mut_then_serde())
            .op(op_counter_add())
            .op(op_stateful_with_serde()),
    )
    .expect("registration");

    let script = r#"
        const ops = __thinpack.ops;
        const eq = (actual, expected, name) => {
          if (actual !== expected) throw new Error(`${name}: ${actual} !== ${expected}`);
        };
        const err = (fn, name) => {
          try { fn(); } catch (error) {
            eq(error.name, name, "error name");
            return;
          }
          throw new Error(`expected ${name}`);
        };

        // 1. SharedArrayBuffer-backed Uint8Array / DataView rejected for &[u8] and &mut [u8].
        const sab = new SharedArrayBuffer(8);
        const sabU8 = new Uint8Array(sab);
        const sabDv = new DataView(sab);
        err(() => ops.op_checksum(sabU8), "TypeError");
        err(() => ops.op_mut_fill(sabU8, 1), "TypeError");
        err(() => ops.op_mut_fill(sabDv, 1), "TypeError");

        // 2. Shadowed byteLength / byteOffset / buffer getters are ignored.
        const ta = new Uint8Array([1, 2, 3]);
        Object.defineProperty(ta, "byteLength", {
          get() { throw new Error("shadowed typed array getter must not run"); },
        });
        eq(ops.op_checksum(ta), 6, "shadowed ta checksum");
        eq(ops.op_mut_fill(ta, 4), 3, "shadowed ta mut fill");
        eq(Array.from(ta).join(","), "4,4,4", "shadowed ta bytes");

        const dvBacking = new Uint8Array([9, 1, 2, 8]);
        const otherBacking = new Uint8Array([7, 7, 7, 7]);
        const dv = new DataView(dvBacking.buffer, 1, 2);
        Object.defineProperty(dv, "byteLength", {
          get() { throw new Error("shadowed dv byteLength must not run"); },
        });
        Object.defineProperty(dv, "byteOffset", {
          get() { throw new Error("shadowed dv byteOffset must not run"); },
        });
        Object.defineProperty(dv, "buffer", {
          get() { return otherBacking.buffer; },
        });
        eq(ops.op_mut_fill(dv, 5), 2, "shadowed dv mut fill");
        eq(Array.from(dvBacking).join(","), "9,5,5,8", "real dv backing mutated");
        eq(Array.from(otherBacking).join(","), "7,7,7,7", "spoofed buffer untouched");

        // 3. Re-entrant OpState access inside a #[serde] getter does not panic.
        const reentrantState = {
          get value() {
            ops.op_counter_add(5);
            return 7;
          },
        };
        eq(ops.op_stateful_with_serde(reentrantState), 22, "reentrant state op");

        // 4. Re-entrant ArrayBuffer.transfer / resize inside a #[serde] getter cannot UAF.
        const transferable = new ArrayBuffer(4);
        const transferView = new Uint8Array(transferable);
        const detachMeta = {
          get value() {
            transferable.transfer();
            return 9;
          },
        };
        err(() => ops.op_mut_then_serde(transferView, detachMeta), "TypeError");

        const resizable = new ArrayBuffer(8, { maxByteLength: 16 });
        const resizeView = new Uint8Array(resizable);
        const shrinkMeta = {
          get value() {
            resizable.resize(2);
            return 3;
          },
        };
        eq(ops.op_mut_then_serde(resizeView, shrinkMeta), 2, "resized live length");
        eq(Array.from(new Uint8Array(resizable)).join(","), "3,3", "resized bytes");

        "ok";
    "#;
    assert_eq!(
        core.evaluate(script).expect("review regression script"),
        OpValue::Text("ok".to_owned())
    );
}
