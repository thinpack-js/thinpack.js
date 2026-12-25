//! The loader thread for `module.register` hooks.
//!
//! Node runs these hooks on a loader thread because `resolve` is requested through
//! an interface that must answer synchronously while a hook may await I/O. Thinpack
//! gives them their own isolate and event loop for the same reason: the main loader
//! blocks until the hook isolate answers, and the hook isolate can drive `fs.promises`,
//! timers and sockets without touching the app's isolate.
//!
//! `module.registerHooks` deliberately does not come here. Those hooks are synchronous
//! and share the app's isolate, as in Node.

use std::fmt;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use thinpack_core::{Assets, BuiltinSources, IsMainIsolate, Runtime};
use thinpack_engine::{
    CoreError, Extension, JsError, OpDecl, OpId, OpOutcome, OpValue, SharedOpState, Turn,
    exception_details,
};
use thinpack_ops::{FromQjs, JsStrGuard, OpState, op2, qjs_arg, rquickjs};

use crate::EsmLoader;
use crate::error::HookError;
use crate::ops::PendingHookData;

/// The pieces a hook isolate needs. The runtime is built on the hook thread because a
/// runtime belongs to the thread that created it.
pub struct HookRuntimeParts {
    pub extensions: Vec<Extension>,
    pub builtins: BuiltinSources,
    pub assets: Assets,
    pub loader: Rc<EsmLoader>,
}

impl fmt::Debug for HookRuntimeParts {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("HookRuntimeParts")
            .field("extensions", &self.extensions.len())
            .finish_non_exhaustive()
    }
}

/// Builds a hook isolate on the hook thread. `rt` supplies the capability extensions and
/// payload, so the loader does not depend on the runtime template.
pub type HookRuntimeFactory = Box<dyn Fn() -> Result<HookRuntimeParts, String> + Send + 'static>;

enum Command {
    Register {
        url: String,
        data: Vec<u8>,
    },
    Resolve {
        specifier: String,
        parent: String,
        attributes: String,
        conditions: String,
    },
    Load {
        url: String,
        format: String,
        attributes: String,
        conditions: String,
    },
}

enum Reply {
    Register(Result<(), HookError>),
    Resolve(Result<String, HookError>),
    Load(Result<(String, String), HookError>),
}

pub(crate) struct HookHost {
    commands: Option<Sender<Command>>,
    replies: Receiver<Reply>,
    active: bool,
    thread: Option<JoinHandle<()>>,
}

impl HookHost {
    pub(crate) fn start(factory: HookRuntimeFactory) -> Result<Self, HookError> {
        let (commands, command_rx) = mpsc::channel();
        let (reply_tx, replies) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("thinpack-esm-hooks".to_owned())
            .spawn(move || run(&factory, &command_rx, &reply_tx))
            .map_err(|error| {
                HookError::new(
                    "Error",
                    format!("cannot start the ESM loader hook thread: {error}"),
                )
            })?;
        Ok(Self {
            commands: Some(commands),
            replies,
            active: false,
            thread: Some(thread),
        })
    }

    pub(crate) const fn active(&self) -> bool {
        self.active
    }

    pub(crate) fn register(&mut self, url: &str, data: Vec<u8>) -> Result<(), HookError> {
        let reply = self.exchange(Command::Register {
            url: url.to_owned(),
            data,
        })?;
        match reply {
            Reply::Register(result) => {
                result?;
                self.active = true;
                Ok(())
            }
            _ => Err(bridge_failure()),
        }
    }

    pub(crate) fn resolve(
        &self,
        specifier: &str,
        parent: &str,
        attributes: &str,
        conditions: &str,
    ) -> Result<String, HookError> {
        let reply = self.exchange(Command::Resolve {
            specifier: specifier.to_owned(),
            parent: parent.to_owned(),
            attributes: attributes.to_owned(),
            conditions: conditions.to_owned(),
        })?;
        match reply {
            Reply::Resolve(result) => result,
            _ => Err(bridge_failure()),
        }
    }

    pub(crate) fn load(
        &self,
        url: &str,
        format: &str,
        attributes: &str,
        conditions: &str,
    ) -> Result<(String, String), HookError> {
        let reply = self.exchange(Command::Load {
            url: url.to_owned(),
            format: format.to_owned(),
            attributes: attributes.to_owned(),
            conditions: conditions.to_owned(),
        })?;
        match reply {
            Reply::Load(result) => result,
            _ => Err(bridge_failure()),
        }
    }

    fn exchange(&self, command: Command) -> Result<Reply, HookError> {
        self.commands
            .as_ref()
            .expect("hook command sender")
            .send(command)
            .map_err(|_| stopped())?;
        self.replies.recv().map_err(|_| stopped())
    }
}

