use std::{borrow::Cow, cell::RefCell, future::poll_fn, rc::Rc, sync::Arc};

use deno_error::JsErrorBox;
use deno_ops::op2;
use rquickjs::{Context, Ctx, Runtime, function::Func};
use thinpack_vfs::Vfs;

use crate::{
    Extension, FuturesUnorderedDriver, JsOpMapping, OpDriver, OpState, SharedState,
    resolve_op_result,
};

#[op2]
fn op_add(a: i32, b: i32) -> i32 {
    a + b
}

#[op2]
fn op_negate(value: f64) -> f64 {
    -value
}

#[op2]
fn op_flip(value: bool) -> bool {
    !value
}

#[op2(fast)]
fn op_fast_mul(value: u32, factor: u32) -> u32 {
    value * factor
}

#[op2]
#[string]
fn op_join(#[string] prefix: String, #[string] suffix: &str) -> String {
    format!("{prefix}:{suffix}")
}

#[op2]
fn op_option_scalar(value: Option<u32>) -> Option<u32> {
    value.map(|value| value + 1)
}

#[op2]
#[string]
fn op_option_string(#[string] value: Option<String>) -> Option<String> {
    value.map(|value| value.to_uppercase())
}

#[op2]
fn op_option_ref_len(#[string] value: Option<&str>) -> u32 {
    value.map_or(0, |value| value.len() as u32)
}

#[op2]
fn op_checked_div(a: i32, b: i32) -> Result<i32, JsErrorBox> {
    if b == 0 {
        Err(JsErrorBox::new("RangeError", "division by zero"))
    } else {
        Ok(a / b)
    }
}

#[op2]
fn op_fallible_void(ok: bool) -> Result<(), JsErrorBox> {
    if ok {
        Ok(())
    } else {
        Err(JsErrorBox::new("TypeError", "not ok"))
    }
}

#[op2]
#[string]
fn op_fallible_string(ok: bool) -> Result<String, JsErrorBox> {
    if ok {
        Ok(String::from("ok"))
    } else {
        Err(JsErrorBox::new("Error", "string failed"))
    }
}

#[op2]
#[buffer]
fn op_fallible_bytes(#[buffer] data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    if data.is_empty() {
        Err(JsErrorBox::new("RangeError", "empty buffer"))
    } else {
        Ok(data.to_vec())
    }
}

#[op2]
fn op_checksum(#[buffer] data: &[u8]) -> u32 {
    data.iter()
        .fold(0u32, |sum, &byte| sum.wrapping_add(u32::from(byte)))
}

#[op2]
fn op_zero(#[buffer] data: &mut [u8]) -> Result<(), JsErrorBox> {
    if data.is_empty() {
        return Err(JsErrorBox::new("RangeError", "empty buffer"));
    }
    data.fill(0);
    Ok(())
}

#[op2]
#[buffer]
fn op_echo_bytes(#[buffer] data: &[u8]) -> Vec<u8> {
    data.iter().map(|byte| byte.wrapping_add(1)).collect()
}

