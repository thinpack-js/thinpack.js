use std::any::Any;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll};

use thinpack_engine::{Extension, ModuleLoader, RuntimeCore, Turn};
use thinpack_ops::JsErrorBox;
use url::Url;

use crate::{BuiltinSources, Error, js_string_literal};

pub struct Runtime {
    core: RuntimeCore,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Runtime").finish_non_exhaustive()
    }
}

impl Runtime {
    /// # Errors
    ///
    /// Returns an error when the engine cannot be initialised with the given
    /// extensions and module loader.
    pub fn new(
        extensions: Vec<Extension>,
        builtins: BuiltinSources,
        module_loader: Rc<dyn ModuleLoader>,
    ) -> Result<Self, Error> {
        Self::with_state_init(extensions, builtins, module_loader, |_| {})
    }

    /// # Errors
    ///
    /// Returns an error when the engine cannot be initialised with the given
    /// extensions and module loader.
    pub fn with_state_init(
        extensions: Vec<Extension>,
        builtins: BuiltinSources,
        module_loader: Rc<dyn ModuleLoader>,
        init_state: impl FnOnce(&mut thinpack_engine::OpState) + 'static,
    ) -> Result<Self, Error> {
        let mut core = RuntimeCore::new()?;
        core.set_module_loader(module_loader)?;
        // Register the state seed before every other extension so op-state setup and
        // startup scripts observe the collected builtins and the caller's state.
        let seed = Extension::new("thinpack_state_seed").init_state(move |state| {
            state.put(builtins);
            init_state(state);
        });
        core.register_extension(seed)?;
        for extension in extensions {
            core.register_extension(extension)?;
        }
        Ok(Self { core })
    }

    /// Borrows the underlying engine runtime core.
    #[must_use]
    pub const fn core(&self) -> &RuntimeCore {
        &self.core
    }

    /// Mutably borrows the underlying engine runtime core.
    #[must_use]
    pub const fn core_mut(&mut self) -> &mut RuntimeCore {
        &mut self.core
    }

    /// Consumes the wrapper and returns the underlying engine runtime core.
    #[must_use]
    pub fn into_core(self) -> RuntimeCore {
        self.core
    }

