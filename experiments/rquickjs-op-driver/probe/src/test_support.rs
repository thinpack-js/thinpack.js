use std::{cell::RefCell, future::poll_fn, rc::Rc, sync::Arc, task::Poll, time::Duration};

use rquickjs::{Context, Ctx, Function, Object, Promise, Runtime, Value, function::Func};
use thinpack_vfs::Vfs;

use crate::{
    Extension, FuturesUnorderedDriver, JsOpMapping, OpState, SharedState, TokioReactor, UserTimer,
    child, crypto, fs, install_op_cancellation, op_driver::OpDriver, os, package, pending_op_count,
    public_fs, resolve_op_result,
};

pub(crate) fn vfs_from_sources(files: &[(&str, &str)]) -> Arc<Vfs> {
    let mut blob = Vec::new();
    let mut records = Vec::new();
    for (path, source) in files {
        let offset = blob.len() as u64;
        let bytes = source.as_bytes();
        blob.extend_from_slice(bytes);
        records.push(thinpack_pack::FileRecord {
            path: (*path).to_owned(),
            offset,
            length: bytes.len() as u32,
        });
    }
    let manifest = thinpack_pack::Manifest {
        entry: "/app/entry.mjs".to_owned(),
        capabilities: Vec::new(),
        conditions: Vec::new(),
        template: thinpack_pack::Template {
            version: String::from("0.0.0"),
            backend: thinpack_pack::Backend::QuickJs,
            capabilities_hash: 0,
        },
        files: records,
        formats: Vec::new(),
        assets: Vec::new(),
    };
    let payload =
        thinpack_pack::assemble(&manifest, &blob, thinpack_pack::Compression::None).unwrap();
    let pack = thinpack_pack::Pack::read(&payload).unwrap();
    Arc::new(Vfs::from_shared(Arc::new(pack)).unwrap())
}

pub(crate) struct TestEnv {
    _runtime: Runtime,
    context: Context,
    driver: Rc<FuturesUnorderedDriver<JsOpMapping>>,
    timer: Rc<UserTimer<TokioReactor>>,
    state: SharedState,
}

enum Turn {
    Timer,
    Op((i32, u16, crate::op_driver::OpResult<JsOpMapping>)),
    Check,
}