#[op2]
#[buffer]
fn op_box_bytes(#[buffer] data: &[u8]) -> Box<[u8]> {
    data.iter()
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[op2(async(lazy), fast)]
async fn op_async_flip(value: bool) -> bool {
    tokio::task::yield_now().await;
    !value
}

#[op2(async(lazy))]
async fn op_async_add(a: i32, b: i32) -> i32 {
    tokio::task::yield_now().await;
    a + b
}

#[op2(async(lazy))]
async fn op_async_div(a: i32, b: i32) -> Result<i32, JsErrorBox> {
    tokio::task::yield_now().await;
    if b == 0 {
        Err(JsErrorBox::new("RangeError", "division by zero"))
    } else {
        Ok(a / b)
    }
}

#[op2(async(lazy))]
#[string]
async fn op_async_greet(#[string] name: String) -> Result<String, JsErrorBox> {
    tokio::task::yield_now().await;
    Ok(format!("hello {name}"))
}

#[op2(async(lazy), fast)]
#[buffer]
async fn op_async_rotate(#[buffer(copy)] data: Vec<u8>) -> Result<Vec<u8>, JsErrorBox> {
    tokio::task::yield_now().await;
    if data.is_empty() {
        return Err(JsErrorBox::new("RangeError", "empty buffer"));
    }
    let mut data = data;
    data.rotate_left(1);
    Ok(data)
}

#[op2(async(lazy))]
#[buffer]
async fn op_async_box(#[buffer(copy)] data: Box<[u8]>) -> Box<[u8]> {
    tokio::task::yield_now().await;
    data.iter()
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[op2(async(lazy))]
async fn op_async_void(id: u32) -> Result<(), JsErrorBox> {
    tokio::task::yield_now().await;
    if id == 0 {
        Err(JsErrorBox::new("TypeError", "zero id"))
    } else {
        Ok(())
    }
}

#[op2(async(lazy))]
async fn op_async_state(state: Rc<RefCell<OpState>>, value: u32) -> Result<u32, JsErrorBox> {
    let _files = state.borrow().files.clone();
    tokio::task::yield_now().await;
    Ok(value + 1)
}

#[op2]
#[string]
fn op_cow_wrap(#[string] value: Cow<'_, str>) -> Cow<'_, str> {
    Cow::Owned(format!("<{value}>"))
}

#[op2]
#[string]
fn op_option_cow_wrap(#[string] value: Option<Cow<'_, str>>) -> Option<Cow<'_, str>> {
    value.map(|value| Cow::Owned(format!("<{value}>")))
}

#[op2]
#[bigint]
fn op_bigint_i64(#[bigint] value: i64) -> i64 {
    value
}

#[op2]
#[bigint]
fn op_bigint_u64(#[bigint] value: u64) -> u64 {
    value
}

#[op2]
#[bigint]
fn op_bigint_isize(#[bigint] value: isize) -> isize {
    value
}

#[op2]
#[bigint]
fn op_bigint_usize(#[bigint] value: usize) -> usize {
    value
}

#[op2]
#[bigint]
fn op_bigint_checked_neg(#[bigint] value: i64) -> Result<i64, JsErrorBox> {
    value
        .checked_neg()
        .ok_or_else(|| JsErrorBox::new("RangeError", "cannot negate"))
}

#[op2]
fn op_arraybuffer_checksum(#[arraybuffer] data: &[u8]) -> u32 {
    data.iter()
        .fold(0u32, |sum, &byte| sum.wrapping_add(u32::from(byte)))
}

#[op2]
fn op_arraybuffer_zero(#[arraybuffer] data: &mut [u8]) -> Result<(), JsErrorBox> {
    if data.is_empty() {
        return Err(JsErrorBox::new("RangeError", "empty buffer"));
    }
    data.fill(0);
    Ok(())
}

#[op2]
#[arraybuffer]
fn op_arraybuffer_echo(#[arraybuffer(copy)] data: Vec<u8>) -> Vec<u8> {
    data.iter().map(|byte| byte.wrapping_add(1)).collect()
}

#[op2]
#[arraybuffer]
fn op_arraybuffer_box(#[arraybuffer(copy)] data: Box<[u8]>) -> Box<[u8]> {
    data.iter()
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[op2]
fn op_any_checksum(#[anybuffer] data: &[u8]) -> u32 {
    data.iter()
        .fold(0u32, |sum, &byte| sum.wrapping_add(u32::from(byte)))
}

#[op2]
fn op_any_zero(#[anybuffer] data: &mut [u8]) -> Result<(), JsErrorBox> {
    if data.is_empty() {
        return Err(JsErrorBox::new("RangeError", "empty buffer"));
    }
    data.fill(0);
    Ok(())
}

#[op2]
#[anybuffer]
fn op_any_echo(#[anybuffer(copy)] data: Vec<u8>) -> Vec<u8> {
    data.iter().map(|byte| byte.wrapping_add(1)).collect()
}

#[op2]
#[anybuffer]
fn op_any_box(#[anybuffer(copy)] data: Box<[u8]>) -> Box<[u8]> {
    data.iter()
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[op2]
#[anybuffer]
fn op_option_any_bytes(#[anybuffer(copy)] data: Option<Vec<u8>>) -> Option<Vec<u8>> {
    data.map(|mut data| {
        data.reverse();
        data
    })
}

#[op2]
#[buffer]
fn op_option_bytes(#[buffer(copy)] data: Option<Vec<u8>>) -> Option<Vec<u8>> {
    data.map(|mut data| {
        data.reverse();
        data
    })
}

#[op2]
#[buffer]
fn op_option_box_bytes(#[buffer(copy)] data: Option<Box<[u8]>>) -> Option<Box<[u8]>> {
    data.map(|data| {
        data.iter()
            .rev()
            .copied()
            .collect::<Vec<_>>()
            .into_boxed_slice()
    })
}

#[op2]
fn op_option_slice_len(#[buffer] data: Option<&[u8]>) -> u32 {
    data.map_or(0, |data| data.len() as u32)
}

#[op2]
#[arraybuffer]
fn op_option_arraybuffer(#[arraybuffer(copy)] data: Option<Vec<u8>>) -> Option<Vec<u8>> {
    data.map(|mut data| {
        data.reverse();
        data
    })
}

#[op2]
fn op_u32_sum(#[buffer] data: &[u32]) -> u32 {
    data.iter()
        .fold(0u32, |sum, &value| sum.wrapping_add(value))
}

#[op2]
fn op_u32_swap(#[buffer] data: &mut [u32]) -> Result<(), JsErrorBox> {
    if data.is_empty() {
        return Err(JsErrorBox::new("RangeError", "empty buffer"));
    }
    let last = data.len() - 1;
    data.swap(0, last);
    Ok(())
}

#[op2]
#[buffer]
fn op_u32_double(#[buffer(copy)] data: Vec<u32>) -> Vec<u32> {
    data.into_iter()
        .map(|value| value.wrapping_mul(2))
        .collect()
}

#[op2]
#[buffer]
fn op_u32_box(#[buffer(copy)] data: Box<[u32]>) -> Box<[u32]> {
    data.iter()
        .rev()
        .copied()
        .collect::<Vec<_>>()
        .into_boxed_slice()
}

#[op2(async(lazy))]
#[string]
async fn op_async_cow_wrap(#[string] value: Cow<'_, str>) -> Result<Cow<'_, str>, JsErrorBox> {
    tokio::task::yield_now().await;
    Ok(Cow::Owned(format!("<{value}>")))
}

#[op2(async(lazy))]
#[string]
async fn op_async_option_cow_wrap(#[string] value: Option<Cow<'_, str>>) -> Option<Cow<'_, str>> {
    tokio::task::yield_now().await;
    value.map(|value| Cow::Owned(format!("<{value}>")))
}

#[op2(async(lazy))]
#[string]
async fn op_async_ref_str(#[string] value: &str) -> String {
    tokio::task::yield_now().await;
    format!("{}:{value}", value.len())
}

#[op2(async(lazy))]
#[string]
async fn op_async_option_string(#[string] value: Option<String>) -> Option<String> {
    tokio::task::yield_now().await;
    value.map(|value| format!("s:{value}"))
}

#[op2(async(lazy))]
#[string]
async fn op_async_option_ref_str(#[string] value: Option<&str>) -> Option<String> {
    tokio::task::yield_now().await;
    value.map(|value| format!("r:{value}"))
}

#[op2(async(lazy))]
#[bigint]
async fn op_async_bigint_i64(#[bigint] value: i64) -> Result<i64, JsErrorBox> {
    tokio::task::yield_now().await;
    if value < 0 {
        Err(JsErrorBox::new("RangeError", "negative bigint"))
    } else {
        Ok(value + 1)
    }
}

#[op2(async(lazy))]
#[bigint]
async fn op_async_bigint_u64(#[bigint] value: u64) -> u64 {
    tokio::task::yield_now().await;
    value + 1
}

#[op2(async(lazy))]
#[bigint]
async fn op_async_bigint_isize(#[bigint] value: isize) -> isize {
    tokio::task::yield_now().await;
    value
}

#[op2(async(lazy))]
#[bigint]
async fn op_async_bigint_usize(#[bigint] value: usize) -> usize {
    tokio::task::yield_now().await;
    value
}

#[op2(async(lazy))]
#[arraybuffer]
async fn op_async_arraybuffer_rotate(
    #[arraybuffer(copy)] mut data: Vec<u8>,
) -> Result<Vec<u8>, JsErrorBox> {
    tokio::task::yield_now().await;
    if data.is_empty() {
        return Err(JsErrorBox::new("RangeError", "empty buffer"));
    }
    data.rotate_left(1);
    Ok(data)
}

#[op2(async(lazy))]
#[anybuffer]
async fn op_async_any_echo(#[anybuffer(copy)] data: Vec<u8>) -> Vec<u8> {
    tokio::task::yield_now().await;
    data.iter().map(|byte| byte.wrapping_add(1)).collect()
}

#[op2(async(lazy))]
#[buffer]
async fn op_async_option_bytes(#[buffer(copy)] data: Option<Vec<u8>>) -> Option<Vec<u8>> {
    tokio::task::yield_now().await;
    data.map(|mut data| {
        data.reverse();
        data
    })
}

#[op2(async(lazy))]
#[arraybuffer]
async fn op_async_option_arraybuffer(
    #[arraybuffer(copy)] data: Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    tokio::task::yield_now().await;
    data.map(|mut data| {
        data.reverse();
        data
    })
}

#[op2(async(lazy))]
#[anybuffer]
async fn op_async_option_any_bytes(#[anybuffer(copy)] data: Option<Vec<u8>>) -> Option<Vec<u8>> {
    tokio::task::yield_now().await;
    data.map(|mut data| {
        data.reverse();
        data
    })
}

#[op2(async(lazy))]
async fn op_async_u32_sum(#[buffer(copy)] data: Vec<u32>) -> u32 {
    tokio::task::yield_now().await;
    data.iter()
        .fold(0u32, |sum, &value| sum.wrapping_add(value))
}

extension!(
    test_ops,
    ops = [
        op_add,
        op_negate,
        op_flip,
        op_fast_mul,
        op_join,
        op_option_scalar,
        op_option_string,
        op_option_ref_len,
        op_checked_div,
        op_fallible_void,
        op_fallible_string,
        op_fallible_bytes,
        op_checksum,
        op_zero,
        op_echo_bytes,
        op_box_bytes,
        op_cow_wrap,
        op_option_cow_wrap,
        op_bigint_i64,
        op_bigint_u64,
        op_bigint_isize,
        op_bigint_usize,
        op_bigint_checked_neg,
        op_arraybuffer_checksum,
        op_arraybuffer_zero,
        op_arraybuffer_echo,
        op_arraybuffer_box,
        op_any_checksum,
        op_any_zero,
        op_any_echo,
        op_any_box,
        op_option_any_bytes,
        op_option_bytes,
        op_option_box_bytes,
        op_option_slice_len,
        op_option_arraybuffer,
        op_u32_sum,
        op_u32_swap,
        op_u32_double,
        op_u32_box,
        op_async_flip,
        op_async_add,
        op_async_div,
        op_async_greet,
        op_async_rotate,
        op_async_box,
        op_async_void,
        op_async_state,
        op_async_cow_wrap,
        op_async_option_cow_wrap,
        op_async_ref_str,
        op_async_option_string,
        op_async_option_ref_str,
        op_async_bigint_i64,
        op_async_bigint_u64,
        op_async_bigint_isize,
        op_async_bigint_usize,
        op_async_arraybuffer_rotate,
        op_async_any_echo,
        op_async_option_bytes,
        op_async_option_arraybuffer,
        op_async_option_any_bytes,
        op_async_u32_sum
    ]
);

fn empty_vfs() -> Arc<Vfs> {
    let manifest = thinpack_pack::Manifest {
        entry: String::new(),
        capabilities: Vec::new(),
        conditions: Vec::new(),
        template: thinpack_pack::Template {
            version: String::from("0.0.0"),
            backend: thinpack_pack::Backend::QuickJs,
            capabilities_hash: 0,
        },
        files: Vec::new(),
        formats: Vec::new(),
        assets: Vec::new(),
    };
    let payload =
        thinpack_pack::assemble(&manifest, &[], thinpack_pack::Compression::None).unwrap();
    let pack = thinpack_pack::Pack::read(&payload).unwrap();
    Arc::new(Vfs::from_shared(Arc::new(pack)).unwrap())
}

struct TestEnv {
    _runtime: Runtime,
    context: Context,
    driver: Rc<FuturesUnorderedDriver<JsOpMapping>>,
    _state: SharedState,
}

impl TestEnv {
    fn new(extensions: &[&Extension]) -> Self {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        let driver = Rc::new(FuturesUnorderedDriver::<JsOpMapping>::default());
        let state = Rc::new(RefCell::new(OpState {
            files: empty_vfs(),
            children: Arc::default(),
            driver: driver.clone(),
        }));
        context
            .with(|ctx| -> rquickjs::Result<()> {
                ctx.eval::<(), _>(
                    r#"
            globalThis.Deno = { core: { ops: {} } };
            globalThis.global = globalThis;
            globalThis.process = {
              platform: "linux",
              version: "v26.13.1",
              versions: { node: "26.13.1" },
              env: {},
            };
            Error.captureStackTrace ??= () => {};
          "#,
                )?;
                ctx.eval::<(), _>(include_str!("00_primordials.js"))?;
                ctx.eval::<(), _>(include_str!("00_infra.js"))?;
                let count = driver.clone();
                ctx.globals()
                    .set("pendingOps", Func::from(move || count.len()))?;
                Extension::install(ctx.clone(), state.clone(), extensions)
            })
            .unwrap();
        Self {
            _runtime: runtime,
            context,
            driver,
            _state: state,
        }
    }

    fn eval(&self, source: &str) {
        self.context.with(|ctx| {
            if let Err(error) = ctx.eval::<(), _>(source) {
                let value = ctx.catch();
                let message: Option<String> = value
                    .as_object()
                    .and_then(|object| object.get::<_, String>("message").ok());
                panic!("JavaScript evaluation failed: {error:?}: {message:?}");
            }
        });
    }
}

fn drain_jobs(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    ctx.drain_jobs().map_err(|error| {
        let _ = error.into_value(ctx);
        rquickjs::Error::Exception
    })
}

async fn settle_ops(env: &TestEnv) {
    loop {
        env.context.with(|ctx| drain_jobs(&ctx)).unwrap();
        if env.driver.len() == 0 {
            break;
        }
        let (promise_id, _, result) = poll_fn(|cx| env.driver.poll_ready(cx)).await;
        env.context
            .with(|ctx| resolve_op_result(&ctx, promise_id, result))
            .unwrap();
    }
    env.context.with(|ctx| drain_jobs(&ctx)).unwrap();
}

#[test]
fn sync_scalars_strings_and_options() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    env.eval(
        r#"
      const ops = Deno.core.ops;
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      check("add", ops.op_add(20, 22), 42);
      check("negate", ops.op_negate(1.5), -1.5);
      check("flip", ops.op_flip(true), false);
      check("fast mul", ops.op_fast_mul(6, 7), 42);
      check("join", ops.op_join("left", "right"), "left:right");
      check("option some", ops.op_option_scalar(5), 6);
      check("option none", ops.op_option_scalar(undefined), undefined);
      check("option null", ops.op_option_scalar(null), undefined);
      check("option string some", ops.op_option_string("hello"), "HELLO");
      check("option string none", ops.op_option_string(undefined), undefined);
      check("option ref some", ops.op_option_ref_len("abcd"), 4);
      check("option ref none", ops.op_option_ref_len(undefined), 0);
      check("add length", ops.op_add.length, 2);
      check("join length", ops.op_join.length, 2);
    "#,
    );
}

#[test]
fn sync_results_and_buffers() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    env.eval(
        r#"
      const ops = Deno.core.ops;
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      const errorOf = (fn) => {
        try {
          fn();
          throw new Error("expected an exception");
        } catch (error) {
          return error;
        }
      };

      check("div ok", ops.op_checked_div(30, 5), 6);
      const divError = errorOf(() => ops.op_checked_div(1, 0));
      check("div name", divError.name, "RangeError");
      check("div message", divError.message, "division by zero");
      if (!(divError instanceof RangeError)) throw new Error("div class");

      check("void ok", ops.op_fallible_void(true), undefined);
      const voidError = errorOf(() => ops.op_fallible_void(false));
      check("void name", voidError.name, "TypeError");
      check("void message", voidError.message, "not ok");

      check("string ok", ops.op_fallible_string(true), "ok");
      const stringError = errorOf(() => ops.op_fallible_string(false));
      check("string name", stringError.name, "Error");
      check("string message", stringError.message, "string failed");

      const bytes = ops.op_fallible_bytes(new Uint8Array([9, 8]));
      if (!(bytes instanceof Uint8Array)) throw new Error("fallible bytes type");
      check("fallible bytes", Array.from(bytes).join(","), "9,8");
      const bytesError = errorOf(() => ops.op_fallible_bytes(new Uint8Array()));
      check("bytes name", bytesError.name, "RangeError");

      const source = new Uint8Array([1, 2, 3, 4]);
      check("checksum", ops.op_checksum(source), 10);
      const echoed = ops.op_echo_bytes(source);
      if (!(echoed instanceof Uint8Array)) throw new Error("echo type");
      check("echo bytes", Array.from(echoed).join(","), "2,3,4,5");
      check("source untouched", Array.from(source).join(","), "1,2,3,4");

      const boxed = ops.op_box_bytes(source);
      if (!(boxed instanceof Uint8Array)) throw new Error("box type");
      check("box bytes", Array.from(boxed).join(","), "4,3,2,1");

      const mutable = new Uint8Array([5, 6, 7]);
      check("zero void", ops.op_zero(mutable), undefined);
      check("zero bytes", Array.from(mutable).join(","), "0,0,0");
      const zeroError = errorOf(() => ops.op_zero(new Uint8Array()));
      check("zero error", zeroError.name, "RangeError");
    "#,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_lazy_results_buffers_and_fast_flag() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    env.eval(
        r#"
      globalThis.asyncResults = [];
      globalThis.asyncErrors = [];
      globalThis.pending = 0;
      const ops = Deno.core.ops;
      const record = (promise, label) => {
        pending += 1;
        promise.then(
          (value) => {
            asyncResults.push([label, value]);
            pending -= 1;
          },
          (error) => {
            asyncErrors.push([label, [error.name, error.message]]);
            pending -= 1;
          },
        );
      };
      const input = new Uint8Array([1, 2, 3, 4]);
      const rotated = ops.op_async_rotate(input);
      input[0] = 99;
      record(ops.op_async_flip(false), "flip");
      record(ops.op_async_add(20, 22), "add");
      record(ops.op_async_div(88, 4), "div_ok");
      record(ops.op_async_div(1, 0), "div_err");
      record(ops.op_async_greet("world"), "greet_ok");
      record(ops.op_async_greet(null), "greet_arg_error");
      record(rotated, "rotate");
      record(ops.op_async_rotate(new Uint8Array()), "rotate_err");
      record(ops.op_async_box(new Uint8Array([5, 6, 7])), "box");
      record(ops.op_async_void(1), "void_ok");
      record(ops.op_async_void(0), "void_err");
      record(ops.op_async_state(41), "state");
      if (pendingOps() !== 11) {
        throw new Error(`unexpected pending ops: ${pendingOps()}`);
      }
    "#,
    );
    settle_ops(&env).await;
    env.eval(
        r#"
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      if (pending !== 0) throw new Error(`unsettled: ${pending}`);
      const results = Object.fromEntries(asyncResults);
      const errors = Object.fromEntries(asyncErrors);
      check("flip", results.flip, true);
      check("add", results.add, 42);
      check("div ok", results.div_ok, 22);
      check("greet ok", results.greet_ok, "hello world");
      check("rotate type", results.rotate instanceof Uint8Array, true);
      check("rotate bytes", Array.from(results.rotate).join(","), "2,3,4,1");
      check("box type", results.box instanceof Uint8Array, true);
      check("box bytes", Array.from(results.box).join(","), "7,6,5");
      check("void ok", results.void_ok, undefined);
      check("state", results.state, 42);
      check("div err name", errors.div_err[0], "RangeError");
      check("div err message", errors.div_err[1], "division by zero");
      check("greet arg name", errors.greet_arg_error[0], "TypeError");
      check("rotate err name", errors.rotate_err[0], "RangeError");
      check("rotate err message", errors.rotate_err[1], "empty buffer");
      check("void err name", errors.void_err[0], "TypeError");
      check("void err message", errors.void_err[1], "zero id");
      if (pendingOps() !== 0) throw new Error("driver not drained");
    "#,
    );
}

#[test]
fn sync_cow_strings() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    env.eval(
        r#"
      const ops = Deno.core.ops;
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      const errorOf = (fn) => {
        try {
          fn();
          throw new Error("expected an exception");
        } catch (error) {
          return error;
        }
      };
      check("cow", ops.op_cow_wrap("héllo"), "<héllo>");
      check("option cow some", ops.op_option_cow_wrap("x"), "<x>");
      check("option cow undefined", ops.op_option_cow_wrap(undefined), undefined);
      check("option cow null", ops.op_option_cow_wrap(null), undefined);
      const typeError = errorOf(() => ops.op_cow_wrap(123));
      check("cow type", typeError.name, "TypeError");
    "#,
    );
}

#[test]
fn sync_bigint_integers() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    env.eval(
        r#"
      const ops = Deno.core.ops;
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      const errorOf = (fn) => {
        try {
          fn();
          throw new Error("expected an exception");
        } catch (error) {
          return error;
        }
      };
      check("i64 pos", ops.op_bigint_i64(42n), 42n);
      check("i64 neg", ops.op_bigint_i64(-42n), -42n);
      check("i64 min", ops.op_bigint_i64(-9223372036854775808n), -9223372036854775808n);
      check("i64 max", ops.op_bigint_i64(9223372036854775807n), 9223372036854775807n);
      check("u64 max", ops.op_bigint_u64(18446744073709551615n), 18446744073709551615n);
      check("isize", ops.op_bigint_isize(-7n), -7n);
      check("usize max", ops.op_bigint_usize(18446744073709551615n), 18446744073709551615n);

      check("i64 number type", errorOf(() => ops.op_bigint_i64(1)).name, "TypeError");
      check("i64 string type", errorOf(() => ops.op_bigint_i64("1")).name, "TypeError");
      check("i64 high range", errorOf(() => ops.op_bigint_i64(9223372036854775808n)).name, "RangeError");
      check("i64 low range", errorOf(() => ops.op_bigint_i64(-9223372036854775809n)).name, "RangeError");
      check("u64 negative range", errorOf(() => ops.op_bigint_u64(-1n)).name, "RangeError");
      check("u64 high range", errorOf(() => ops.op_bigint_u64(18446744073709551616n)).name, "RangeError");

      check("fallible neg", ops.op_bigint_checked_neg(5n), -5n);
      const negError = errorOf(() => ops.op_bigint_checked_neg(-9223372036854775808n));
      check("fallible neg name", negError.name, "RangeError");
      check("fallible neg message", negError.message, "cannot negate");
    "#,
    );
}