    /// # Errors
    ///
    /// Returns an error when the script fails to compile or throws.
    pub fn execute_script(&mut self, name: &str, source: &str) -> Result<(), Error> {
        self.core.execute_script(name, source)?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when the file cannot be turned into a specifier or fails
    /// to load. A failure while evaluating it is reported through the runtime,
    /// the way Node reports an uncaught exception from the entry point.
    pub async fn run_esm_file(&mut self, path: &Path) -> Result<(), Error> {
        let specifier = esm_specifier(path)?;
        self.core.set_main_module(specifier.as_str())?;
        self.core.precompile_host_module(specifier.as_str())?;
        self.run_esm_entry(specifier.as_str()).await
    }

    /// Registers an in-memory ES module under `specifier` and evaluates it as
    /// the entry point. Used by module-mode worker eval entries, which Node
    /// evaluates from an imported module rather than as a main entry.
    ///
    /// # Errors
    ///
    /// Returns an error when the source cannot be registered or compiled, or
    /// when evaluation fails in the entry point.
    pub async fn run_esm_source(&mut self, specifier: &str, source: &str) -> Result<(), Error> {
        self.core.register_module(specifier, source)?;
        self.core.precompile_host_module(specifier)?;
        self.run_esm_entry(specifier).await
    }

    async fn run_esm_entry(&mut self, specifier: &str) -> Result<(), Error> {
        // Node catches a main-module evaluation failure and reports it as an
        // uncaught exception (`triggerUncaughtException(error, true)`), so an
        // `unhandledRejection` listener can never mark it handled. Import the
        // already loaded entry here to keep the failure at a boundary this
        // runtime owns; both globals are optional because this core also runs
        // without the Node extensions.
        let entry_script = format!(
            "import({}).then(undefined, (error) => {{\n  \
             const fatal = globalThis.process?._fatalException;\n  \
             if (fatal === undefined || !fatal(error, true)) {{\n    \
             globalThis.__thinpack.core.reportUnhandledException(error);\n  }}\n}});\n",
            js_string_literal(specifier)
        );
        self.execute_script("<thinpack:esm-main>", &entry_script)?;
        self.run_event_loop().await
    }

    /// # Errors
    ///
    /// Returns an error when the file cannot be turned into a specifier or fails
    /// to compile. Static dependencies are compiled on demand when the module is
    /// evaluated.
    pub fn precompile_esm(&mut self, path: &Path) -> Result<(), Error> {
        let specifier = esm_specifier(path)?;
        self.core.precompile_host_module(specifier.as_str())?;
        Ok(())
    }

    /// # Errors
    ///
    /// Returns an error when a pending op fails, a module rejects, or the engine
    /// requests a non-zero exit.
    pub async fn run_event_loop(&mut self) -> Result<(), Error> {
        loop {
            match self.core.turn().await? {
                Turn::Work => {
                    self.check_unhandled_rejections()?;
                }
                Turn::Idle => {
                    self.check_unhandled_rejections()?;
                    return Ok(());
                }
                Turn::Exit(code) => {
                    self.check_unhandled_rejections()?;
                    if code == 0 {
                        return Ok(());
                    }
                    return Err(Error::new(format!("event loop exited with code {code}")));
                }
            }
        }
    }

    fn check_unhandled_rejections(&mut self) -> Result<(), Error> {
        let Some(exception) = self.core.unhandled_rejections()?.into_iter().next() else {
            return Ok(());
        };
        Err(Error::js_exception(exception))
    }
}

type ErasedBlockingWork = Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>;

enum BlockingState {
    Pending(ErasedBlockingWork),
    Running(tokio::task::JoinHandle<Box<dyn Any + Send>>),
    Complete,
}

impl BlockingState {
    #[inline(never)]
    fn poll_erased(
        &mut self,
        cx: &mut Context<'_>,
    ) -> Poll<Result<Box<dyn Any + Send>, JsErrorBox>> {
        if matches!(self, Self::Pending(_)) {
            let Self::Pending(work) = std::mem::replace(self, Self::Complete) else {
                unreachable!()
            };
            *self = Self::Running(tokio::task::spawn_blocking(work));
        }
        let Self::Running(handle) = self else {
            panic!("spawn_blocking future polled after completion");
        };
        match Pin::new(handle).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                *self = Self::Complete;
                Poll::Ready(
                    result.map_err(|error| {
                        JsErrorBox::generic(format!("blocking task failed: {error}"))
                    }),
                )
            }
        }
    }
}

struct BlockingFuture<T> {
    state: BlockingState,
    _marker: PhantomData<fn() -> T>,
}

impl<T> Unpin for BlockingFuture<T> {}

impl<T: Send + 'static> Future for BlockingFuture<T> {
    type Output = Result<T, JsErrorBox>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.state.poll_erased(cx).map(|result| {
            result.map(|value| *value.downcast::<T>().expect("spawn_blocking type mismatch"))
        })
    }
}

/// Runs blocking work on Tokio's blocking thread pool, mapping a task panic
/// or cancellation into a [`JsErrorBox`].
///
/// The closure is type-erased onto a single `tokio::task::spawn_blocking`
/// instantiation so callers across the workspace do not monomorphize per-closure
/// task harnesses. Dispatch remains lazy until the returned future is first polled.
///
/// # Errors
///
/// Returns an error when the spawned blocking task panics or is cancelled.
pub fn spawn_blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Result<T, JsErrorBox>> + Send + 'static {
    BlockingFuture {
        state: BlockingState::Pending(Box::new(move || -> Box<dyn Any + Send> {
            Box::new(work())
        })),
        _marker: PhantomData,
    }
}

fn esm_specifier(path: &Path) -> Result<Url, Error> {
    file_url(path).ok_or_else(|| Error::new(format!("{} is not a valid file path", path.display())))
}

/// Converts a host path or a drive-less virtual payload path to a file URL.
#[must_use]
pub fn file_url(path: &Path) -> Option<Url> {
    thinpack_engine::file_url_from_path(path)
}

