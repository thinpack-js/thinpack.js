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

use thinpack_core::{Assets, BuiltinSources, IsMainIsolate, Runtime, js_string_literal};
use thinpack_engine::{CoreError, EngineError, Extension, OpValue, Turn};
use thinpack_ops::OpState;

use crate::EsmLoader;
use crate::error::HookError;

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

struct HookRuntime {
    runtime: Runtime,
    tokio: tokio::runtime::Runtime,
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
            extensions,
            builtins,
            assets,
            loader,
        } = parts;
        let mut runtime = Runtime::with_state_init(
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
        runtime
            .core_mut()
            .execute_script(
                "<thinpack:esm-hooks-check>",
                r#"
(() => {
  const bridge = globalThis.__thinpack_hook_runtime__;
  for (const name of ["add", "resolve", "load", "describe", "fromHex"]) {
    if (bridge === undefined || typeof bridge[name] !== "function") {
      throw new Error(`the ESM loader hook bridge has no ${name} function`);
    }
  }
})();
"#,
            )
            .map_err(|error| core_hook_error(&error))?;
        Ok(Self { runtime, tokio })
    }

    fn register(&mut self, url: &str, data: &[u8]) -> Result<(), HookError> {
        let _ = url::Url::parse(url).map_err(|error| HookError::new("Error", error.to_string()))?;
        let url = js_string_literal(url);
        let data = js_string_literal(&hex_encode(data));
        let script = format!(
            r"(async () => {{
  let reply;
  try {{
    const namespace = await import({url});
    reply = await globalThis.__thinpack_hook_runtime__.add(
      namespace,
      globalThis.__thinpack_hook_runtime__.fromHex({data}),
    );
  }} catch (error) {{
    reply = globalThis.__thinpack_hook_runtime__.describe(error);
  }}
  globalThis.__thinpack_hook_reply__ = reply;
}})();"
        );
        let reply = self.run_script("<thinpack:esm-hooks-register>", &script)?;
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
        let reply = self.request("resolve", &[specifier, parent, attributes, conditions])?;
        decode_reply(&reply)
    }

    fn load(
        &mut self,
        url: &str,
        format: &str,
        attributes: &str,
        conditions: &str,
    ) -> Result<(String, String), HookError> {
        let reply = self.request("load", &[url, format, attributes, conditions])?;
        decode_load(&reply)
    }

    fn request(&mut self, method: &str, args: &[&str]) -> Result<String, HookError> {
        let method = js_string_literal(method);
        let arguments = args
            .iter()
            .map(|argument| js_string_literal(argument))
            .collect::<Vec<_>>()
            .join(", ");
        let script = format!(
            r"(async () => {{
  let reply;
  try {{
    reply = await globalThis.__thinpack_hook_runtime__[{method}]({arguments});
  }} catch (error) {{
    reply = globalThis.__thinpack_hook_runtime__.describe(error);
  }}
  globalThis.__thinpack_hook_reply__ = reply;
}})();"
        );
        self.run_script("<thinpack:esm-hooks-request>", &script)
    }

    fn run_script(&mut self, name: &str, script: &str) -> Result<String, HookError> {
        self.runtime
            .core_mut()
            .execute_script(name, script)
            .map_err(|error| core_hook_error(&error))?;
        self.drive()?;
        self.read_reply()
    }

    fn drive(&mut self) -> Result<(), HookError> {
        let Self { runtime, tokio } = self;
        tokio.block_on(async {
            loop {
                match runtime.core_mut().turn().await {
                    Ok(Turn::Work) => tokio::task::yield_now().await,
                    Ok(Turn::Idle) => {
                        let rejections = runtime
                            .core_mut()
                            .unhandled_rejections()
                            .map_err(|error| core_hook_error(&error))?;
                        if let Some(exception) = rejections.into_iter().next() {
                            return Err(HookError::from_exception(&exception));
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
        let value = self
            .runtime
            .core_mut()
            .evaluate_named(
                "<thinpack:esm-hooks-reply>",
                "globalThis.__thinpack_hook_reply__",
            )
            .map_err(|error| core_hook_error(&error))?;
        match value {
            OpValue::Text(text) => Ok(text),
            _ => Err(bridge_failure()),
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut encoded = Vec::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        encoded.push(HEX[usize::from(byte >> 4)]);
        encoded.push(HEX[usize::from(byte & 0x0f)]);
    }
    String::from_utf8(encoded).expect("hex digits are valid ASCII")
}

fn core_hook_error<E: EngineError>(error: &CoreError<E>) -> HookError {
    error.exception().map_or_else(
        || HookError::new("Error", error.to_string()),
        HookError::from_exception,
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

#[cfg(test)]
mod tests {
    use super::hex_encode;

    #[test]
    fn hex_encode_formats_lowercase_pairs() {
        assert_eq!(hex_encode(&[]), "");
        assert_eq!(hex_encode(&[0x00, 0x0a, 0x5f, 0xff]), "000a5fff");
    }
}
