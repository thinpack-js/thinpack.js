#![allow(dead_code, unused_imports)]
mod arena;
mod crypto;
mod os;

mod builtin_sources;
mod fs_host;
mod js_literal;
mod named_exports;
mod package;
mod public_fs;
mod reactor;
mod reactor_tokio;
mod url_ops;
mod virtual_mount;
mod web_timeout;
use reactor_tokio::TokioReactor;
use std::{task::Poll, time::Duration};
use web_timeout::UserTimer;
mod op2_support;
mod op_cancel;
mod op_driver;

use deno_error::{JsErrorBox, JsErrorClass};
use deno_ops::op2;
use op_driver::op_results::{OpMappingContextLifetime, UnmappedResult};
use op_driver::{FuturesUnorderedDriver, OpDriver, OpMappingContext, OpResult, OpScheduling};
use rquickjs::{Context, Ctx, Function, Module, Runtime, TypedArray, function::Func};
use std::{
    cell::RefCell,
    convert::Infallible,
    future::{Future, poll_fn},
    rc::Rc,
};

type OpId = u16;
type PromiseId = i32;
type SharedState = Rc<RefCell<OpState>>;

struct OpState {
    files: Arc<Vfs>,
    children: Arc<child::ChildTable>,
    driver: Rc<FuturesUnorderedDriver<JsOpMapping>>,
    pending_ops: op_cancel::PendingLazyOps,
}

struct OpDecl {
    name: &'static str,
    is_async: bool,
    install: for<'js> fn(Ctx<'js>, SharedState, OpId) -> rquickjs::Result<Function<'js>>,
}

struct Extension {
    ops: &'static [OpDecl],
}

impl Extension {
    fn install(
        ctx: Ctx<'_>,
        state: SharedState,
        extensions: &[&Extension],
    ) -> rquickjs::Result<()> {
        let core: Object = ctx.eval("__thinpack")?;
        let ops: Object = core.get("ops")?;
        let stub: Function = core.get("setUpAsyncStub")?;
        for (id, op) in extensions
            .iter()
            .flat_map(|extension| extension.ops)
            .enumerate()
        {
            let callback = (op.install)(ctx.clone(), state.clone(), id as OpId)?;
            let callback = if op.is_async {
                stub.call::<_, Function>((op.name, callback))?
            } else {
                callback
            };
            ops.set(op.name, callback)?;
        }
        Ok(())
    }
}

macro_rules! extension {
    ($name:ident, ops = [$($op:ident),+]) => {
        mod $name {
            use super::*;
            pub(super) const EXTENSION: Extension = Extension { ops: &[$($op()),+] };
        }
    };
}

#[cfg(test)]
mod module_tests;
#[cfg(test)]
mod node_api_tests;
#[cfg(test)]
mod op2_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod timer_tests;

mod child;

fn submit_cancellable_async<T, F>(
    state: &SharedState,
    scheduling: OpScheduling,
    op: OpId,
    id: PromiseId,
    future: F,
    finish: impl FnOnce(Option<F::Output>) -> Result<T, JsErrorBox> + 'static,
) -> Option<Result<OpValue, JsErrorBox>>
where
    T: Into<OpValue> + 'static,
    F: Future + 'static,
{
    let (future, handle) = op_cancel::cancellable(future);
    let future = async move {
        let output = future.await;
        finish(output)
    };
    let immediate =
        state
            .borrow()
            .driver
            .submit_op_fallible_scheduling(scheduling, op, id, future, |value| Ok(value.into()));
    if immediate.is_none() {
        state.borrow_mut().pending_ops.register(id, handle);
    }
    immediate.map(|result| result.map(Into::into))
}

fn submit_op<T: Into<OpValue> + 'static>(
    state: &SharedState,
    scheduling: OpScheduling,
    op: OpId,
    id: PromiseId,
    future: impl Future<Output = Result<T, JsErrorBox>> + 'static,
) -> Option<Result<OpValue, JsErrorBox>> {
    submit_cancellable_async(state, scheduling, op, id, future, |output| match output {
        Some(result) => result,
        None => Err(op_cancel::abort_error()),
    })
}