/// Inverse of [`file_url`]: the host or virtual path a `file:` URL names.
///
/// `Url::to_file_path` is the primary mapping; the fallback decodes the path of a
/// drive-less virtual `/app/...` URL, which it rejects on Windows.
#[must_use]
pub fn path_from_url(url: &Url) -> Option<PathBuf> {
    thinpack_engine::path_from_file_url(url)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::future::Future;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::Arc;

    use thinpack_engine::{
        Extension, ExtensionFileSource, JsError, ModuleHost, ModuleLoader, ModuleSource, OpValue,
        ResolvedModule,
    };

    use super::{Runtime, file_url, path_from_url, spawn_blocking};
    use crate::{BuiltinSources, internal_env, io, js_string_literal};

    #[derive(Debug)]
    struct SeedMarker(u32);

    struct NoopModuleLoader;

    impl ModuleLoader for NoopModuleLoader {
        fn resolve(
            &self,
            specifier: &str,
            _referrer: &str,
            _host: &dyn ModuleHost,
        ) -> Result<ResolvedModule, JsError> {
            Err(JsError::new(
                "TypeError",
                format!("module `{specifier}` cannot be loaded"),
            ))
        }

        fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
            Err(JsError::new(
                "TypeError",
                format!("module `{specifier}` cannot be loaded"),
            ))
        }
    }

    struct MapLoader {
        sources: HashMap<&'static str, &'static str>,
    }

    impl ModuleLoader for MapLoader {
        fn resolve(
            &self,
            specifier: &str,
            _referrer: &str,
            _host: &dyn ModuleHost,
        ) -> Result<ResolvedModule, JsError> {
            self.sources.get(specifier).map_or_else(
                || {
                    Err(
                        JsError::generic(format!("cannot find module `{specifier}`"))
                            .with_code("ERR_MODULE_NOT_FOUND"),
                    )
                },
                |_| Ok(ResolvedModule::new(specifier)),
            )
        }

        fn load(&self, specifier: &str, _host: &dyn ModuleHost) -> Result<ModuleSource, JsError> {
            self.sources.get(specifier).map_or_else(
                || {
                    Err(
                        JsError::generic(format!("cannot load module `{specifier}`"))
                            .with_code("ERR_MODULE_NOT_FOUND"),
                    )
                },
                |source| Ok(ModuleSource::javascript(*source)),
            )
        }
    }

    fn runtime_with_loader(extensions: Vec<Extension>, loader: Rc<dyn ModuleLoader>) -> Runtime {
        let mut extensions = extensions;
        let builtins = BuiltinSources::collect(&mut extensions);
        Runtime::new(extensions, builtins, loader).expect("start engine")
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("tokio runtime")
            .block_on(future)
    }

    #[test]
    fn file_url_round_trips_through_path_from_url() {
        let path = Path::new("/app/lib/main.js");
        let url = file_url(path).expect("the path becomes a file URL");
        assert_eq!(path_from_url(&url).as_deref(), Some(path));
    }

    #[test]
    fn hidden_core_namespace_replaces_public_deno_global_before_extension_scripts() {
        let probe = Extension::new("thinpack_bootstrap_probe")
            .init_state(|state| {
                assert_eq!(state.get::<SeedMarker>().map(|marker| marker.0), Some(7));
                assert!(state.contains::<BuiltinSources>());
            })
            .js_file(ExtensionFileSource::new_computed(
                "thinpack:bootstrap-probe",
                Arc::from(
                    r#"
if ("Deno" in globalThis || globalThis.Deno !== undefined) {
  throw new Error("public Deno global is visible to extension startup");
}
const descriptor = Object.getOwnPropertyDescriptor(globalThis, "__thinpack");
if (
  descriptor === undefined ||
  descriptor.enumerable ||
  descriptor.writable ||
  descriptor.configurable ||
  typeof descriptor.value?.core?.ops !== "object"
) {
  throw new Error("hidden __thinpack.core binding is not installed first");
}
globalThis.__thinpack_probe_ok = true;
"#,
                ),
            ));
        let first =
            Extension::new("thinpack_startup_first").js_file(ExtensionFileSource::new_computed(
                "thinpack:startup-first",
                Arc::from("globalThis.__thinpack_startup = ['first'];"),
            ));
        let second =
            Extension::new("thinpack_startup_second").js_file(ExtensionFileSource::new_computed(
                "thinpack:startup-second",
                Arc::from("globalThis.__thinpack_startup.push('second');"),
            ));
        let mut extensions = vec![probe, first, second];
        let builtins = BuiltinSources::collect(&mut extensions);
        let mut runtime =
            Runtime::with_state_init(extensions, builtins, Rc::new(NoopModuleLoader), |state| {
                state.put(SeedMarker(7));
            })
            .expect("start engine");
        runtime
            .execute_script(
                "<assert-hidden-core>",
                r#"
if ("Deno" in globalThis || globalThis.Deno !== undefined) {
  throw new Error("public Deno global leaked into user code");
}
if (globalThis.__thinpack_probe_ok !== true) {
  throw new Error("extension startup did not observe the seed bootstrap");
}
if (globalThis.__thinpack_startup.join(",") !== "first,second") {
  throw new Error("extensions did not run in registration order");
}
if (Object.keys(globalThis).includes("__thinpack")) {
  throw new Error("__thinpack must be non-enumerable");
}
const [result, error] = globalThis.__thinpack.core.evalContext("21 * 2", "inline:hidden-core");
if (error !== null || result !== 42) {
  throw new Error("__thinpack.core.evalContext failed");
}
"#,
            )
            .expect("hidden core binding works");
    }

    #[test]
    fn script_names_survive_in_exception_stacks() {
        let mut runtime = runtime_with_loader(Vec::new(), Rc::new(NoopModuleLoader));
        let error = runtime
            .execute_script("named-script.js", "throw new Error('named boom')")
            .expect_err("script throws");
        let text = error.to_string();
        assert!(text.contains("named-script.js"), "{text}");
    }

    #[test]
    fn precompile_esm_compiles_without_evaluating() {
        const SPECIFIER: &str = "file:///virtual/precompile.mjs";
        let loader = Rc::new(MapLoader {
            sources: HashMap::from([(
                SPECIFIER,
                "globalThis.__precompile_ran = true; export const value = 1;",
            )]),
        });
        let mut runtime = runtime_with_loader(Vec::new(), loader);
        runtime
            .precompile_esm(Path::new("/virtual/precompile.mjs"))
            .expect("precompile module");
        let value = runtime
            .core_mut()
            .evaluate_named("<check>", "typeof globalThis.__precompile_ran")
            .expect("check module side effect");
        assert_eq!(value, OpValue::Text("undefined".to_owned()));
    }

    #[test]
    fn run_esm_file_evaluates_host_module() {
        const SPECIFIER: &str = "file:///virtual/main.mjs";
        let loader = Rc::new(MapLoader {
            sources: HashMap::from([(
                SPECIFIER,
                "globalThis.__esm_ran = (globalThis.__esm_ran || 0) + 1; \
                 globalThis.__esm_main = import.meta.main; export const value = 42;",
            )]),
        });
        let mut runtime = runtime_with_loader(Vec::new(), loader);
        block_on(runtime.run_esm_file(Path::new("/virtual/main.mjs"))).expect("run module");
        let value = runtime
            .core_mut()
            .evaluate_named("<check>", "globalThis.__esm_ran")
            .expect("check module evaluation");
        assert_eq!(value, OpValue::Number(1.0));
        assert_eq!(
            runtime
                .core_mut()
                .evaluate_named("<check-main>", "globalThis.__esm_main")
                .expect("check main flag"),
            OpValue::Bool(true)
        );
    }

    #[test]
    fn run_esm_source_evaluates_in_memory_module() {
        let loader = Rc::new(MapLoader {
            sources: HashMap::new(),
        });
        let mut runtime = runtime_with_loader(Vec::new(), loader);
        block_on(runtime.run_esm_source(
            "file:///virtual/[eval1]",
            "globalThis.__source_url = import.meta.url; \
             globalThis.__source_main = import.meta.main; \
             globalThis.__source_tla = await Promise.resolve(42);",
        ))
        .expect("run in-memory module");
        assert_eq!(
            runtime
                .core_mut()
                .evaluate_named("<check-url>", "globalThis.__source_url")
                .expect("check module url"),
            OpValue::Text("file:///virtual/[eval1]".to_owned())
        );
        assert_eq!(
            runtime
                .core_mut()
                .evaluate_named("<check-main>", "globalThis.__source_main")
                .expect("check worker eval main flag"),
            OpValue::Bool(false)
        );
        assert_eq!(
            runtime
                .core_mut()
                .evaluate_named("<check-tla>", "globalThis.__source_tla")
                .expect("check top-level await"),
            OpValue::Number(42.0)
        );
    }

    #[test]
    fn run_esm_file_reports_entry_evaluation_failure() {
        const SPECIFIER: &str = "file:///virtual/throw.mjs";
        let loader = Rc::new(MapLoader {
            sources: HashMap::from([(SPECIFIER, "throw new Error('main boom');")]),
        });
        let mut runtime = runtime_with_loader(Vec::new(), loader);
        let error = block_on(runtime.run_esm_file(Path::new("/virtual/throw.mjs")))
            .expect_err("module throws");
        let text = error.to_string();
        assert!(text.contains("main boom"), "{text}");
    }

    #[test]
    fn precompile_esm_reports_load_failures() {
        let loader = Rc::new(MapLoader {
            sources: HashMap::new(),
        });
        let mut runtime = runtime_with_loader(Vec::new(), loader);
        let error = runtime
            .precompile_esm(Path::new("/virtual/missing.mjs"))
            .expect_err("missing module fails");
        assert_eq!(error.code().as_deref(), Some("ERR_MODULE_NOT_FOUND"));
        assert!(
            error
                .to_string()
                .contains("cannot find module `file:///virtual/missing.mjs`"),
            "{error}"
        );
    }

    #[test]
    fn io_extension_exposes_shared_monotonic_clock_ops() {
        let mut runtime = runtime_with_loader(vec![io::init()], Rc::new(NoopModuleLoader));
        runtime
            .execute_script(
                "<clock-ops>",
                r#"
const ops = globalThis.__thinpack.core.ops;
const origin = ops.op_thinpack_time_origin_ms();
const ms = ops.op_thinpack_monotonic_now_ms();
const ns1 = ops.op_thinpack_monotonic_now_ns();
const ns2 = ops.op_thinpack_monotonic_now_ns();
if (typeof origin !== "number" || !(origin > 0)) {
  throw new Error(`unexpected time origin: ${origin}`);
}
if (typeof ms !== "number" || !(ms >= 0)) {
  throw new Error(`unexpected monotonic ms: ${ms}`);
}
if (typeof ns1 !== "bigint" || typeof ns2 !== "bigint" || ns2 < ns1) {
  throw new Error(`unexpected monotonic ns: ${ns1}, ${ns2}`);
}
"#,
            )
            .expect("clock ops work");
    }

    #[test]
    fn io_extension_exposes_internal_env_names_matching_rust_constants() {
        let mut runtime = runtime_with_loader(vec![io::init()], Rc::new(NoopModuleLoader));
        let script = format!(
            r#"
const env = globalThis.__thinpack.core.ops.op_thinpack_internal_env();
const expected = {{
  forkEntry: {fork_entry},
  forkArgv0: {fork_argv0},
  forkExecArgv: {fork_exec_argv},
  nodeQuery: {node_query},
  selfExec: {self_exec},
  selfScript: {self_script},
}};
const actualKeys = Object.keys(env).sort();
const expectedKeys = Object.keys(expected).sort();
if (actualKeys.join(",") !== expectedKeys.join(",")) {{
  throw new Error(`key mismatch: ${{actualKeys.join(",")}} !== ${{expectedKeys.join(",")}}`);
}}
for (const key of expectedKeys) {{
  if (env[key] !== expected[key]) {{
    throw new Error(`value mismatch for ${{key}}: ${{env[key]}} !== ${{expected[key]}}`);
  }}
}}
"#,
            fork_entry = js_string_literal(internal_env::FORK_ENTRY),
            fork_argv0 = js_string_literal(internal_env::FORK_ARGV0),
            fork_exec_argv = js_string_literal(internal_env::FORK_EXEC_ARGV),
            node_query = js_string_literal(internal_env::NODE_QUERY),
            self_exec = js_string_literal(internal_env::SELF_EXEC),
            self_script = js_string_literal(internal_env::SELF_SCRIPT),
        );
        runtime
            .execute_script("<internal-env-ops>", &script)
            .expect("internal env op matches Rust constants");
    }

    #[test]
    fn spawn_blocking_runs_work_and_returns_value() {
        let value = block_on(spawn_blocking(|| 21 * 2)).expect("blocking task succeeds");
        assert_eq!(value, 42);
    }

    #[test]
    fn spawn_blocking_is_lazy_until_first_poll() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        let future = spawn_blocking(move || {
            flag.store(true, Ordering::SeqCst);
        });
        assert!(!ran.load(Ordering::SeqCst));
        drop(future);
        assert!(!ran.load(Ordering::SeqCst));
    }

    #[test]
    fn spawn_blocking_maps_panic_to_js_error() {
        let error = block_on(spawn_blocking::<()>(|| panic!("boom")))
            .expect_err("panicking blocking task must return Err");
        assert!(
            error.get_message().contains("blocking task failed:"),
            "{error:?}"
        );
    }
}