impl TestEnv {
    pub(crate) fn new(files: Arc<Vfs>, package: bool) -> Self {
        let runtime = Runtime::new().unwrap();
        if package {
            let modules = package::PackageModules(files.clone());
            runtime.set_loader(modules.clone(), modules);
        }
        runtime.set_host_promise_rejection_tracker(Some(Box::new(
            |ctx, promise, reason, handled| {
                let track: Function = ctx
                    .globals()
                    .get("trackRejection")
                    .expect("task queue initialized");
                track
                    .call::<_, ()>((promise, reason, handled))
                    .expect("record promise rejection");
            },
        )));
        let context = Context::full(&runtime).unwrap();
        let driver = Rc::new(FuturesUnorderedDriver::<JsOpMapping>::default());
        let timer = Rc::new(UserTimer::<TokioReactor>::default());
        let state = Rc::new(RefCell::new(OpState {
            files: files.clone(),
            driver: driver.clone(),
            children: Arc::default(),
            pending_ops: Default::default(),
        }));
        context
            .with(|ctx| -> rquickjs::Result<()> {
                let ops: Object = ctx.eval(
                    r#"Object.defineProperty(globalThis, "__thinpack", { value: { ops: {} }, writable: false, configurable: false, enumerable: false }); __thinpack.ops"#,
                )?;
                ops.set(
                    "op_run_microtasks",
                    Func::from(|ctx: Ctx<'_>| {
                        ctx.drain_jobs()
                            .map_err(|_| rquickjs::Exception::throw_message(&ctx, "job failed"))
                    }),
                )?;
                ctx.globals().set("host", "")?;
                ctx.eval::<(), _>(
                    r#"
                    globalThis.global = globalThis;
                    globalThis.process = {
                      platform: "linux",
                      version: "v26.13.1",
                      versions: { node: "26.13.1" },
                      env: {},
                      emitWarning() { throw new Error("unexpected process warning"); },
                    };
                    Error.captureStackTrace ??= () => {};
                    "#,
                )?;
                let process: Object = ctx.globals().get("process")?;
                let arch = match std::env::consts::ARCH {
                    "x86_64" => "x64",
                    "aarch64" => "arm64",
                    "x86" => "ia32",
                    arch => arch,
                };
                process.set("arch", arch)?;
                #[cfg(unix)]
                {
                    process.set("getuid", Func::from(|| unsafe { libc::getuid() }))?;
                    process.set("getgid", Func::from(|| unsafe { libc::getgid() }))?;
                }
                ctx.eval::<(), _>(include_str!("00_primordials.js"))?;
                ctx.eval::<(), _>(include_str!("00_infra.js"))?;
                ctx.eval::<(), _>(
                    r#"
                    __thinpack.ops.op_binding_errnos = () => "ENOENT=2\nEIO=5\nEBADF=9\nEACCES=13\nEEXIST=17\nENOTDIR=20\nEISDIR=21\nEINVAL=22\nEROFS=30";
                    __thinpack.ops.op_binding_signals = () => "";
                    "#,
                )?;
                install_op_cancellation(&ctx, &state)?;
                let count_state = state.clone();
                ctx.globals()
                    .set("pendingOps", Func::from(move || pending_op_count(&count_state)))?;
                let extensions: &[&Extension] = if package {
                    &[&fs::EXTENSION, child::ASYNC_OPS]
                } else {
                    &[&fs::EXTENSION]
                };
                Extension::install(ctx.clone(), state.clone(), extensions)?;
                ctx.globals().set("sources", include_str!("modules.json"))?;
                ctx.eval::<(), _>(include_str!("primordials.js"))?;
                ctx.eval::<(), _>(include_str!("loader.js"))?;
                ctx.globals().set("mode", "")?;
                ctx.eval::<(), _>(
                    "globalThis.__reportLines = []; globalThis.report = (line) => { globalThis.__reportLines.push(String(line)); };",
                )?;
                ctx.eval::<(), _>(include_str!("task_queues.js"))?;
                let clock = timer.clone();
                ops.set(
                    "op_timer_schedule",
                    Func::from(move |delay: f64| match delay {
                        -1.0 => clock.ref_timer(),
                        -2.0 => clock.unref_timer(),
                        _ => clock.schedule(Duration::from_millis(delay as u64)),
                    }),
                )?;
                let clock = timer.clone();
                let now = Function::new(ctx.clone(), move || clock.now())?;
                ops.set("op_timer_now", now.clone())?;
                ops.set("op_perf_now", now)?;
                ops.set("op_timer_track", Func::from(|_: i32, _: bool, _: bool| ()))?;
                ops.set("op_timer_untrack", Func::from(|_: i32| ()))?;
                ctx.eval::<(), _>(include_str!("02_timers.js"))?;
                ctx.eval::<(), _>(
                    r#"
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
                    "#,
                )?;
                ctx.eval::<(), _>(include_str!("immediates.js"))?;
                ctx.eval::<(), _>(include_str!("timers.js"))?;
                ctx.eval::<(), _>(include_str!("process_events.js"))?;
                if package {
                    package::PackageModules(files.clone()).install(&ctx)?;
                    public_fs::install(&ctx, files.clone())?;
                    os::install(&ctx)?;
                    crypto::install(&ctx)?;
                    ctx.eval::<(), _>(include_str!("perf_globals.js"))?;
                    ctx.eval::<(), _>(
                        "globalThis.Buffer = __thinpack_require__('node:buffer').Buffer;",
                    )?;
                    child::install(&ctx, state.clone())?;
                    public_fs::install_cli(&ctx, "/app/entry.mjs", &[])?;
                }
                Ok(())
            })
            .unwrap();
        Self {
            _runtime: runtime,
            context,
            driver,
            timer,
            state,
        }
    }

    pub(crate) fn eval(&self, source: &str) {
        self.context.with(|ctx| {
            if let Err(error) = ctx.eval::<(), _>(source) {
                let value = ctx.catch();
                let message: Option<String> = value
                    .as_object()
                    .and_then(|object| object.get::<_, String>("message").ok());
                let stack: Option<String> = value
                    .as_object()
                    .and_then(|object| object.get::<_, String>("stack").ok());
                panic!(
                    "JavaScript evaluation failed: {error:?}: {message:?}\n{}",
                    stack.unwrap_or_default()
                );
            }
        });
    }

    pub(crate) fn eval_value<T: for<'js> rquickjs::FromJs<'js>>(&self, source: &str) -> T {
        self.context.with(|ctx| match ctx.eval(source) {
            Ok(value) => value,
            Err(error) => {
                let value = ctx.catch();
                let message: Option<String> = value
                    .as_object()
                    .and_then(|object| object.get::<_, String>("message").ok());
                panic!("JavaScript evaluation failed: {error:?}: {message:?}");
            }
        })
    }

    pub(crate) fn reports(&self) -> Vec<String> {
        self.eval_value("globalThis.__reportLines.map((line) => String(line))")
    }

    pub(crate) fn install_cjs_entry(&self, path: &str) {
        let entry = format!("f\0{path}\0\0");
        self.context
            .with(|ctx| -> rquickjs::Result<()> {
                let ops: Object = ctx.eval("__thinpack.ops")?;
                ops.set("op_entry", Func::from(move || entry.clone()))
            })
            .unwrap();
    }

    pub(crate) fn drain_jobs(&self) {
        self.context
            .with(|ctx| {
                ctx.drain_jobs().map_err(|error| {
                    let thrown = error.into_value(&ctx).ok();
                    let message: Option<String> = thrown.and_then(|value| {
                        value
                            .as_object()
                            .and_then(|object| object.get::<_, String>("message").ok())
                    });
                    panic!("JavaScript job failed: {message:?}");
                })
            })
            .unwrap();
    }

    pub(crate) fn checkpoint(&self) {
        self.context
            .with(|ctx| ctx.eval::<(), _>("checkpoint()"))
            .unwrap();
    }

    pub(crate) async fn settle_ops(&self) {
        loop {
            self.drain_jobs();
            if self.driver.len() == 0 {
                break;
            }
            let (promise_id, _, result) = poll_fn(|cx| self.driver.poll_ready(cx)).await;
            self.context
                .with(|ctx| resolve_op_result(&ctx, &self.state, promise_id, result))
                .unwrap();
        }
        self.drain_jobs();
    }

    fn immediate_info(&self) -> (u32, u32) {
        self.context
            .with(|ctx| -> rquickjs::Result<(u32, u32)> {
                let state: Object = ctx.globals().get("immediateInfo")?;
                Ok((state.get::<_, u32>("0")?, state.get::<_, u32>("1")?))
            })
            .unwrap()
    }

    /// Mirrors the event loop in `main.rs`, returning the process exit code
    /// after emitting `beforeExit` and `exit`.
    pub(crate) async fn run_event_loop(&self) -> i32 {
        loop {
            if self
                .context
                .with(|ctx| ctx.eval::<bool, _>("checkpoint(); !!globalThis.fatalRejection"))
                .unwrap()
            {
                break;
            }
            let (_, ref_count) = self.immediate_info();
            if self.driver.len() == 0 && !self.timer.is_refed() && ref_count == 0 {
                let fatal = self
                    .context
                    .with(|ctx| {
                        ctx.eval::<bool, _>(
                            "process.emit('beforeExit', process.exitCode ?? 0); checkpoint(); !!globalThis.fatalRejection",
                        )
                    })
                    .unwrap();
                let (_, ref_count) = self.immediate_info();
                if fatal || (self.driver.len() == 0 && !self.timer.is_refed() && ref_count == 0) {
                    break;
                }
            }
            let queued = self.immediate_info().0 != 0;
            if queued {
                tokio::task::yield_now().await;
            }
            let turn = poll_fn(|cx| {
                if self.timer.poll_ready(cx).is_ready() {
                    return Poll::Ready(Turn::Timer);
                }
                if self.driver.len() != 0
                    && let Poll::Ready(result) = self.driver.poll_ready(cx)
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
                    let expiry: f64 = self
                        .context
                        .with(|ctx| {
                            let timers: Object = ctx.globals().get("__timers")?;
                            let process: Function = timers.get("processTimers")?;
                            process.call((self.timer.now(),))
                        })
                        .unwrap();
                    if expiry == 0.0 {
                        self.timer.clear();
                        self.timer.unref_timer();
                    } else {
                        self.timer.schedule(Duration::from_millis(
                            ((expiry.abs() - self.timer.now()) as u64).max(1),
                        ));
                        if expiry > 0.0 {
                            self.timer.ref_timer();
                        } else {
                            self.timer.unref_timer();
                        }
                    }
                }
                Turn::Check => {}
                Turn::Op((promise, _, result)) => {
                    self.context
                        .with(|ctx| resolve_op_result(&ctx, &self.state, promise, result))
                        .unwrap();
                }
            }
            self.context
                .with(|ctx| {
                    ctx.eval::<(), _>(
                        "checkpoint(); if (!globalThis.fatalRejection && immediateInfo[0]) runImmediateBatch();",
                    )
                })
                .unwrap();
        }
        self.finish_exit()
    }

    fn finish_exit(&self) -> i32 {
        self.context
            .with(|ctx| -> rquickjs::Result<i32> {
                let entry: Option<Promise> = ctx.globals().get("entryCompletion")?;
                let process: Object = ctx.globals().get("process")?;
                let configured: Option<i32> = process.get("exitCode")?;
                let fatal: Option<Object> = ctx.globals().get("fatalRejection")?;
                let code = if fatal.is_some() {
                    1
                } else if let Some(entry) = entry {
                    match entry.result::<Value>() {
                        Some(Ok(_)) => configured.unwrap_or(0),
                        Some(Err(rquickjs::Error::Exception)) => {
                            let _ = ctx.catch();
                            1
                        }
                        Some(Err(_)) => 1,
                        None => configured.unwrap_or(13),
                    }
                } else {
                    configured.unwrap_or(0)
                };
                process.set("exitCode", code)?;
                let emit: Function = process.get("emit")?;
                emit.call::<_, ()>(("exit", code))?;
                process.get("exitCode")
            })
            .unwrap()
    }
}