fn submit_op_infallible<T: Into<OpValue> + 'static>(
    state: &SharedState,
    scheduling: OpScheduling,
    op: OpId,
    id: PromiseId,
    future: impl Future<Output = T> + 'static,
) -> Option<Result<OpValue, JsErrorBox>> {
    submit_cancellable_async(state, scheduling, op, id, future, |output| match output {
        Some(value) => Ok(value),
        None => Err(op_cancel::abort_error()),
    })
}

fn submit_lazy<T: Into<OpValue> + 'static>(
    state: &SharedState,
    op: OpId,
    id: PromiseId,
    future: impl Future<Output = Result<T, JsErrorBox>> + 'static,
) {
    let immediate = submit_op(state, OpScheduling::Lazy, op, id, future);
    debug_assert!(immediate.is_none());
}

fn submit_lazy_infallible<T: Into<OpValue> + 'static>(
    state: &SharedState,
    op: OpId,
    id: PromiseId,
    future: impl Future<Output = T> + 'static,
) {
    let immediate = submit_op_infallible(state, OpScheduling::Lazy, op, id, future);
    debug_assert!(immediate.is_none());
}

fn cancel_pending_op(state: &SharedState, promise_id: PromiseId) -> bool {
    let handle = state.borrow().pending_ops.get(promise_id);
    handle.is_some_and(|handle| handle.cancel())
}

fn pending_op_count(state: &SharedState) -> usize {
    state.borrow().pending_ops.active_len()
}

fn install_op_cancellation(ctx: &Ctx<'_>, state: &SharedState) -> rquickjs::Result<()> {
    let core: Object = ctx.eval("__thinpack")?;
    let cancel_state = state.clone();
    core.set(
        "__cancelOpPromiseById",
        Func::from(move |promise_id: i32| cancel_pending_op(&cancel_state, promise_id)),
    )?;
    Ok(())
}

#[op2(async(lazy))]
#[buffer]
async fn op_fs_read_file_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    _flags: i32,
) -> Result<Vec<u8>, JsErrorBox> {
    let files = state.borrow().files.clone();
    if Path::new(&path).starts_with(thinpack_vfs::ROOT) {
        return files
            .read(&path)
            .ok_or_else(|| JsErrorBox::new("FsError", "-2"));
    }
    tokio::fs::read(path).await.map_err(|err| {
        JsErrorBox::new(
            "FsError",
            err.raw_os_error()
                .map_or_else(|| err.to_string(), |n| (-n).to_string()),
        )
    })
}

async fn stat_async(state: &SharedState, path: String, follow: bool) -> Result<String, JsErrorBox> {
    if let Some(stat) = public_fs::virtual_stats(&state.borrow().files, &path) {
        return Ok(stat);
    }
    let meta = if follow {
        tokio::fs::metadata(path).await
    } else {
        tokio::fs::symlink_metadata(path).await
    };
    meta.map(|metadata| public_fs::encode_stats(&metadata))
        .map_err(|err| JsErrorBox::new("FsError", (-err.raw_os_error().unwrap_or(5)).to_string()))
}

#[op2(async(lazy), fast)]
#[string]
async fn op_fs_stat_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<String, JsErrorBox> {
    stat_async(&state, path, true).await
}

#[op2(async(lazy), fast)]
#[string]
async fn op_fs_lstat_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<String, JsErrorBox> {
    stat_async(&state, path, false).await
}

extension!(
    fs,
    ops = [op_fs_read_file_async, op_fs_stat_async, op_fs_lstat_async]
);

enum Turn<T> {
    Timer,
    Op(T),
    Check,
}

trait OpTypedArrayElement: Sized + 'static {
    fn into_op_typed_array(values: Vec<Self>) -> OpTypedArray;
    fn into_js<'js>(ctx: &Ctx<'js>, values: Vec<Self>) -> rquickjs::Result<Value<'js>>;
}

