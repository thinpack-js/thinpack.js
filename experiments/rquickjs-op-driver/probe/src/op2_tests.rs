use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    future::poll_fn,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use deno_error::JsErrorBox;
use deno_ops::op2;
use rquickjs::{Context, Ctx, Function, Object, Runtime, function::Func};
use thinpack_vfs::Vfs;

use crate::{
    Extension, FuturesUnorderedDriver, JsOpMapping, OpDriver, OpState, SharedState,
    install_op_cancellation, pending_op_count, resolve_op_result, submit_lazy,
    submit_lazy_infallible,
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

struct HoldHook {
    started: tokio::sync::oneshot::Sender<()>,
    dropped: Rc<Cell<bool>>,
}

thread_local! {
    static HOLD_HOOK: RefCell<Option<HoldHook>> = const { RefCell::new(None) };
    static GATE_RECEIVER: RefCell<Option<tokio::sync::oneshot::Receiver<u32>>> = const { RefCell::new(None) };
}

struct DropFlag(Rc<Cell<bool>>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

fn register_hold_hook() -> (tokio::sync::oneshot::Receiver<()>, Rc<Cell<bool>>) {
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let dropped = Rc::new(Cell::new(false));
    HOLD_HOOK.with(|slot| {
        let previous = slot.replace(Some(HoldHook {
            started,
            dropped: dropped.clone(),
        }));
        assert!(previous.is_none(), "hold hook already registered");
    });
    (started_rx, dropped)
}

fn start_hold_op() -> Option<DropFlag> {
    HOLD_HOOK.with(|slot| slot.borrow_mut().take()).map(|hook| {
        let _ = hook.started.send(());
        DropFlag(hook.dropped)
    })
}

fn install_gate_receiver() -> tokio::sync::oneshot::Sender<u32> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    GATE_RECEIVER.with(|slot| {
        assert!(
            slot.replace(Some(receiver)).is_none(),
            "gate receiver already registered"
        );
    });
    sender
}

#[op2(async(lazy))]
async fn op_async_hold(ms: u32) -> u32 {
    let _guard = start_hold_op();
    tokio::time::sleep(Duration::from_millis(u64::from(ms))).await;
    ms
}

#[op2(async(lazy))]
async fn op_async_hold_checked(ms: u32, ok: bool) -> Result<u32, JsErrorBox> {
    let _guard = start_hold_op();
    tokio::time::sleep(Duration::from_millis(u64::from(ms))).await;
    if ok {
        Ok(ms)
    } else {
        Err(JsErrorBox::new("RangeError", "hold failed"))
    }
}

#[op2(async(lazy))]
async fn op_async_sleep(ms: u32) -> u32 {
    tokio::time::sleep(Duration::from_millis(u64::from(ms))).await;
    ms
}

#[op2(async(lazy))]
async fn op_async_sleep_checked(ms: u32, ok: bool) -> Result<u32, JsErrorBox> {
    tokio::time::sleep(Duration::from_millis(u64::from(ms))).await;
    if ok {
        Ok(ms)
    } else {
        Err(JsErrorBox::new("RangeError", "sleep failed"))
    }
}

#[op2(async(lazy))]
async fn op_async_wait_gate() -> u32 {
    let receiver = GATE_RECEIVER.with(|slot| slot.borrow_mut().take());
    receiver.expect("gate receiver").await.expect("gate sender")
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
        op_async_u32_sum,
        op_async_hold,
        op_async_hold_checked,
        op_async_sleep,
        op_async_sleep_checked,
        op_async_wait_gate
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
    state: SharedState,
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
            pending_ops: Default::default(),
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
                install_op_cancellation(&ctx, &state)?;
                let count_state = state.clone();
                ctx.globals().set(
                    "pendingOps",
                    Func::from(move || pending_op_count(&count_state)),
                )?;
                Extension::install(ctx.clone(), state.clone(), extensions)
            })
            .unwrap();
        Self {
            _runtime: runtime,
            context,
            driver,
            state,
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

    fn eval_value<T: for<'js> rquickjs::FromJs<'js>>(&self, source: &str) -> T {
        self.context.with(|ctx| ctx.eval(source)).unwrap()
    }

    fn install_async_op(&self, name: &'static str, callback: impl Fn(i32) + 'static) {
        self.context
            .with(|ctx| -> rquickjs::Result<()> {
                let core: Object = ctx.eval("Deno.core")?;
                let ops: Object = core.get("ops")?;
                let stub: Function = core.get("setUpAsyncStub")?;
                let original = Function::new(ctx.clone(), move |promise_id: i32| {
                    callback(promise_id);
                    Ok::<_, rquickjs::Error>(())
                })?
                .with_length(1);
                let wrapped: Function = stub.call((name, original))?;
                ops.set(name, wrapped)?;
                Ok(())
            })
            .unwrap();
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
            .with(|ctx| resolve_op_result(&ctx, &env.state, promise_id, result))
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

#[tokio::test(flavor = "current_thread")]
async fn async_lazy_cancel_before_poll_drops_futures() {
    struct Guard(Rc<Cell<bool>>);

    impl Drop for Guard {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }

    let env = TestEnv::new(&[&test_ops::EXTENSION]);

    let fallible_dropped = Rc::new(Cell::new(false));
    let fallible_guard = Rc::new(RefCell::new(Some(Guard(fallible_dropped.clone()))));
    let state = env.state.clone();
    let guard = fallible_guard.clone();
    env.install_async_op("op_async_capture_fallible", move |promise_id| {
        let guard = guard
            .borrow_mut()
            .take()
            .expect("fallible guard taken once");
        let future = async move {
            let _guard = guard;
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok::<u32, JsErrorBox>(1)
        };
        submit_lazy(&state, 0, promise_id, future);
    });

    let infallible_dropped = Rc::new(Cell::new(false));
    let infallible_guard = Rc::new(RefCell::new(Some(Guard(infallible_dropped.clone()))));
    let state = env.state.clone();
    let guard = infallible_guard.clone();
    env.install_async_op("op_async_capture_infallible", move |promise_id| {
        let guard = guard
            .borrow_mut()
            .take()
            .expect("infallible guard taken once");
        let future = async move {
            let _guard = guard;
            tokio::time::sleep(Duration::from_secs(60)).await;
            2u32
        };
        submit_lazy_infallible(&state, 0, promise_id, future);
    });

    env.eval(
        r#"
      globalThis.beforePollErrors = [];
      globalThis.beforePollArgError = undefined;
      const ops = Deno.core.ops;
      const fallible = ops.op_async_capture_fallible();
      const infallible = ops.op_async_capture_infallible();
      globalThis.beforePollFallibleId = fallible[Deno.core.promiseIdSymbol];
      globalThis.beforePollInfallibleId = infallible[Deno.core.promiseIdSymbol];
      fallible.then(
        () => { throw new Error("cancelled fallible op resolved"); },
        (error) => { beforePollErrors.push(["fallible", error.name, error.message]); },
      );
      infallible.then(
        () => { throw new Error("cancelled infallible op resolved"); },
        (error) => { beforePollErrors.push(["infallible", error.name, error.message]); },
      );
      if (pendingOps() !== 2) throw new Error(`expected two pending ops, got ${pendingOps()}`);
      if (Deno.core.cancelOpPromise({}) !== false) throw new Error("unknown object cancel");
      if (Deno.core.cancelOpPromise(Promise.resolve()) !== false) throw new Error("plain promise cancel");
      if (Deno.core.cancelOpPromise(null) !== false) throw new Error("null cancel");
      if (Deno.core.cancelOpPromise(fallible) !== true) throw new Error("fallible cancel");
      if (Deno.core.cancelOpPromise(fallible) !== false) throw new Error("fallible double cancel");
      if (Deno.core.cancelOpPromise(infallible) !== true) throw new Error("infallible cancel");
      if (Deno.core.cancelOpPromise(infallible) !== false) throw new Error("infallible double cancel");
      if (pendingOps() !== 0) throw new Error(`cancelled ops still pending: ${pendingOps()}`);
      const argError = ops.op_async_greet(null);
      globalThis.beforePollArgPromise = argError;
      if (pendingOps() !== 0) throw new Error("argument error entered driver");
      if (Deno.core.cancelOpPromise(argError) !== false) throw new Error("pre-submission cancel");
      argError.then(
        () => { throw new Error("argument error resolved"); },
        (error) => { beforePollArgError = [error.name, error.message]; },
      );
    "#,
    );

    assert!(
        fallible_dropped.get(),
        "fallible future should drop synchronously on cancel"
    );
    assert!(
        infallible_dropped.get(),
        "infallible future should drop synchronously on cancel"
    );

    settle_ops(&env).await;

    env.eval(
        r#"
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      check("fallible id", beforePollFallibleId, 0);
      check("infallible id", beforePollInfallibleId, 1);
      check("error count", beforePollErrors.length, 2);
      const byLabel = Object.fromEntries(beforePollErrors.map(([label, ...rest]) => [label, rest]));
      check("fallible name", byLabel.fallible[0], "AbortError");
      check("fallible message", byLabel.fallible[1], "The operation was aborted");
      check("infallible name", byLabel.infallible[0], "AbortError");
      check("infallible message", byLabel.infallible[1], "The operation was aborted");
      check("arg error name", beforePollArgError[0], "TypeError");
      check("pending after settle", pendingOps(), 0);
      check("settled cancel", Deno.core.cancelOpPromise(beforePollArgPromise), false);
    "#,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_lazy_cancel_after_poll_drops_future_and_settles_siblings() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    let (started_rx, dropped) = register_hold_hook();
    env.eval(
        r#"
      globalThis.afterPollResults = {};
      globalThis.afterPollErrors = {};
      const ops = Deno.core.ops;
      const hold = ops.op_async_hold(60000);
      globalThis.afterPollHold = hold;
      globalThis.afterPollHoldId = hold[Deno.core.promiseIdSymbol];
      hold.then(
        () => { afterPollErrors.hold = ["resolved", ""]; },
        (error) => { afterPollErrors.hold = [error.name, error.message]; },
      );
      const quick = ops.op_async_sleep(1);
      globalThis.afterPollQuick = quick;
      globalThis.afterPollQuickId = quick[Deno.core.promiseIdSymbol];
      quick.then(
        (value) => { afterPollResults.quick = value; },
        (error) => { afterPollErrors.quick = [error.name, error.message]; },
      );
      const failing = ops.op_async_sleep_checked(1, false);
      globalThis.afterPollFailing = failing;
      globalThis.afterPollFailingId = failing[Deno.core.promiseIdSymbol];
      failing.then(
        (value) => { afterPollResults.failing = value; },
        (error) => { afterPollErrors.failing = [error.name, error.message]; },
      );
      if (pendingOps() !== 3) throw new Error(`expected three pending ops, got ${pendingOps()}`);
    "#,
    );

    started_rx.await.unwrap();
    assert!(!dropped.get(), "hold future must stay alive while pending");
    env.eval(
        r#"
      if (Deno.core.cancelOpPromise(afterPollHold) !== true) throw new Error("cancel after poll");
      if (Deno.core.cancelOpPromise(afterPollHold) !== false) throw new Error("double cancel after poll");
      if (pendingOps() !== 2) throw new Error(`siblings should stay pending: ${pendingOps()}`);
    "#,
    );
    assert!(
        dropped.get(),
        "polled hold future should drop synchronously on cancel"
    );

    settle_ops(&env).await;

    env.eval(
        r#"
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      check("hold id", afterPollHoldId, 0);
      check("quick id", afterPollQuickId, 1);
      check("failing id", afterPollFailingId, 2);
      check("hold name", afterPollErrors.hold?.[0], "AbortError");
      check("hold message", afterPollErrors.hold?.[1], "The operation was aborted");
      check("hold did not resolve", afterPollResults.hold, undefined);
      check("quick result", afterPollResults.quick, 1);
      check("failing name", afterPollErrors.failing?.[0], "RangeError");
      check("failing message", afterPollErrors.failing?.[1], "sleep failed");
      check("pending", pendingOps(), 0);
      check("settled quick cancel", Deno.core.cancelOpPromise(afterPollQuick), false);
      check("settled failing cancel", Deno.core.cancelOpPromise(afterPollFailing), false);
    "#,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn async_lazy_cancel_after_poll_fallible() {
    let env = TestEnv::new(&[&test_ops::EXTENSION]);
    let (started_rx, dropped) = register_hold_hook();
    env.eval(
        r#"
      globalThis.fallibleHoldError = undefined;
      const hold = Deno.core.ops.op_async_hold_checked(60000, false);
      globalThis.fallibleHold = hold;
      globalThis.fallibleHoldId = hold[Deno.core.promiseIdSymbol];
      hold.then(
        () => { fallibleHoldError = ["resolved", ""]; },
        (error) => { fallibleHoldError = [error.name, error.message]; },
      );
      if (pendingOps() !== 1) throw new Error(`expected one pending op, got ${pendingOps()}`);
    "#,
    );

    started_rx.await.unwrap();
    assert!(
        !dropped.get(),
        "fallible hold future must stay alive while pending"
    );
    env.eval(
        r#"
      if (Deno.core.cancelOpPromise(fallibleHold) !== true) throw new Error("cancel fallible");
      if (Deno.core.cancelOpPromise(fallibleHold) !== false) throw new Error("double cancel fallible");
      if (pendingOps() !== 0) throw new Error(`cancelled fallible op still pending: ${pendingOps()}`);
    "#,
    );
    assert!(
        dropped.get(),
        "polled fallible hold future should drop synchronously on cancel"
    );

    settle_ops(&env).await;

    env.eval(
        r#"
      const check = (label, actual, expected) => {
        if (!Object.is(actual, expected)) {
          throw new Error(`${label}: ${actual} !== ${expected}`);
        }
      };
      check("fallible id", fallibleHoldId, 0);
      check("fallible name", fallibleHoldError?.[0], "AbortError");
      check("fallible message", fallibleHoldError?.[1], "The operation was aborted");
      check("pending", pendingOps(), 0);
      check("settled fallible cancel", Deno.core.cancelOpPromise(fallibleHold), false);
    "#,
    );
}

#[derive(Debug)]
struct CancelWorkerReport {
    hold_id: i32,
    quick_id: i32,
    hold_error: (String, String),
    quick_value: u32,
    dropped: bool,
}

#[derive(Debug)]
struct ResultWorkerReport {
    gate_id: i32,
    quick_id: i32,
    gate_value: u32,
    quick_value: u32,
}

#[test]
fn isolated_workers_cancel_and_complete_concurrently() {
    let (w1_started_tx, w1_started_rx) = std::sync::mpsc::channel::<i32>();
    let (w1_cancel_tx, w1_cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let (w1_cancelled_tx, w1_cancelled_rx) = std::sync::mpsc::channel::<()>();
    let (w2_ready_tx, w2_ready_rx) =
        std::sync::mpsc::channel::<tokio::sync::oneshot::Sender<u32>>();

    let cancel_worker = std::thread::spawn(move || -> CancelWorkerReport {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let env = TestEnv::new(&[&test_ops::EXTENSION]);
            let (started_rx, dropped) = register_hold_hook();
            env.eval(
                r#"
              globalThis.workerHoldError = undefined;
              const hold = Deno.core.ops.op_async_hold(60000);
              globalThis.workerHold = hold;
              globalThis.workerHoldId = hold[Deno.core.promiseIdSymbol];
              hold.then(
                () => { workerHoldError = ["resolved", ""]; },
                (error) => { workerHoldError = [error.name, error.message]; },
              );
              if (pendingOps() !== 1) throw new Error("worker hold not pending");
            "#,
            );
            started_rx.await.unwrap();
            let hold_id: i32 = env.eval_value("workerHoldId");
            w1_started_tx.send(hold_id).unwrap();
            w1_cancel_rx.await.unwrap();
            env.eval(
                r#"
              globalThis.workerQuickValue = undefined;
              if (Deno.core.cancelOpPromise(workerHold) !== true) throw new Error("worker cancel");
              if (Deno.core.cancelOpPromise(workerHold) !== false) throw new Error("worker double cancel");
              if (pendingOps() !== 0) throw new Error("worker hold still pending");
              const quick = Deno.core.ops.op_async_sleep(2);
              globalThis.workerQuick = quick;
              globalThis.workerQuickId = quick[Deno.core.promiseIdSymbol];
              quick.then(
                (value) => { workerQuickValue = value; },
                (error) => { throw new Error(`worker quick failed: ${error}`); },
              );
              if (pendingOps() !== 1) throw new Error("worker quick not pending");
            "#,
            );
            assert!(dropped.get(), "worker hold future should drop on cancel");
            w1_cancelled_tx.send(()).unwrap();
            settle_ops(&env).await;
            env.eval(
                r#"
              if (workerHoldError?.[0] !== "AbortError") throw new Error("worker error name");
              if (workerHoldError?.[1] !== "The operation was aborted") throw new Error("worker error message");
              if (workerQuickValue !== 2) throw new Error("worker quick result");
              if (pendingOps() !== 0) throw new Error("worker driver not drained");
              if (Deno.core.cancelOpPromise(workerHold) !== false) throw new Error("worker settled cancel");
            "#,
            );
            let quick_id: i32 = env.eval_value("workerQuickId");
            let quick_value: u32 = env.eval_value("workerQuickValue");
            let hold_error_name: String = env.eval_value("workerHoldError[0]");
            let hold_error_message: String = env.eval_value("workerHoldError[1]");
            CancelWorkerReport {
                hold_id,
                quick_id,
                hold_error: (hold_error_name, hold_error_message),
                quick_value,
                dropped: dropped.get(),
            }
        })
    });

    let result_worker = std::thread::spawn(move || -> ResultWorkerReport {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let gate_tx = install_gate_receiver();
            let env = TestEnv::new(&[&test_ops::EXTENSION]);
            env.eval(
                r#"
              globalThis.workerGateValue = undefined;
              globalThis.workerResultQuickValue = undefined;
              const gate = Deno.core.ops.op_async_wait_gate();
              globalThis.workerGate = gate;
              globalThis.workerGateId = gate[Deno.core.promiseIdSymbol];
              gate.then(
                (value) => { workerGateValue = value; },
                (error) => { throw new Error(`worker gate failed: ${error}`); },
              );
              const quick = Deno.core.ops.op_async_sleep(2);
              globalThis.workerResultQuick = quick;
              globalThis.workerResultQuickId = quick[Deno.core.promiseIdSymbol];
              quick.then(
                (value) => { workerResultQuickValue = value; },
                (error) => { throw new Error(`worker result quick failed: ${error}`); },
              );
              if (pendingOps() !== 2) throw new Error("worker result ops not pending");
            "#,
            );
            w2_ready_tx.send(gate_tx).unwrap();
            settle_ops(&env).await;
            env.eval(
                r#"
              if (workerGateValue !== 77) throw new Error("worker gate result");
              if (workerResultQuickValue !== 2) throw new Error("worker result quick");
              if (pendingOps() !== 0) throw new Error("worker result driver not drained");
            "#,
            );
            let gate_id: i32 = env.eval_value("workerGateId");
            let quick_id: i32 = env.eval_value("workerResultQuickId");
            let gate_value: u32 = env.eval_value("workerGateValue");
            let quick_value: u32 = env.eval_value("workerResultQuickValue");
            ResultWorkerReport {
                gate_id,
                quick_id,
                gate_value,
                quick_value,
            }
        })
    });

    let hold_id = w1_started_rx.recv().unwrap();
    let gate_tx = w2_ready_rx.recv().unwrap();
    assert_eq!(hold_id, 0, "first promise id in cancel worker");
    w1_cancel_tx.send(()).unwrap();
    w1_cancelled_rx.recv().unwrap();
    gate_tx.send(77).unwrap();

    let cancel_report = cancel_worker.join().unwrap();
    let result_report = result_worker.join().unwrap();

    assert_eq!(cancel_report.hold_id, 0);
    assert_eq!(cancel_report.quick_id, 1);
    assert_eq!(
        cancel_report.hold_error,
        (
            String::from("AbortError"),
            String::from("The operation was aborted"),
        )
    );
    assert_eq!(cancel_report.quick_value, 2);
    assert!(cancel_report.dropped);
    assert_eq!(result_report.gate_id, 0);
    assert_eq!(result_report.quick_id, 1);
    assert_eq!(result_report.gate_value, 77);
    assert_eq!(result_report.quick_value, 2);
}