impl Drop for HookHost {
    fn drop(&mut self) {
        drop(self.commands.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn bridge_failure() -> HookError {
    HookError::new(
        "Error",
        "the ESM loader hook bridge returned the wrong reply",
    )
}

fn stopped() -> HookError {
    HookError::new("Error", "the ESM loader hook thread stopped")
}

fn run(factory: &HookRuntimeFactory, commands: &Receiver<Command>, replies: &Sender<Reply>) {
    let mut state = None;
    let mut failure = None;
    while let Ok(command) = commands.recv() {
        let reply = match command {
            Command::Register { url, data } => Reply::Register(
                ensure_runtime(&mut state, factory, &mut failure)
                    .and_then(|runtime| runtime.register(&url, &data)),
            ),
            Command::Resolve {
                specifier,
                parent,
                attributes,
                conditions,
            } => Reply::Resolve(ensure_runtime(&mut state, factory, &mut failure).and_then(
                |runtime| runtime.resolve(&specifier, &parent, &attributes, &conditions),
            )),
            Command::Load {
                url,
                format,
                attributes,
                conditions,
            } => Reply::Load(
                ensure_runtime(&mut state, factory, &mut failure)
                    .and_then(|runtime| runtime.load(&url, &format, &attributes, &conditions)),
            ),
        };
        if replies.send(reply).is_err() {
            break;
        }
    }
}

fn ensure_runtime<'a>(
    state: &'a mut Option<HookRuntime>,
    factory: &HookRuntimeFactory,
    failure: &'a mut Option<HookError>,
) -> Result<&'a mut HookRuntime, HookError> {
    if let Some(runtime) = state {
        return Ok(runtime);
    }
    if let Some(error) = failure {
        return Err(error.clone());
    }
    let result = factory()
        .map_err(|message| HookError::new("Error", message))
        .and_then(HookRuntime::new);
    match result {
        Ok(runtime) => Ok(state.insert(runtime)),
        Err(error) => {
            *failure = Some(error.clone());
            Err(error)
        }
    }
}

const METHOD_REGISTER: f64 = 0.0;
const METHOD_RESOLVE: f64 = 1.0;
const METHOD_LOAD: f64 = 2.0;

struct HookHandles {
    register: rquickjs::Persistent<rquickjs::Function<'static>>,
    resolve: rquickjs::Persistent<rquickjs::Function<'static>>,
    load: rquickjs::Persistent<rquickjs::Function<'static>>,
}

struct HookReply(String);

#[op2]
fn op_esm_hook_set_reply(state: &mut OpState, #[string] reply: String) {
    state.put(HookReply(reply));
}

const fn op_esm_hook_init() -> OpDecl {
    OpDecl::direct_sync_with_shared_state("op_esm_hook_init", op_esm_hook_init_impl)
}

const fn op_esm_hook_call() -> OpDecl {
    OpDecl::direct_sync_with_shared_state("op_esm_hook_call", op_esm_hook_call_impl)
}

fn require_bridge_function<'js>(
    bridge: &rquickjs::Object<'js>,
    name: &str,
) -> Result<rquickjs::Function<'js>, JsError> {
    bridge
        .get::<_, rquickjs::Value<'js>>(name)
        .ok()
        .and_then(rquickjs::Value::into_function)
        .ok_or_else(|| {
            JsError::new(
                "Error",
                format!("the ESM loader hook bridge has no {name} function"),
            )
        })
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "OpDecl::direct_sync_with_shared_state passes SharedOpState by value"
)]
fn op_esm_hook_init_impl(
    ctx: &rquickjs::Ctx<'_>,
    state: SharedOpState,
    _args: &[rquickjs::qjs::JSValue],
) -> Result<rquickjs::qjs::JSValue, JsError> {
    let bridge = ctx
        .globals()
        .get::<_, rquickjs::Value<'_>>("__thinpack_hook_runtime__")
        .ok()
        .and_then(rquickjs::Value::into_object)
        .ok_or_else(|| JsError::new("Error", "the ESM loader hook bridge has no add function"))?;
    for name in ["add", "resolve", "load", "describe"] {
        let _ = require_bridge_function(&bridge, name)?;
    }
    let register = require_bridge_function(&bridge, "dispatchRegister")?;
    let resolve = require_bridge_function(&bridge, "dispatchResolve")?;
    let load = require_bridge_function(&bridge, "dispatchLoad")?;
    let handles = HookHandles {
        register: rquickjs::Persistent::save(ctx, register),
        resolve: rquickjs::Persistent::save(ctx, resolve),
        load: rquickjs::Persistent::save(ctx, load),
    };
    state.borrow_mut().put(handles);
    Ok(rquickjs::qjs::JS_UNDEFINED)
}