macro_rules! define_op_typed_arrays {
    ($($variant:ident($ty:ty)),+ $(,)?) => {
        enum OpTypedArray {
            $($variant(Vec<$ty>),)+
        }

        impl OpTypedArray {
            fn from_values<T: OpTypedArrayElement>(values: Vec<T>) -> Self {
                T::into_op_typed_array(values)
            }

            fn into_js<'js>(self, ctx: &Ctx<'js>) -> rquickjs::Result<Value<'js>> {
                match self {
                    $(Self::$variant(values) => <$ty as OpTypedArrayElement>::into_js(ctx, values),)+
                }
            }
        }

        $(
            impl OpTypedArrayElement for $ty {
                fn into_op_typed_array(values: Vec<Self>) -> OpTypedArray {
                    OpTypedArray::$variant(values)
                }

                fn into_js<'js>(ctx: &Ctx<'js>, values: Vec<Self>) -> rquickjs::Result<Value<'js>> {
                    TypedArray::<$ty>::new(ctx.clone(), values)
                        .map(|array| array.into_value())
                }
            }
        )+
    };
}

define_op_typed_arrays!(
    I8(i8),
    U8(u8),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
);

enum OpValue {
    TypedArray(OpTypedArray),
    ArrayBuffer(Vec<u8>),
    Text(String),
    Bool(bool),
    Number(f64),
    BigIntSigned(i64),
    BigIntUnsigned(u64),
    Void,
    Error(JsErrorBox),
}
impl OpValue {
    fn typed_array<T: OpTypedArrayElement>(values: Vec<T>) -> Self {
        Self::TypedArray(OpTypedArray::from_values(values))
    }
}
impl From<Vec<u8>> for OpValue {
    fn from(value: Vec<u8>) -> Self {
        Self::typed_array(value)
    }
}
impl From<Box<[u8]>> for OpValue {
    fn from(value: Box<[u8]>) -> Self {
        Self::typed_array(value.into_vec())
    }
}
impl From<String> for OpValue {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}
impl From<bool> for OpValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}
impl From<()> for OpValue {
    fn from((): ()) -> Self {
        Self::Void
    }
}
macro_rules! op_value_from_number {
    ($($ty:ty),+ $(,)?) => {
        $(impl From<$ty> for OpValue {
            fn from(value: $ty) -> Self { Self::Number(value as f64) }
        })+
    };
}
op_value_from_number!(i8, u8, i16, u16, i32, u32, i64, u64, isize, usize, f32, f64);

fn js_error_value<'js>(ctx: &Ctx<'js>, err: &impl JsErrorClass) -> rquickjs::Result<Value<'js>> {
    let constructors: Object = ctx.eval("__thinpack.errorConstructors")?;
    let constructor: Option<rquickjs::function::Constructor> =
        constructors.get(err.get_class().as_ref())?;
    let constructor = constructor.unwrap_or(ctx.globals().get("Error")?);
    let instance: Object = constructor.construct((err.get_message().as_ref(),))?;
    for (key, value) in err.get_additional_properties() {
        match value {
            deno_error::PropertyValue::String(value) => {
                instance.set(key.as_ref(), value.as_ref())?;
            }
            deno_error::PropertyValue::Number(value) => {
                instance.set(key.as_ref(), value)?;
            }
        }
    }
    Ok(instance.into_value())
}

fn throw_js_error(ctx: &Ctx<'_>, err: &impl JsErrorClass) -> rquickjs::Error {
    match js_error_value(ctx, err) {
        Ok(value) => ctx.throw(value),
        Err(error) => error,
    }
}

fn op_value_to_js<'js>(ctx: &Ctx<'js>, value: OpValue) -> rquickjs::Result<Value<'js>> {
    match value {
        OpValue::TypedArray(values) => values.into_js(ctx),
        OpValue::ArrayBuffer(bytes) => {
            rquickjs::ArrayBuffer::new(ctx.clone(), bytes).map(|buffer| buffer.into_value())
        }
        OpValue::Text(text) => {
            rquickjs::String::from_str(ctx.clone(), &text).map(|text| text.into_value())
        }
        OpValue::Bool(value) => Ok(Value::new_bool(ctx.clone(), value)),
        OpValue::Number(value) => Ok(Value::new_number(ctx.clone(), value)),
        OpValue::BigIntSigned(value) => {
            rquickjs::BigInt::from_i64(ctx.clone(), value).map(|value| value.into_value())
        }
        OpValue::BigIntUnsigned(value) => {
            rquickjs::BigInt::from_u64(ctx.clone(), value).map(|value| value.into_value())
        }
        OpValue::Void => Ok(Value::new_undefined(ctx.clone())),
        OpValue::Error(err) => js_error_value(ctx, &err),
    }
}