#[test]
fn sync_buffer_sources_and_options() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    env.eval(
        r#"
      const ops = Deno.core.ops;
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      const errorOf = (fn) => {
        try {
          fn();
          throw new Error("expected an exception");
        } catch (error) {
          return error;
        }
      };
      const bytesOf = (value) => Array.from(new Uint8Array(value)).join(",");

      const arrayBuffer = new Uint8Array([1, 2, 3, 4]).buffer;
      check("arraybuffer checksum", ops.op_arraybuffer_checksum(arrayBuffer), 10);
      check(
        "arraybuffer rejects view",
        errorOf(() => ops.op_arraybuffer_checksum(new Uint8Array([1, 2]))).name,
        "TypeError",
      );
      check("arraybuffer zero void", ops.op_arraybuffer_zero(arrayBuffer), undefined);
      check("arraybuffer zero bytes", bytesOf(arrayBuffer), "0,0,0,0");
      const detached = new ArrayBuffer(2);
      detached.transfer(0);
      check(
        "arraybuffer detached",
        errorOf(() => ops.op_arraybuffer_checksum(detached)).name,
        "TypeError",
      );
      check(
        "any detached",
        errorOf(() => ops.op_any_checksum(detached)).name,
        "TypeError",
      );
      const echoedAb = ops.op_arraybuffer_echo(new Uint8Array([5, 6]).buffer);
      if (!(echoedAb instanceof ArrayBuffer)) throw new Error("arraybuffer echo type");
      check("arraybuffer echo bytes", bytesOf(echoedAb), "6,7");
      const boxedAb = ops.op_arraybuffer_box(new Uint8Array([1, 2, 3]).buffer);
      if (!(boxedAb instanceof ArrayBuffer)) throw new Error("arraybuffer box type");
      check("arraybuffer box bytes", bytesOf(boxedAb), "3,2,1");

      const backing = new Uint8Array([10, 20, 30, 40, 50, 60]);
      const dataView = new DataView(backing.buffer, 1, 4);
      check("any dataview checksum", ops.op_any_checksum(dataView), 140);
      check("any arraybuffer checksum", ops.op_any_checksum(new Uint8Array([1, 2, 3]).buffer), 6);
      check(
        "any subarray checksum",
        ops.op_any_checksum(new Uint8Array([0, 1, 2, 3, 0]).subarray(1, 4)),
        6,
      );
      check("any typed array bytes", ops.op_any_checksum(new Uint16Array([0x0102])), 3);
      check(
        "any type error",
        errorOf(() => ops.op_any_checksum({})).name,
        "TypeError",
      );
      check("any zero void", ops.op_any_zero(dataView), undefined);
      check("any zero view", bytesOf(backing), "10,0,0,0,0,60");
      const anyCopied = ops.op_any_echo(dataView);
      if (!(anyCopied instanceof Uint8Array)) throw new Error("any echo type");
      check("any echo bytes", bytesOf(anyCopied), "1,1,1,1");
      const copyBacking = new Uint8Array([1, 2, 3]);
      const anyViewCopy = ops.op_any_echo(new DataView(copyBacking.buffer, 1, 2));
      check("any copy bytes", bytesOf(anyViewCopy), "3,4");
      check("any copy source", bytesOf(copyBacking), "1,2,3");
      const anyBox = ops.op_any_box(new DataView(new Uint8Array([1, 2, 3]).buffer));
      if (!(anyBox instanceof Uint8Array)) throw new Error("any box type");
      check("any box bytes", bytesOf(anyBox), "3,2,1");
      const optionAny = ops.op_option_any_bytes(new DataView(new Uint8Array([4, 5]).buffer));
      if (!(optionAny instanceof Uint8Array)) throw new Error("option any type");
      check("option any bytes", bytesOf(optionAny), "5,4");
      check("option any undefined", ops.op_option_any_bytes(undefined), undefined);

      const optionBytes = ops.op_option_bytes(new Uint8Array([1, 2, 3]));
      if (!(optionBytes instanceof Uint8Array)) throw new Error("option bytes type");
      check("option bytes", bytesOf(optionBytes), "3,2,1");
      check("option bytes undefined", ops.op_option_bytes(undefined), undefined);
      check("option bytes null", ops.op_option_bytes(null), undefined);
      const optionBox = ops.op_option_box_bytes(new Uint8Array([1, 2, 3]));
      if (!(optionBox instanceof Uint8Array)) throw new Error("option box type");
      check("option box bytes", bytesOf(optionBox), "3,2,1");
      check("option box null", ops.op_option_box_bytes(null), undefined);
      check(
        "option bytes type error",
        errorOf(() => ops.op_option_bytes("nope")).name,
        "TypeError",
      );
      check("option slice some", ops.op_option_slice_len(new Uint8Array([1, 2, 3])), 3);
      check("option slice undefined", ops.op_option_slice_len(undefined), 0);
      check("option slice null", ops.op_option_slice_len(null), 0);
      const optionAb = ops.op_option_arraybuffer(new Uint8Array([8, 9, 10]).buffer);
      if (!(optionAb instanceof ArrayBuffer)) throw new Error("option arraybuffer type");
      check("option arraybuffer bytes", bytesOf(optionAb), "10,9,8");
      check("option arraybuffer null", ops.op_option_arraybuffer(null), undefined);

      check("u32 sum", ops.op_u32_sum(new Uint32Array([1, 2, 3])), 6);
      check("u32 subarray", ops.op_u32_sum(new Uint32Array([9, 1, 2, 3, 9]).subarray(1, 4)), 6);
      const swap = new Uint32Array([1, 2, 3]);
      check("u32 swap void", ops.op_u32_swap(swap), undefined);
      check("u32 swapped", Array.from(swap).join(","), "3,2,1");
      check(
        "u32 rejects u8",
        errorOf(() => ops.op_u32_sum(new Uint8Array([1, 2]))).name,
        "TypeError",
      );
      const doubled = ops.op_u32_double(new Uint32Array([1, 2, 3]));
      if (!(doubled instanceof Uint32Array)) throw new Error("u32 double type");
      check("u32 double", Array.from(doubled).join(","), "2,4,6");
      const boxedU32 = ops.op_u32_box(new Uint32Array([1, 2, 3]));
      if (!(boxedU32 instanceof Uint32Array)) throw new Error("u32 box type");
      check("u32 box", Array.from(boxedU32).join(","), "3,2,1");
    "#,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_lazy_cow_buffers_bigint_and_options() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    env.eval(
        r#"
      globalThis.asyncResults = [];
      globalThis.asyncErrors = [];
      globalThis.pending = 0;
      const ops = Deno.core.ops;
      const record = (promise, label) => {
        pending += 1;
        promise.then(
          (value) => {
            asyncResults.push([label, value]);
            pending -= 1;
          },
          (error) => {
            asyncErrors.push([label, [error.name, error.message]]);
            pending -= 1;
          },
        );
      };

      record(ops.op_async_cow_wrap("hé"), "cow");
      record(ops.op_async_option_cow_wrap("x"), "option_cow");
      record(ops.op_async_option_cow_wrap(undefined), "option_cow_undefined");
      record(ops.op_async_option_cow_wrap(null), "option_cow_null");
      record(ops.op_async_ref_str("hello"), "ref_str");
      record(ops.op_async_ref_str(null), "ref_str_error");
      record(ops.op_async_option_string("abc"), "option_string");
      record(ops.op_async_option_string(undefined), "option_string_undefined");
      record(ops.op_async_option_ref_str("xyz"), "option_ref");
      record(ops.op_async_option_ref_str(null), "option_ref_null");

      record(ops.op_async_bigint_i64(41n), "bigint_i64");
      record(ops.op_async_bigint_i64(-1n), "bigint_i64_error");
      record(ops.op_async_bigint_i64(1), "bigint_type_error");
      record(ops.op_async_bigint_i64(9223372036854775808n), "bigint_range_error");
      record(ops.op_async_bigint_u64(18446744073709551614n), "bigint_u64");
      record(ops.op_async_bigint_isize(-9n), "bigint_isize");
      record(ops.op_async_bigint_usize(18446744073709551615n), "bigint_usize");

      const abSource = new Uint8Array([1, 2, 3, 4]).buffer;
      const abPromise = ops.op_async_arraybuffer_rotate(abSource);
      new Uint8Array(abSource)[0] = 99;
      record(abPromise, "ab_rotate");
      record(ops.op_async_arraybuffer_rotate(new Uint8Array().buffer), "ab_rotate_error");
      record(ops.op_async_arraybuffer_rotate(new Uint8Array([1])), "ab_type_error");

      const anyBacking = new Uint8Array([0, 1, 2, 3, 4, 0]);
      const anyPromise = ops.op_async_any_echo(new DataView(anyBacking.buffer, 1, 3));
      anyBacking[2] = 99;
      record(anyPromise, "any_echo");

      record(ops.op_async_option_bytes(undefined), "option_bytes_undefined");
      record(ops.op_async_option_bytes(null), "option_bytes_null");
      record(ops.op_async_option_bytes(new Uint8Array([7, 8])), "option_bytes");
      record(ops.op_async_option_arraybuffer(undefined), "option_ab_undefined");
      record(
        ops.op_async_option_arraybuffer(new Uint8Array([7, 8]).buffer),
        "option_ab",
      );
      record(ops.op_async_option_any_bytes(undefined), "option_any_undefined");
      record(
        ops.op_async_option_any_bytes(new DataView(new Uint8Array([7, 8]).buffer)),
        "option_any",
      );
      record(ops.op_async_u32_sum(new Uint32Array([1, 2, 3])), "u32_sum");

      if (pendingOps() !== 25) {
        throw new Error(`unexpected pending ops: ${pendingOps()}`);
      }
    "#,
    );
    settle_ops(&env).await;
    env.eval(
        r#"
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      const bytesOf = (value) => Array.from(new Uint8Array(value)).join(",");
      if (pending !== 0) throw new Error(`unsettled: ${pending}`);
      const results = Object.fromEntries(asyncResults);
      const errors = Object.fromEntries(asyncErrors);
      check("cow", results.cow, "<hé>");
      check("option cow", results.option_cow, "<x>");
      check("option cow undefined", results.option_cow_undefined, undefined);
      check("option cow null", results.option_cow_null, undefined);
      check("ref str", results.ref_str, "5:hello");
      check("option string", results.option_string, "s:abc");
      check("option string undefined", results.option_string_undefined, undefined);
      check("option ref", results.option_ref, "r:xyz");
      check("option ref null", results.option_ref_null, undefined);
      check("bigint i64", results.bigint_i64, 42n);
      check("bigint u64", results.bigint_u64, 18446744073709551615n);
      check("bigint isize", results.bigint_isize, -9n);
      check("bigint usize", results.bigint_usize, 18446744073709551615n);
      if (!(results.ab_rotate instanceof ArrayBuffer)) throw new Error("ab rotate type");
      check("ab rotate bytes", bytesOf(results.ab_rotate), "2,3,4,1");
      if (!(results.any_echo instanceof Uint8Array)) throw new Error("any echo type");
      check("any echo bytes", bytesOf(results.any_echo), "2,3,4");
      check("option bytes undefined", results.option_bytes_undefined, undefined);
      check("option bytes null", results.option_bytes_null, undefined);
      check("option bytes type", results.option_bytes instanceof Uint8Array, true);
      check("option bytes", bytesOf(results.option_bytes), "8,7");
      check("option ab undefined", results.option_ab_undefined, undefined);
      if (!(results.option_ab instanceof ArrayBuffer)) throw new Error("option ab type");
      check("option ab bytes", bytesOf(results.option_ab), "8,7");
      check("option any undefined", results.option_any_undefined, undefined);
      if (!(results.option_any instanceof Uint8Array)) throw new Error("option any type");
      check("option any bytes", bytesOf(results.option_any), "8,7");
      check("u32 sum", results.u32_sum, 6);

      check("ref str error", errors.ref_str_error[0], "TypeError");
      check("bigint runtime error name", errors.bigint_i64_error[0], "RangeError");
      check("bigint runtime error message", errors.bigint_i64_error[1], "negative bigint");
      check("bigint type error", errors.bigint_type_error[0], "TypeError");
      check("bigint range error", errors.bigint_range_error[0], "RangeError");
      check("ab rotate error name", errors.ab_rotate_error[0], "RangeError");
      check("ab rotate error message", errors.ab_rotate_error[1], "empty buffer");
      check("ab type error", errors.ab_type_error[0], "TypeError");
      if (pendingOps() !== 0) throw new Error("driver not drained");
    "#,
    );
}