fn map_qjs_call_error(ctx: &rquickjs::Ctx<'_>, error: &rquickjs::Error) -> JsError {
    if matches!(error, rquickjs::Error::Exception) {
        let exception = ctx.catch();
        return exception_details(&exception);
    }
    JsError::generic(error.to_string())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "OpDecl::direct_sync_with_shared_state passes SharedOpState by value"
)]
fn op_esm_hook_call_impl(
    ctx: &rquickjs::Ctx<'_>,
    state: SharedOpState,
    args: &[rquickjs::qjs::JSValue],
) -> Result<rquickjs::qjs::JSValue, JsError> {
    let method = i32::from_qjs(ctx, qjs_arg(args, 0))?;
    let handle = {
        let state = state.borrow();
        let handles = state.try_borrow::<HookHandles>().ok_or_else(|| {
            JsError::new("Error", "the ESM loader hook bridge is not initialized")
        })?;
        match method {
            0 => handles.register.clone(),
            1 => handles.resolve.clone(),
            2 => handles.load.clone(),
            _ => {
                return Err(JsError::new(
                    "Error",
                    format!("unknown ESM loader hook method {method}"),
                ));
            }
        }
    };
    let function = handle
        .restore(ctx)
        .map_err(|error| map_qjs_call_error(ctx, &error))?;
    let result = if method == 0 {
        let url = JsStrGuard::from_qjs(ctx, qjs_arg(args, 1))?;
        function.call::<_, ()>((url.as_str(),))
    } else {
        let first = JsStrGuard::from_qjs(ctx, qjs_arg(args, 1))?;
        let second = JsStrGuard::from_qjs(ctx, qjs_arg(args, 2))?;
        let third = JsStrGuard::from_qjs(ctx, qjs_arg(args, 3))?;
        let fourth = JsStrGuard::from_qjs(ctx, qjs_arg(args, 4))?;
        function.call::<_, ()>((
            first.as_str(),
            second.as_str(),
            third.as_str(),
            fourth.as_str(),
        ))
    };
    result.map_err(|error| map_qjs_call_error(ctx, &error))?;
    Ok(rquickjs::qjs::JS_UNDEFINED)
}

fn check_invoke_outcome(outcome: OpOutcome) -> Result<(), HookError> {
    if let OpOutcome::Value(OpValue::Error(error)) = outcome {
        return Err(HookError::from_js_error(&error));
    }
    Ok(())
}

struct HookRuntime {
    runtime: Runtime,
    tokio: tokio::runtime::Runtime,
    call_op: OpId,
}

impl Drop for HookRuntime {
    fn drop(&mut self) {
        // Drop cached `Persistent<Function>` handles before `RuntimeCore` frees QuickJS.
        let _ = self.runtime.core_mut().op_state_mut().take::<HookHandles>();
    }
}