fn resolve_immediate_result<'js>(
    ctx: &Ctx<'js>,
    result: Result<OpValue, JsErrorBox>,
) -> rquickjs::Result<Value<'js>> {
    let (promise, resolve, reject) = Promise::new(ctx)?;
    match result {
        Ok(value) => {
            let value = op_value_to_js(ctx, value)?;
            resolve.call::<_, ()>((value,))?;
        }
        Err(err) => {
            let value = js_error_value(ctx, &err)?;
            reject.call::<_, ()>((value,))?;
        }
    }
    Ok(promise.into_value())
}

fn resolve_op_result<'js>(
    ctx: &Ctx<'js>,
    state: &SharedState,
    promise_id: PromiseId,
    result: OpResult<JsOpMapping>,
) -> rquickjs::Result<()> {
    let pending = state.borrow_mut().pending_ops.remove(promise_id);
    if pending.is_some_and(|op| op.is_canceled()) {
        // The JS promise was already rejected with AbortError when cancellation
        // was requested; discard the driver's late cancellation result.
        return Ok(());
    }
    let (value, ok) = match result.unwrap(&mut std::marker::PhantomData) {
        Ok(value) => (op_value_to_js(ctx, value)?, true),
        Err(OpValue::Error(err)) => (js_error_value(ctx, &err)?, false),
        Err(_) => unreachable!(),
    };
    let infra: Object = ctx.globals().get("__infra")?;
    let resolve: Function = infra.get("__resolvePromise")?;
    resolve.call((promise_id, value, ok))
}

struct JsOpMapping;

impl<'s, 'i> OpMappingContextLifetime<'s, 'i> for JsOpMapping {
    type Context
        = std::marker::PhantomData<&'s mut &'i mut ()>
    where
        'i: 's;
    type Result = OpValue;
    type MappingError = Infallible;

    fn map_error(_: &mut Self::Context, err: JsErrorBox) -> OpValue {
        OpValue::Error(err)
    }

    fn map_mapping_error(_: &mut Self::Context, err: Infallible) -> OpValue {
        match err {}
    }
}

impl OpMappingContext for JsOpMapping {
    type MappingFn<R: 'static> = fn(R) -> Result<OpValue, Infallible>;

    fn erase_mapping_fn<R: 'static>(f: Self::MappingFn<R>) -> *const fn() {
        f as _
    }

    fn unerase_mapping_fn<'s, 'i, R: 'static>(
        f: *const fn(),
        _: &mut <Self as OpMappingContextLifetime<'s, 'i>>::Context,
        result: R,
    ) -> UnmappedResult<'s, 'i, Self> {
        let map: Self::MappingFn<R> = unsafe { std::mem::transmute(f) };
        map(result)
    }
}

use rquickjs::{Exception, Object, Promise, Value};
use std::{path::Path, sync::Arc};
use thinpack_core::VirtualFiles;
use thinpack_vfs::Vfs;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let executable = std::env::current_exe().unwrap();
    let standalone = thinpack_pack::read_from_executable(&executable).unwrap();
    let local = tokio::task::LocalSet::new();
    let code = if let Some(pack) = standalone {
        local
            .run_until(run(pack, "", "", Some("package"), &args))
            .await
    } else {
        let (inputs, cli_args) = args.split_at(args.len().min(4));
        let pack = thinpack_pack::read_from_executable(Path::new(&inputs[0]))
            .unwrap()
            .unwrap();
        local
            .run_until(run(
                pack,
                &inputs[1],
                &inputs[2],
                inputs.get(3).map(String::as_str),
                cli_args,
            ))
            .await
    }
    .unwrap();
    if code != 0 {
        std::process::exit(code);
    }
}

