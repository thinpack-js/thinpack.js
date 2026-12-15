use std::{cell::RefCell, future::poll_fn, rc::Rc, sync::Arc};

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
    data
        .iter()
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
    data
        .iter()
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
    data
        .iter()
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
async fn op_async_state(
    state: Rc<RefCell<OpState>>,
    value: u32,
) -> Result<u32, JsErrorBox> {
    let _files = state.borrow().files.clone();
    tokio::task::yield_now().await;
    Ok(value + 1)
}

extension!(test_ops, ops = [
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
    op_async_flip,
    op_async_add,
    op_async_div,
    op_async_greet,
    op_async_rotate,
    op_async_box,
    op_async_void,
    op_async_state
]);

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
                ctx
                    .globals()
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
        self
            .context
            .with(|ctx| {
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
        env
            .context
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