impl HookRuntime {
    fn new(parts: HookRuntimeParts) -> Result<Self, HookError> {
        let tokio = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| {
                HookError::new(
                    "Error",
                    format!("cannot start the ESM loader hook event loop: {error}"),
                )
            })?;
        let HookRuntimeParts {
            mut extensions,
            builtins,
            assets,
            loader,
        } = parts;
        extensions.push(
            Extension::new("thinpack_esm_hook_bridge")
                .op(op_esm_hook_set_reply())
                .op(op_esm_hook_init())
                .op(op_esm_hook_call()),
        );
        let runtime = Runtime::with_state_init(
            extensions,
            builtins,
            loader.clone(),
            move |state: &mut OpState| {
                state.put(assets);
                state.put(IsMainIsolate(false));
                state.put(loader);
            },
        )
        .map_err(|error| HookError::new("Error", error.to_string()))?;
        let init_op = runtime
            .core()
            .op_id("op_esm_hook_init")
            .ok_or_else(|| HookError::new("Error", "missing ESM hook init op"))?;
        let call_op = runtime
            .core()
            .op_id("op_esm_hook_call")
            .ok_or_else(|| HookError::new("Error", "missing ESM hook call op"))?;
        let mut host = Self {
            runtime,
            tokio,
            call_op,
        };
        let outcome = host
            .runtime
            .core_mut()
            .invoke(init_op, Vec::new())
            .map_err(|error| core_hook_error(&error))?;
        check_invoke_outcome(outcome)?;
        Ok(host)
    }

    fn register(&mut self, url: &str, data: &[u8]) -> Result<(), HookError> {
        let _ = url::Url::parse(url).map_err(|error| HookError::new("Error", error.to_string()))?;
        self.runtime
            .core_mut()
            .op_state_mut()
            .put(PendingHookData(data.to_vec()));
        let result = self.invoke_bridge(vec![
            OpValue::Number(METHOD_REGISTER),
            OpValue::Text(url.to_owned()),
        ]);
        self.runtime
            .core_mut()
            .op_state_mut()
            .take::<PendingHookData>();
        let reply = result?;
        if reply == "ok" {
            Ok(())
        } else {
            Err(describe_reply(&reply))
        }
    }

    fn resolve(
        &mut self,
        specifier: &str,
        parent: &str,
        attributes: &str,
        conditions: &str,
    ) -> Result<String, HookError> {
        let reply = self.invoke_bridge(vec![
            OpValue::Number(METHOD_RESOLVE),
            OpValue::Text(specifier.to_owned()),
            OpValue::Text(parent.to_owned()),
            OpValue::Text(attributes.to_owned()),
            OpValue::Text(conditions.to_owned()),
        ])?;
        decode_reply(&reply)
    }

    fn load(
        &mut self,
        url: &str,
        format: &str,
        attributes: &str,
        conditions: &str,
    ) -> Result<(String, String), HookError> {
        let reply = self.invoke_bridge(vec![
            OpValue::Number(METHOD_LOAD),
            OpValue::Text(url.to_owned()),
            OpValue::Text(format.to_owned()),
            OpValue::Text(attributes.to_owned()),
            OpValue::Text(conditions.to_owned()),
        ])?;
        decode_load(&reply)
    }

    fn invoke_bridge(&mut self, args: Vec<OpValue>) -> Result<String, HookError> {
        let _ = self.runtime.core_mut().op_state_mut().take::<HookReply>();
        let outcome = self
            .runtime
            .core_mut()
            .invoke(self.call_op, args)
            .map_err(|error| core_hook_error(&error))?;
        check_invoke_outcome(outcome)?;
        self.drive()?;
        self.read_reply()
    }

    fn drive(&mut self) -> Result<(), HookError> {
        let Self { runtime, tokio, .. } = self;
        tokio.block_on(async {
            loop {
                match runtime.core_mut().turn().await {
                    Ok(Turn::Work) => {}
                    Ok(Turn::Idle) => {
                        let rejections = runtime
                            .core_mut()
                            .unhandled_rejections()
                            .map_err(|error| core_hook_error(&error))?;
                        if let Some(exception) = rejections.into_iter().next() {
                            return Err(HookError::from_js_error(&exception));
                        }
                        return Ok(());
                    }
                    Ok(Turn::Exit(code)) => {
                        return Err(HookError::new(
                            "Error",
                            format!("the ESM loader hook event loop exited with code {code}"),
                        ));
                    }
                    Err(error) => return Err(core_hook_error(&error)),
                }
            }
        })
    }

    fn read_reply(&mut self) -> Result<String, HookError> {
        self.runtime
            .core_mut()
            .op_state_mut()
            .take::<HookReply>()
            .map(|reply| reply.0)
            .ok_or_else(bridge_failure)
    }
}

fn core_hook_error(error: &CoreError) -> HookError {
    error.exception().map_or_else(
        || HookError::new("Error", error.to_string()),
        HookError::from_js_error,
    )
}

fn decode_reply(reply: &str) -> Result<String, HookError> {
    reply
        .strip_prefix("ok\0")
        .map(str::to_owned)
        .ok_or_else(|| describe_reply(reply))
}

fn decode_load(reply: &str) -> Result<(String, String), HookError> {
    let rest = reply
        .strip_prefix("ok\0")
        .ok_or_else(|| describe_reply(reply))?;
    let (format, source) = rest
        .split_once('\0')
        .ok_or_else(|| HookError::new("Error", "the load hook bridge returned no source"))?;
    Ok((format.to_owned(), source.to_owned()))
}

fn describe_reply(reply: &str) -> HookError {
    let Some(rest) = reply.strip_prefix("err\0") else {
        return HookError::new(
            "Error",
            format!("the ESM loader hook bridge returned an unexpected reply: {reply}"),
        );
    };
    let mut parts = rest.splitn(4, '\0');
    let class = parts.next().unwrap_or_default();
    let message = parts.next().unwrap_or_default();
    let code = parts.next().unwrap_or_default();
    let stack = parts.next().unwrap_or_default();
    HookError {
        class: if class.is_empty() {
            "Error".to_owned()
        } else {
            class.to_owned()
        },
        message: message.to_owned(),
        code: (!code.is_empty()).then(|| code.to_owned()),
        stack: (!stack.is_empty()).then(|| stack.to_owned()),
    }
}