async fn run(
    pack: thinpack_pack::Pack,
    host: &str,
    mode: &str,
    fixture: Option<&str>,
    cli_args: &[String],
) -> rquickjs::Result<i32> {
    let package_entry = pack.manifest.entry.clone();
    let files = Arc::new(Vfs::from_shared(Arc::new(pack)).unwrap());
    let runtime = Runtime::new()?;
    if fixture == Some("package") {
        let modules = package::PackageModules(files.clone());
        runtime.set_loader(modules.clone(), modules);
    }
    runtime.set_host_promise_rejection_tracker(Some(Box::new(|ctx, promise, reason, handled| {
        let track: Function = ctx
            .globals()
            .get("trackRejection")
            .expect("task queue initialized");
        track
            .call::<_, ()>((promise, reason, handled))
            .expect("record promise rejection");
    })));
    let context = Context::full(&runtime)?;
    let driver = Rc::new(FuturesUnorderedDriver::<JsOpMapping>::default());
    let timer = Rc::new(UserTimer::<TokioReactor>::default());
    let state = Rc::new(RefCell::new(OpState {
        files: files.clone(),
        driver: driver.clone(),
        children: Arc::default(),
        pending_ops: op_cancel::PendingLazyOps::default(),
    }));
    context.with(|ctx| {
        let ops: Object = ctx.eval(r#"Object.defineProperty(globalThis, "__thinpack", { value: { ops: {} }, writable: false, configurable: false, enumerable: false }); __thinpack.ops"#)?;
        ops.set("op_run_microtasks", Func::from(|ctx: Ctx<'_>| ctx.drain_jobs().map_err(|_| Exception::throw_message(&ctx, "job failed"))))?;
        ctx.globals().set("host", host)?;
        ctx.eval::<(), _>(r#"
            globalThis.global = globalThis;
            globalThis.process = {platform:"linux", version:"v26.13.1", versions:{node:"26.13.1"}, env:{}, emitWarning() { throw new Error("unexpected process warning"); }};
            Error.captureStackTrace ??= () => {};
        "#)?;
        let process: Object = ctx.globals().get("process")?;
        let arch = match std::env::consts::ARCH { "x86_64" => "x64", "aarch64" => "arm64", "x86" => "ia32", arch => arch };
        process.set("arch", arch)?;
        #[cfg(unix)]
        {
            process.set("getuid", Func::from(|| unsafe { libc::getuid() }))?;
            process.set("getgid", Func::from(|| unsafe { libc::getgid() }))?;
        }
        ctx.eval::<(), _>(include_str!("00_primordials.js"))?;
        ctx.eval::<(), _>(include_str!("00_infra.js"))?;
        ctx.eval::<(), _>(r#"
            __thinpack.ops.op_binding_errnos = () => "ENOENT=2\nEIO=5\nEBADF=9\nEACCES=13\nEEXIST=17\nENOTDIR=20\nEISDIR=21\nEINVAL=22\nEROFS=30";
            __thinpack.ops.op_binding_signals = () => "";
        "#)?;
        install_op_cancellation(&ctx, &state)?;
        let count_state = state.clone();
        ctx.globals().set("pendingOps", Func::from(move || pending_op_count(&count_state)))?;
        let extensions: &[&Extension] = if fixture == Some("package") {
            &[&fs::EXTENSION, child::ASYNC_OPS]
        } else {
            &[&fs::EXTENSION]
        };
        Extension::install(ctx.clone(), state.clone(), extensions)?;
        ctx.globals().set("sources", include_str!("modules.json"))?;
        ctx.eval::<(), _>(include_str!("primordials.js"))?;
        ctx.eval::<(), _>(include_str!("loader.js"))?;
        ctx.globals().set("mode", mode)?;
        ctx.globals().set("report", Func::from(|line: String| println!("{line}")))?;
        ctx.eval::<(), _>(include_str!("task_queues.js"))?;
        let clock = timer.clone();
        ops.set("op_timer_schedule", Func::from(move |delay: f64| match delay {
            -1.0 => clock.ref_timer(),
            -2.0 => clock.unref_timer(),
            _ => clock.schedule(Duration::from_millis(delay as u64)),
        }))?;
        let clock = timer.clone();
        let now = Function::new(ctx.clone(), move || clock.now())?;
        ops.set("op_timer_now", now.clone())?;
        ops.set("op_perf_now", now)?;
        ops.set("op_timer_track", Func::from(|_: i32, _: bool, _: bool| ()))?;
        ops.set("op_timer_untrack", Func::from(|_: i32| ()))?;
        ctx.eval::<(), _>(include_str!("02_timers.js"))?;
        ctx.eval::<(), _>(r#"
          __timers.__setTimerInfo(new Uint32Array(1));
          __timers.setRunNextTicks(checkpoint);
          Object.assign(__thinpack, __timers);
          globalThis.__thinpack_require__ = () => ({
            createResourceScope() {},
            attachResource() {},
            destroyScope() {},
            runInScope(_scope, callback, receiver, args) {
              return Reflect.apply(callback, receiver, args);
            },
          });
        "#)?;
        ctx.eval::<(), _>(include_str!("immediates.js"))?;
        ctx.eval::<(), _>(include_str!("timers.js"))?;
        ctx.eval::<(), _>(include_str!("process_events.js"))?;
        if fixture == Some("package") {
            package::PackageModules(files.clone()).install(&ctx)?;
            public_fs::install(&ctx, files.clone())?;
            os::install(&ctx)?;
            crypto::install(&ctx)?;
            ctx.eval::<(), _>(include_str!("perf_globals.js"))?;
            ctx.eval::<(), _>("globalThis.Buffer = __thinpack_require__('node:buffer').Buffer;")?;
            child::install(&ctx, state.clone())?;
            ctx.globals().set("packageEntry", package_entry.as_str())?;
            public_fs::install_cli(&ctx, &package_entry, cli_args)?;
            if matches!(
                thinpack_resolve::format_of(Path::new(&package_entry), files.as_ref()),
                Ok(thinpack_resolve::Format::CommonJs)
            ) {
                let ops: Object = ctx.eval("__thinpack.ops")?;
                let entry = format!("f\0{package_entry}\0\0");
                ops.set("op_entry", Func::from(move || entry.clone()))?;
                ctx.eval::<(), _>(r#"
                    try { __thinpack_run_main(); globalThis.entryCompletion = Promise.resolve(); }
                    catch (error) { globalThis.entryCompletion = Promise.reject(error); }
                    entryCompletion.catch(() => {});
                "#)?;
            } else {
                ctx.eval::<(), _>("globalThis.entryCompletion = import(packageEntry); entryCompletion.catch(() => {});")?;
            }
            return Ok(());
        }
        let source = match fixture {
            Some("timers") => include_str!("timers.mjs"),
            Some("immediate") => include_str!("immediate.mjs"),
            Some("async-op2") => include_str!("async_op2.mjs"),
            Some("lifecycle") => include_str!("lifecycle.mjs"),
            _ => include_str!("entry.mjs"),
        };
        let _ = Module::declare(ctx.clone(), "entry.mjs", source)?;
        ctx.eval::<(), _>("globalThis.entryCompletion = import('entry.mjs'); entryCompletion.catch(() => {});")?;
        Ok::<_, rquickjs::Error>(())
    }).map_err(|e| {
        context.with(|ctx| { let err=ctx.catch(); eprintln!("{:?}",err.as_object().and_then(|obj| obj.get::<_,String>("stack").ok())); eprintln!("{:?}",err.as_object().and_then(|obj| obj.get::<_,String>("message").ok())); });
        e
    })?;
    let immediate_status = || {
        context.with(|ctx| {
            let state: TypedArray<'_, u32> = ctx.globals().get("immediateInfo")?;
            let state = state.as_object();
            Ok::<_, rquickjs::Error>((state.get::<_, u32>("0")?, state.get::<_, u32>("1")?))
        })
    };
    loop {
        if context.with(|ctx| ctx.eval::<bool, _>("checkpoint(); !!globalThis.fatalRejection"))? {
            break;
        }
        if driver.len() == 0 && !timer.is_refed() && immediate_status()?.1 == 0 {
            let fatal = context.with(|ctx| ctx.eval::<bool, _>(
                "process.emit('beforeExit', process.exitCode ?? 0); checkpoint(); !!globalThis.fatalRejection",
            ))?;
            if fatal || (driver.len() == 0 && !timer.is_refed() && immediate_status()?.1 == 0) {
                break;
            }
        }
        let queued = immediate_status()?.0 != 0;
        if queued {
            tokio::task::yield_now().await;
        }
        let turn = poll_fn(|cx| {
            if timer.poll_ready(cx).is_ready() {
                return Poll::Ready(Turn::Timer);
            }
            if driver.len() != 0
                && let Poll::Ready(result) = driver.poll_ready(cx)
            {
                return Poll::Ready(Turn::Op(result));
            }
            if queued {
                Poll::Ready(Turn::Check)
            } else {
                Poll::Pending
            }
        })
        .await;
        match turn {
            Turn::Timer => {
                let expiry: f64 = context.with(|ctx| {
                    let timers: Object = ctx.globals().get("__timers")?;
                    let process: Function = timers.get("processTimers")?;
                    process.call((timer.now(),))
                })?;
                if expiry == 0.0 {
                    timer.clear();
                    timer.unref_timer();
                } else {
                    timer.schedule(Duration::from_millis(
                        ((expiry.abs() - timer.now()) as u64).max(1),
                    ));
                    if expiry > 0.0 {
                        timer.ref_timer();
                    } else {
                        timer.unref_timer();
                    }
                }
            }
            Turn::Check => {}
            Turn::Op((promise, _, result)) => {
                context.with(|ctx| resolve_op_result(&ctx, &state, promise, result))?;
            }
        }
        context.with(|ctx| ctx.eval::<(), _>(
            "checkpoint(); if (!globalThis.fatalRejection && immediateInfo[0]) runImmediateBatch();",
        ))?;
    }
    context.with(|ctx| {
        let entry: Promise = ctx.globals().get("entryCompletion")?;
        let process: Object = ctx.globals().get("process")?;
        let configured: Option<i32> = process.get("exitCode")?;
        let fatal: Option<Object> = ctx.globals().get("fatalRejection")?;
        let code = if let Some(fatal) = fatal {
            let reason: Value = fatal.get("reason")?;
            let detail: rquickjs::Coerced<String> = rquickjs::FromJs::from_js(&ctx, reason)?;
            eprintln!("{}", detail.0);
            Ok(1)
        } else {
            match entry.result::<Value>() {
                Some(Ok(_)) => Ok(configured.unwrap_or(0)),
                Some(Err(rquickjs::Error::Exception)) => {
                    let failure = ctx.catch();
                    let message: String = failure.as_object().unwrap().get("message")?;
                    eprintln!("{message}");
                    if fixture == Some("package")
                        && let Ok(stack) = failure.as_object().unwrap().get::<_, String>("stack")
                    {
                        eprintln!("{stack}");
                    }
                    Ok(1)
                }
                Some(Err(err)) => Err(err),
                None => match configured {
                    Some(code) => Ok(code),
                    None => {
                        eprintln!("Unsettled top-level await");
                        Ok(13)
                    }
                },
            }
        }?;
        process.set("exitCode", code)?;
        let emit: Function = process.get("emit")?;
        emit.call::<_, ()>(("exit", code))?;
        process.get("exitCode")
    })
}

#[test]
fn owned_result_keeps_the_allocation() {
    let runtime = Runtime::new().unwrap();
    let context = Context::full(&runtime).unwrap();
    context.with(|ctx| {
        let data = vec![12u8, 42, 244];
        let pointer = data.as_ptr();
        let array = TypedArray::new(ctx, data).unwrap();
        assert_eq!(array.as_raw().unwrap().as_ptr() as *const u8, pointer);
        assert_eq!(array.as_object().get::<_, u8>("2").unwrap(), 244);
    });
}
