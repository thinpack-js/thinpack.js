use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use thinpack_core::internal_env;
use thinpack_core::worker::WorkerContext;
#[cfg(feature = "node-worker-threads")]
use thinpack_core::worker::WorkerEntry;
use thinpack_core::{
    Assets, BACKEND, BuiltinSources, Error, Invocation, IsMainIsolate, IsolateInputs, Runtime,
};
use thinpack_loader::{Main, ModuleFs};
use thinpack_pack::Pack;
use thinpack_vfs::Vfs;

use crate::dotenv::{load_env_files, read_env_files};
use crate::self_exec::{
    ScriptArgument, SelfExecAction, handle_node_query, run_self_exec_eval, script_argument,
};
use crate::{bootstrap, registry};

/// Checks that this build can execute or warm `pack`.
///
/// A packed executable and the host `warm-cache` command both use this check, so a
/// payload is never warmed by a template other than the one that produced it.
fn validate_pack(pack: &Pack) -> Result<(), String> {
    let mut enabled = registry::enabled();
    enabled.sort_unstable();
    let template = &pack.manifest.template;
    let own_hash = thinpack_caps::capabilities_hash(&enabled);
    if template.version != env!("CARGO_PKG_VERSION")
        || template.backend != BACKEND
        || template.capabilities_hash != own_hash
    {
        return Err(format!(
            "this payload was packed for template {}/{}#{} but the running build is {}/{}#{}; \
             re-pack with the matching template",
            template.version,
            template.backend,
            template.capabilities_hash,
            env!("CARGO_PKG_VERSION"),
            BACKEND,
            own_hash,
        ));
    }

    let mut missing = Vec::new();
    for capability in &pack.manifest.capabilities {
        if enabled.binary_search(&capability.as_str()).is_err() {
            missing.push(capability.as_str());
        }
    }

    if !missing.is_empty() {
        return Err(format!(
            "this build is missing required capabilities: {}\n\
             pack with a runtime that provides them",
            missing.join(", ")
        ));
    }
    Ok(())
}

/// Matches `process.version` in `crates/node/process/src/process.js`.
pub(crate) const NODE_VERSION: &str = "v26.13.1";
/// One self-exec carrying Node CLI options is indistinguishable from an app's
/// own leading `--require`/`--import` option; a second nested one is re-execution
/// and is rejected before the app can spawn again.
const SELF_EXEC_DEPTH_LIMIT: u32 = 2;

struct StartupEnv {
    fork_entry: Option<PathBuf>,
    fork_argv0: Option<String>,
    fork_exec_argv: Vec<String>,
    node_query: Option<String>,
    self_script: bool,
    self_exec_depth: u32,
}

impl StartupEnv {
    fn from_intent(intent: internal_env::StartupIntent) -> Self {
        Self {
            fork_entry: intent.fork_entry.map(PathBuf::from),
            fork_argv0: intent.fork_argv0,
            fork_exec_argv: intent.fork_exec_argv,
            node_query: intent.node_query,
            self_script: intent.self_script,
            self_exec_depth: intent.self_exec_depth,
        }
    }

    const fn empty() -> Self {
        Self {
            fork_entry: None,
            fork_argv0: None,
            fork_exec_argv: Vec::new(),
            node_query: None,
            self_script: false,
            self_exec_depth: 0,
        }
    }
}

fn scrub_internal_env_and_take_exec_fd() -> Option<String> {
    let raw_fd = std::env::var(internal_env::EXEC_FD).ok();
    // Always remove every internal variable (including legacy env-based control
    // names and host-only variables) before any user code runs so callers cannot
    // observe or smuggle them.
    // SAFETY: startup is single-threaded and no user code has run yet.
    unsafe {
        for key in internal_env::ALL {
            std::env::remove_var(key);
        }
    }
    raw_fd
}

fn read_authenticated_startup_env(pack: &Pack, raw_exec_fd: Option<&str>) -> StartupEnv {
    // Only binaries compiled and packed with `child_process` capability — and
    // not executing in a privileged (`AT_SECURE` / setuid) context — may accept
    // a parent-to-child startup intent.
    if internal_env::is_secure_execution()
        || !registry::selected("child_process")
        || !pack
            .manifest
            .capabilities
            .iter()
            .any(|capability| capability == "child_process")
    {
        return StartupEnv::empty();
    }
    let Some(raw) = raw_exec_fd else {
        return StartupEnv::empty();
    };
    #[cfg(unix)]
    let intent = raw
        .parse::<i32>()
        .ok()
        .and_then(internal_env::read_intent_from_inherited_fd);
    #[cfg(windows)]
    let intent = raw
        .parse::<usize>()
        .ok()
        .and_then(internal_env::read_intent_from_inherited_handle);
    #[cfg(not(any(unix, windows)))]
    let intent: Option<internal_env::StartupIntent> = {
        let _ = raw;
        None
    };
    intent.map_or_else(StartupEnv::empty, StartupEnv::from_intent)
}

fn resolve_packed_entry(
    pack: &Pack,
    fs: &ModuleFs,
    startup: StartupEnv,
    script_offset: usize,
) -> (Main, Invocation) {
    let StartupEnv {
        fork_entry,
        fork_argv0,
        fork_exec_argv,
        self_script,
        self_exec_depth,
        ..
    } = startup;
    fork_entry.map_or_else(
        || {
            script_argument(fs, self_script, script_offset).map_or_else(
                || {
                    (
                        Main::File(PathBuf::from(&pack.manifest.entry)),
                        Invocation {
                            self_exec_depth,
                            ..Invocation::new(pack.manifest.entry.clone())
                        },
                    )
                },
                |script| {
                    let ScriptArgument {
                        path,
                        label,
                        consumed,
                    } = script;
                    (
                        Main::File(path),
                        Invocation {
                            script: label,
                            argv0: None,
                            exec_argv: Vec::new(),
                            self_exec_depth,
                            script_argv_consumed: consumed,
                        },
                    )
                },
            )
        },
        |entry| {
            let script = entry.to_string_lossy().into_owned();
            (
                Main::File(entry),
                Invocation {
                    script,
                    argv0: fork_argv0,
                    exec_argv: fork_exec_argv,
                    self_exec_depth,
                    script_argv_consumed: 0,
                },
            )
        },
    )
}

pub(crate) fn run_packed(pack: &Arc<Pack>) -> ExitCode {
    let raw_exec_fd = scrub_internal_env_and_take_exec_fd();

    if let Err(error) = validate_pack(pack) {
        crate::write_stderr_line(error);
        return ExitCode::FAILURE;
    }

    let startup = read_authenticated_startup_env(pack, raw_exec_fd.as_deref());

    if let Some(code) = handle_node_query(startup.node_query.as_deref()) {
        return code;
    }

    if startup.self_exec_depth >= SELF_EXEC_DEPTH_LIMIT {
        crate::write_stderr_line(
            "packed executable cannot start: nested self-re-exec through process.execPath \
             with Node CLI options (--require, --import, --loader) is not supported; \
             the runtime does not interpret Node CLI options",
        );
        return ExitCode::FAILURE;
    }

    let parsed = match read_env_files(
        &startup.fork_exec_argv,
        startup.fork_entry.is_none() && startup.self_script,
    ) {
        Ok(parsed) => parsed,
        Err(error) => {
            crate::write_stderr_line(error);
            return ExitCode::FAILURE;
        }
    };
    let self_action = parsed.action;
    let env_files = parsed.env_files;
    let script_offset = parsed.script_offset;

    if matches!(self_action, Some(SelfExecAction::Version)) {
        return crate::write_stdout_line(NODE_VERSION);
    }

    if let Err(error) = load_env_files(&env_files) {
        crate::write_stderr_line(error);
        return ExitCode::FAILURE;
    }

    #[cfg(feature = "node-wasm")]
    if pack
        .manifest
        .assets
        .iter()
        .any(|asset| asset.key == thinpack_pack::WASM_LIBRARY_ASSET)
    {
        let pack_for_wasm = Arc::clone(pack);
        thinpack_core::install_wasm_library_loader(move || {
            pack_for_wasm
                .asset(thinpack_pack::WASM_LIBRARY_ASSET)
                .map(std::borrow::Cow::into_owned)
        });
    }

    let (fs, assets) = match packed_parts(pack) {
        Ok(parts) => parts,
        Err(error) => {
            crate::write_stderr_line(error);
            return ExitCode::FAILURE;
        }
    };

    if let Some(SelfExecAction::Eval {
        source,
        print,
        input_type,
        consumed,
    }) = self_action
    {
        return run_self_exec_eval(
            source,
            print,
            input_type,
            consumed,
            startup.self_exec_depth,
            fs,
            assets,
        );
    }

    let (input, invocation) = resolve_packed_entry(pack, &fs, startup, script_offset);
    match run_exit(input, fs, assets, Some(invocation)) {
        Ok(code) => code,
        Err(error) => {
            crate::write_stderr_line(error);
            ExitCode::FAILURE
        }
    }
}

pub(crate) fn warm_from_executable(path: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    let pack = thinpack_pack::read_from_executable(path)?
        .ok_or_else(|| format!("{} is not a packed executable", path.display()))?;
    warm(&Arc::new(pack))
}

pub(crate) fn warm(pack: &Arc<Pack>) -> Result<usize, Box<dyn std::error::Error>> {
    validate_pack(pack)?;
    // Explicit `--warm-cache` warms the on-disk bytecode cache even when the
    // packed manifest defaults to `bytecode_cache = false`; `THINPACK_NO_BC_CACHE`
    // still opts out.
    if !prepare_bytecode_cache(true) {
        return Ok(0);
    }
    let input = Main::File(PathBuf::from(&pack.manifest.entry));
    let (fs, assets) = packed_parts(pack)?;
    let mut scripts = Vec::new();
    let mut modules = Vec::new();
    for file in &pack.manifest.files {
        let path = PathBuf::from(&file.path);
        if !thinpack_resolve::is_javascript(&path) {
            continue;
        }
        let contents = pack.slice_of(file).ok_or_else(|| {
            thinpack_pack::Error::Invalid(format!("{}: cannot read payload contents", file.path))
        })?;
        let Ok(source) = std::str::from_utf8(contents.as_ref()) else {
            continue;
        };
        if thinpack_loader::is_esm(&path, &fs) {
            modules.push(path);
        } else if let Some(script) = thinpack_loader::commonjs_script(&path, source) {
            scripts.push(script);
        }
    }

    let compiled = scripts.len() + modules.len();
    event_loop(false)?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, false, false, None, None)?;
        runtime.core_mut().set_prefer_embedded_bytecode(false);
        for (name, source) in scripts {
            runtime.execute_script(&name, &source)?;
        }
        for path in modules {
            runtime.precompile_esm(&path)?;
        }
        Ok::<(), Error>(())
    })?;
    Ok(compiled)
}

fn is_env_flag_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    let Some(raw) = value else {
        return false;
    };
    let Some(text) = raw.to_str() else {
        return true;
    };
    let trimmed = text.trim();
    !(trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("0")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("no")
        || trimmed.eq_ignore_ascii_case("off"))
}

fn prepare_bytecode_cache(manifest_enabled: bool) -> bool {
    if internal_env::is_secure_execution()
        || is_env_flag_enabled(std::env::var_os("THINPACK_NO_BC_CACHE").as_deref())
    {
        thinpack_core::set_bytecode_cache_dir(None);
        return false;
    }
    if std::env::var_os("THINPACK_BC_CACHE_DIR").is_some_and(|value| !value.is_empty()) {
        thinpack_core::set_bytecode_cache_dir(None);
        return true;
    }
    if !manifest_enabled {
        thinpack_core::set_bytecode_cache_dir(None);
        return false;
    }
    let Ok(root) = thinpack_secure_fs::cache_root() else {
        thinpack_core::set_bytecode_cache_dir(None);
        return false;
    };
    thinpack_core::set_bytecode_cache_dir(Some(root.join("bytecode")));
    true
}

fn prepare_run(fs: &ModuleFs, assets: &Assets) {
    let _ = prepare_bytecode_cache(fs.bytecode_cache_enabled());
    #[cfg(feature = "node-worker-threads")]
    if registry::selected("worker_threads") {
        let worker_fs = fs.clone();
        let worker_assets = assets.clone();
        thinpack_core::worker::install_boot(move |spec| {
            run_worker(spec, worker_fs.clone(), worker_assets.clone())
        });
    }
    #[cfg(not(feature = "node-worker-threads"))]
    let _ = (fs, assets);
}

/// Node.js exit code when an entry ES module has an unsettled top-level `await`
/// and no explicit `process.exitCode` was set.
const UNSETTLED_TOP_LEVEL_AWAIT_EXIT_CODE: u8 = 13;

pub(crate) fn run(
    input: Main,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    run_exit(input, fs, assets, invocation)
}

pub(crate) fn run_exit(
    input: Main,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let eval_source = match &input {
        Main::Eval(source) | Main::WorkerEval(source) => Some(source.clone()),
        Main::File(_) => None,
    };
    run_with_eval_source(input, fs, assets, invocation, eval_source.as_deref())
}

pub(crate) fn run_print_eval(
    source: String,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    run_with_eval_source(Main::Eval(source), fs, assets, invocation, None)
}

fn run_with_eval_source(
    input: Main,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
    eval_source: Option<&str>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    prepare_run(&fs, &assets);
    let entry_path = match &input {
        Main::File(path) => Some(path.clone()),
        Main::Eval(_) | Main::WorkerEval(_) => None,
    };
    let error_fs = fs.clone();
    event_loop(registry::needs_io())?
        .block_on(async move {
            let mut runtime = isolate_runtime(input, &fs, assets, true, true, invocation, None)
                .map_err(|error| error.to_string())?;
            // Resolve entry format after `isolate_runtime` initializes extensions so
            // `ts_strip::init()` has installed the optional host TypeScript stripper.
            let entry = entry_path.map(|path| {
                let esm = thinpack_loader::is_esm(&path, &fs);
                (path, esm)
            });
            execute(&mut runtime, entry, true).await.map_err(|error| {
                let rendered = runtime
                    .core()
                    .take_formatted_exception()
                    .unwrap_or_else(|| error.to_string());
                crate::error_format::format_rendered_error(&rendered, &error_fs, eval_source)
            })
        })
        .map_err(Into::into)
}

pub(crate) fn run_eval_module(
    source: &str,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
) -> Result<ExitCode, Box<dyn std::error::Error>> {
    prepare_run(&fs, &assets);
    let source = source.to_owned();
    let eval_source = source.clone();
    let error_fs = fs.clone();
    event_loop(registry::needs_io())?
        .block_on(async move {
            let mut runtime = isolate_runtime(
                Main::Eval(source.clone()),
                &fs,
                assets,
                true,
                true,
                invocation,
                None,
            )
            .map_err(|error| error.to_string())?;
            let specifier = eval_module_specifier();
            let outcome = async {
                runtime.run_esm_source(&specifier, &source).await?;
                finish_esm(&mut runtime, Some(specifier.as_str()), true).await
            }
            .await;
            outcome.map_err(|error| {
                let rendered = runtime
                    .core()
                    .take_formatted_exception()
                    .unwrap_or_else(|| error.to_string());
                crate::error_format::format_rendered_error(&rendered, &error_fs, Some(&eval_source))
            })
        })
        .map_err(Into::into)
}

fn event_loop(enable_io: bool) -> Result<tokio::runtime::Runtime, std::io::Error> {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder.enable_time();
    #[cfg(any(
        feature = "node-net",
        feature = "node-dgram",
        feature = "node-dns",
        feature = "node-fetch",
        feature = "node-tls",
        feature = "node-http2",
        feature = "node-child-process",
        feature = "node-cluster",
    ))]
    if enable_io {
        builder.enable_io();
    }
    #[cfg(not(any(
        feature = "node-net",
        feature = "node-dgram",
        feature = "node-dns",
        feature = "node-fetch",
        feature = "node-tls",
        feature = "node-http2",
        feature = "node-child-process",
        feature = "node-cluster",
    )))]
    let _ = enable_io;
    builder.build()
}

fn isolate_runtime(
    input: Main,
    fs: &ModuleFs,
    assets: Assets,
    is_main: bool,
    allow_hooks: bool,
    invocation: Option<Invocation>,
    worker: Option<WorkerContext>,
) -> Result<Runtime, Error> {
    let files = payload_files(fs);
    let (extensions, builtins, loader) = isolate_parts(input, fs, &assets, allow_hooks);
    Runtime::with_state_init(extensions, builtins, loader.clone(), move |state| {
        state.put(assets);
        state.put(IsMainIsolate(is_main));
        state.put(loader);
        if let Some(files) = files {
            state.put(files);
        }
        if let Some(invocation) = invocation {
            state.put(invocation);
        }
        if let Some(worker) = worker {
            state.put(worker);
        }
    })
}

fn check_unsettled_top_level_await(
    runtime: &mut Runtime,
    specifier: Option<&str>,
    is_main: bool,
) -> Result<ExitCode, thinpack_core::Error> {
    if is_main && let Some(specifier) = specifier {
        let check = format!(
            "(() => {{\n  \
             if (!globalThis.__engineCore?.isModulePending?.({})) return false;\n  \
             if (globalThis.process !== undefined && globalThis.process !== null) {{\n    \
               if (globalThis.process.exitCode !== undefined) return false;\n    \
               globalThis.process.exitCode = {};\n  \
             }}\n  \
             return true;\n\
             }})()",
            thinpack_core::js_string_literal(specifier),
            UNSETTLED_TOP_LEVEL_AWAIT_EXIT_CODE,
        );
        if matches!(
            runtime.core_mut().evaluate_named("<tla-check>", &check)?,
            thinpack_engine::OpValue::Bool(true)
        ) {
            crate::write_stderr_line(format_args!(
                "Warning: Detected unsettled top-level await at {specifier}"
            ));
            return Ok(ExitCode::from(UNSETTLED_TOP_LEVEL_AWAIT_EXIT_CODE));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn recorded_exit_code(runtime: &Runtime, fallback: ExitCode) -> ExitCode {
    runtime
        .core()
        .op_state()
        .try_borrow::<thinpack_core::ProcessExitCode>()
        .and_then(|exit| exit.0)
        .map_or(fallback, |code| {
            ExitCode::from(u8::try_from(code & 0xff).expect("masked exit code fits in u8"))
        })
}

async fn drain_before_exit(
    runtime: &mut Runtime,
    is_main: bool,
) -> Result<(), thinpack_core::Error> {
    if !is_main {
        return Ok(());
    }
    while matches!(
        runtime.core_mut().evaluate_named(
            "<before-exit>",
            "(() => {\n\
               const p = globalThis.process;\n\
               if (!p || typeof p.listenerCount !== 'function' || p.listenerCount('beforeExit') === 0) return false;\n\
               try {\n\
                 p.emit('beforeExit', p.exitCode === undefined ? 0 : p.exitCode | 0);\n\
               } catch (error) {\n\
                 if (typeof p._fatalException !== 'function' || !p._fatalException(error, false)) throw error;\n\
               }\n\
               return true;\n\
             })()",
        )?,
        thinpack_engine::OpValue::Bool(true)
    ) {
        runtime.core().drain_microtasks()?;
        if !runtime.core().has_active_handles() {
            break;
        }
        runtime.run_event_loop().await?;
    }
    Ok(())
}

async fn finish_esm(
    runtime: &mut Runtime,
    specifier: Option<&str>,
    is_main: bool,
) -> Result<ExitCode, thinpack_core::Error> {
    drain_before_exit(runtime, is_main).await?;
    let fallback = check_unsettled_top_level_await(runtime, specifier, is_main)?;
    runtime.execute_script("<finish>", "__thinpack_finish()")?;
    Ok(recorded_exit_code(runtime, fallback))
}

async fn execute(
    runtime: &mut Runtime,
    entry: Option<(PathBuf, bool)>,
    is_main: bool,
) -> Result<ExitCode, thinpack_core::Error> {
    if let Some((path, true)) = entry {
        let specifier = thinpack_core::file_url(&path).map(String::from);
        runtime.run_esm_file(&path).await?;
        finish_esm(runtime, specifier.as_deref(), is_main).await
    } else {
        thinpack_loader::run(runtime)?;
        runtime.run_event_loop().await?;
        drain_before_exit(runtime, is_main).await?;
        runtime.execute_script("<finish>", "__thinpack_finish()")?;
        Ok(recorded_exit_code(runtime, ExitCode::SUCCESS))
    }
}

type RuntimeParts = (
    Vec<thinpack_engine::Extension>,
    BuiltinSources,
    Rc<thinpack_loader::EsmLoader>,
);

fn payload_files(fs: &ModuleFs) -> Option<thinpack_core::VirtualFilesRef> {
    match fs {
        ModuleFs::Host => None,
        ModuleFs::Packed(vfs) => Some(vfs.clone()),
    }
}

fn isolate_parts(main: Main, fs: &ModuleFs, assets: &Assets, allow_hooks: bool) -> RuntimeParts {
    let isolate = IsolateInputs::new(payload_files(fs));
    let mut extensions = vec![
        thinpack_loader::init(main, fs.clone()),
        thinpack_core::io::init(),
        thinpack_node_internals::init(),
        bootstrap::init(),
    ];
    extensions.extend(registry::extensions(&isolate));
    let builtins = BuiltinSources::collect(&mut extensions);
    let loader = isolate_loader(fs, assets, allow_hooks, &builtins);
    (extensions, builtins, loader)
}

fn isolate_loader(
    fs: &ModuleFs,
    assets: &Assets,
    allow_hooks: bool,
    builtins: &BuiltinSources,
) -> Rc<thinpack_loader::EsmLoader> {
    #[cfg(feature = "node-module")]
    if allow_hooks && registry::selected("module") {
        let fs = fs.clone();
        let assets = assets.clone();
        return thinpack_loader::esm_loader_with_hooks(
            fs.clone(),
            builtins.clone(),
            Box::new(move || Ok(hook_parts(&fs, &assets))),
        );
    }
    #[cfg(not(feature = "node-module"))]
    let _ = (assets, allow_hooks);
    thinpack_loader::esm_loader(fs.clone(), builtins.clone())
}

#[cfg(feature = "node-module")]
fn hook_parts(fs: &ModuleFs, assets: &Assets) -> thinpack_loader::HookRuntimeParts {
    let (extensions, builtins, loader) =
        isolate_parts(Main::Eval(String::new()), fs, assets, false);
    thinpack_loader::HookRuntimeParts {
        extensions,
        builtins,
        assets: assets.clone(),
        loader,
    }
}

fn eval_module_specifier() -> String {
    // Node's getEvalModuleUrl names eval modules file://<cwd>/[evalN]
    // (`lib/internal/process/execution.js`); each isolate starts at 1.
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let base =
        thinpack_core::file_url(&cwd).map_or_else(|| "file:///".to_owned(), |url| url.to_string());
    if base.ends_with('/') {
        format!("{base}[eval1]")
    } else {
        format!("{base}/[eval1]")
    }
}

#[cfg(feature = "node-worker-threads")]
fn run_worker(
    spec: thinpack_core::worker::WorkerSpec,
    fs: ModuleFs,
    assets: Assets,
) -> Result<(), Error> {
    let (entry, context) = spec.into_parts();
    let (input, entry_path, module_eval) = match entry {
        WorkerEntry::File(path) => {
            thinpack_core::trace::record_module(&path);
            (Main::File(path.clone()), Some(path), None)
        }
        WorkerEntry::Eval(source) => (Main::WorkerEval(source), None, None),
        WorkerEntry::ModuleEval(source) => (Main::WorkerEval(source.clone()), None, Some(source)),
        WorkerEntry::AutoEval(source) => {
            if thinpack_engine::is_esm_syntax(&source) {
                (Main::WorkerEval(source.clone()), None, Some(source))
            } else {
                (Main::WorkerEval(source), None, None)
            }
        }
    };

    event_loop(registry::needs_io())?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, false, true, None, Some(context))?;
        if let Some(source) = module_eval {
            let specifier = eval_module_specifier();
            runtime.run_esm_source(&specifier, &source).await?;
            runtime.execute_script("<finish>", "__thinpack_finish()")?;
        } else {
            let entry = entry_path.map(|path| {
                let esm = thinpack_loader::is_esm(&path, &fs);
                (path, esm)
            });
            let _ = execute(&mut runtime, entry, false).await?;
        }
        Ok(())
    })
}

fn packed_parts(pack: &Arc<Pack>) -> Result<(ModuleFs, Assets), thinpack_pack::Error> {
    let assets = Assets::from_pack(Arc::clone(pack))?;
    let fs = ModuleFs::Packed(Arc::new(Vfs::from_shared(Arc::clone(pack))?));
    Ok((fs, assets))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::is_env_flag_enabled;

    #[test]
    fn parses_no_bc_cache_env_flag_as_boolean() {
        assert!(!is_env_flag_enabled(None));
        for falsy in [
            "", "   ", "0", " 0 ", "false", " false ", "FALSE", "False", "no", "NO", "off", "OFF",
        ] {
            assert!(
                !is_env_flag_enabled(Some(OsStr::new(falsy))),
                "{falsy:?} must not disable bytecode cache"
            );
        }
        for truthy in ["1", " 1 ", "true", "TRUE", "True", "yes", "on", "custom"] {
            assert!(
                is_env_flag_enabled(Some(OsStr::new(truthy))),
                "{truthy:?} must disable bytecode cache"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;

            assert!(is_env_flag_enabled(Some(OsStr::from_bytes(b"\xff"))));
        }
    }

    #[cfg(all(
        feature = "node-async-hooks",
        feature = "node-timers",
        feature = "node-events",
        feature = "node-process",
        feature = "node-worker-threads"
    ))]
    mod runtime_core_regressions {
        use std::process::ExitCode;
        use std::sync::Once;

        use thinpack_core::Assets;
        use thinpack_engine::OpValue;
        use thinpack_loader::{Main, ModuleFs};

        use super::super::{
            UNSETTLED_TOP_LEVEL_AWAIT_EXIT_CODE, check_unsettled_top_level_await,
            eval_module_specifier, event_loop, execute, isolate_runtime, prepare_run,
        };

        fn init_host_runtime() {
            static INIT: Once = Once::new();
            INIT.call_once(|| {
                prepare_run(&ModuleFs::Host, &Assets::host());
            });
        }

        fn run_host_eval(source: &str) -> ExitCode {
            init_host_runtime();
            let fs = ModuleFs::Host;
            let assets = Assets::host();
            event_loop(false)
                .expect("build event loop")
                .block_on(async move {
                    let mut runtime = isolate_runtime(
                        Main::Eval(source.to_owned()),
                        &fs,
                        assets,
                        true,
                        false,
                        None,
                        None,
                    )
                    .expect("create runtime");
                    execute(&mut runtime, None, true)
                        .await
                        .expect("eval script failed")
                })
        }

        fn eval_esm_and_check_tla(source: &str, is_main: bool) -> (ExitCode, String) {
            init_host_runtime();
            let fs = ModuleFs::Host;
            let assets = Assets::host();
            event_loop(false)
                .expect("build event loop")
                .block_on(async move {
                    let mut runtime = isolate_runtime(
                        Main::Eval(source.to_owned()),
                        &fs,
                        assets,
                        is_main,
                        false,
                        None,
                        None,
                    )
                    .expect("create runtime");
                    let specifier = eval_module_specifier();
                    runtime
                        .run_esm_source(&specifier, source)
                        .await
                        .expect("run esm source");
                    let exit_code =
                        check_unsettled_top_level_await(&mut runtime, Some(&specifier), is_main)
                            .expect("check tla");
                    let js_exit_code = match runtime
                        .core_mut()
                        .evaluate("String(process.exitCode)")
                        .expect("read process.exitCode")
                    {
                        OpValue::Text(text) => text,
                        other => panic!("expected text, got {other:?}"),
                    };
                    (exit_code, js_exit_code)
                })
        }

        #[test]
        fn als_does_not_leak_and_isolates_concurrent_async_flows() {
            let source = r"
                const { AsyncLocalStorage, AsyncResource } = require('node:async_hooks');
                const { EventEmitter } = require('node:events');
                const assert = (cond, msg) => {
                  if (!cond) throw new Error('assertion failed: ' + msg);
                };

                (async () => {
                  const als = new AsyncLocalStorage();

                  // Repro 1: als.run() must restore context synchronously before returning.
                  const p = als.run('SECRET-TENANT-A', async () => {
                    await new Promise((r) => setTimeout(r, 15));
                    return als.getStore();
                  });
                  assert(
                    als.getStore() === undefined,
                    'als.run leaked synchronously: ' + String(als.getStore()),
                  );
                  assert((await p) === 'SECRET-TENANT-A', 'repro1 store lost across setTimeout');
                  assert(als.getStore() === undefined, 'repro1 store leaked after await');

                  // Promise spec invariants remain intact after ALS activation.
                  const resolved = Promise.resolve(1);
                  assert(resolved instanceof Promise, 'instanceof Promise');
                  assert(resolved.constructor === Promise, 'constructor === Promise');
                  assert(Promise.resolve(resolved) === resolved, 'Promise.resolve identity');

                  // Repro 2: concurrent flows stay isolated across await/timers/immediates/nextTick/microtasks.
                  let resolveShared;
                  const sharedPromise = new Promise((r) => { resolveShared = r; });
                  const syncThenable = { then(res) { res('ok'); } };

                  async function check(expected) {
                    const seen = [];
                    seen.push(als.getStore()?.id);
                    await null;
                    seen.push(als.getStore()?.id);
                    await syncThenable;
                    seen.push(als.getStore()?.id);
                    await new Promise((r) => setTimeout(r, expected === 'A' ? 15 : 5));
                    seen.push(als.getStore()?.id);
                    await new Promise((r) => setImmediate(r));
                    seen.push(als.getStore()?.id);
                    await new Promise((r) => process.nextTick(r));
                    seen.push(als.getStore()?.id);
                    await new Promise((r) => queueMicrotask(r));
                    seen.push(als.getStore()?.id);
                    await sharedPromise;
                    seen.push(als.getStore()?.id);
                    await Promise.resolve().then(() => {
                      seen.push(als.getStore()?.id);
                    });
                    for (let i = 0; i < seen.length; i++) {
                      assert(
                        seen[i] === expected,
                        `tenant ${expected} step ${i} saw ${String(seen[i])}`,
                      );
                    }
                  }

                  setTimeout(() => resolveShared('go'), 25);
                  await Promise.all([
                    als.run({ id: 'A' }, () => check('A')),
                    als.run({ id: 'B' }, () => check('B')),
                  ]);

                  // Unrelated EventEmitter listener must not observe stale ALS context.
                  const ee = new EventEmitter();
                  let listenerStore = 'NOT_CALLED';
                  ee.on('ping', () => { listenerStore = als.getStore(); });
                  ee.emit('ping');
                  assert(
                    listenerStore === undefined,
                    'unrelated EventEmitter saw stale store: ' + JSON.stringify(listenerStore),
                  );

                  // enterWith inside als.run() must not leak outside als.run().
                  await als.run('START', async () => {
                    als.enterWith('MUTATED');
                    await null;
                    assert(als.getStore() === 'MUTATED', 'enterWith lost across await');
                  });
                  assert(als.getStore() === undefined, 'enterWith leaked outside als.run');

                  // AsyncResource.bind preserves capture-time context.
                  const bound = als.run('BOUND', () => AsyncResource.bind(() => als.getStore()));
                  assert(als.run('CALLER', () => bound()) === 'BOUND', 'AsyncResource.bind');
                })().catch((error) => {
                  throw error;
                });
            ";

            let code = run_host_eval(source);
            assert_eq!(code, ExitCode::SUCCESS);
        }

        #[test]
        fn next_tick_preserves_microtask_atomicity_in_cjs_and_esm() {
            let cjs = r"
                const order = [];
                setTimeout(() => order.push('timeout0'), 0);
                setImmediate(() => order.push('immediate'));
                Promise.resolve().then(() => {
                  order.push('promise1');
                  process.nextTick(() => order.push('nextTick-in-promise'));
                });
                queueMicrotask(() => order.push('microtask'));
                Promise.resolve().then(() => order.push('promise2'));
                process.nextTick(() => order.push('nextTick1'));
                process.nextTick(() => order.push('nextTick2'));
                setTimeout(() => {
                  // Top-level `setTimeout(..., 0)` (1 ms clamp) vs `setImmediate` depends on
                  // whether >= 1 ms elapsed before entering the timer phase, matching Node.js;
                  // the microtask/nextTick checkpoint prefix is strictly ordered.
                  const prefix = 'nextTick1,nextTick2,promise1,microtask,promise2,nextTick-in-promise';
                  const actual = order.join(',');
                  if (actual !== `${prefix},immediate,timeout0` && actual !== `${prefix},timeout0,immediate`) {
                    throw new Error(`order mismatch:\nexpected: ${prefix},(immediate,timeout0|timeout0,immediate)\nactual:   ${actual}`);
                  }
                }, 20);
            ";
            let code = run_host_eval(cjs);
            assert_eq!(code, ExitCode::SUCCESS);

            // ESM top-level runs inside a microtask job, matching Node.js ordering.
            let esm = r"
                const top = [];
                process.nextTick(() => top.push('nextTick'));
                Promise.resolve().then(() => {
                  top.push('promise');
                  process.nextTick(() => top.push('nextTick-from-promise'));
                });
                queueMicrotask(() => top.push('microtask'));
                await new Promise((r) => setTimeout(r, 10));
                const afterAwait = [];
                process.nextTick(() => afterAwait.push('nextTick'));
                Promise.resolve().then(() => afterAwait.push('promise'));
                queueMicrotask(() => afterAwait.push('microtask'));
                await new Promise((r) => setTimeout(r, 10));
                if (top.join(',') !== 'promise,microtask,nextTick,nextTick-from-promise') {
                  throw new Error('ESM top mismatch: ' + top.join(','));
                }
                if (afterAwait.join(',') !== 'promise,microtask,nextTick') {
                  throw new Error('ESM afterAwait mismatch: ' + afterAwait.join(','));
                }
            ";
            let (esm_code, js_exit) = eval_esm_and_check_tla(esm, true);
            assert_eq!(esm_code, ExitCode::SUCCESS);
            assert_eq!(js_exit, "undefined");
        }

        #[test]
        fn unsettled_top_level_await_sets_exit_code_13_and_respects_overrides() {
            let (code, js_exit) = eval_esm_and_check_tla(
                "await new Promise(() => {}); globalThis.unreachable = true;",
                true,
            );
            assert_eq!(code, ExitCode::from(UNSETTLED_TOP_LEVEL_AWAIT_EXIT_CODE));
            assert_eq!(js_exit, "13");

            let (code, js_exit) =
                eval_esm_and_check_tla("process.exitCode = 42; await new Promise(() => {});", true);
            assert_eq!(code, ExitCode::SUCCESS);
            assert_eq!(js_exit, "42");

            let (code, js_exit) =
                eval_esm_and_check_tla("process.exitCode = 0; await new Promise(() => {});", true);
            assert_eq!(code, ExitCode::SUCCESS);
            assert_eq!(js_exit, "0");

            let (code, js_exit) = eval_esm_and_check_tla("await Promise.resolve(1);", true);
            assert_eq!(code, ExitCode::SUCCESS);
            assert_eq!(js_exit, "undefined");

            // Worker isolate (`is_main == false`) must not trigger exit 13.
            let (code, js_exit) = eval_esm_and_check_tla("await new Promise(() => {});", false);
            assert_eq!(code, ExitCode::SUCCESS);
            assert_eq!(js_exit, "undefined");
        }

        #[test]
        fn atomics_wait_async_worker_notify_keeps_event_loop_alive() {
            let source = r"
                const { Worker } = require('node:worker_threads');
                const sab = new SharedArrayBuffer(4);
                const view = new Int32Array(sab);
                let resolved = null;
                const w = Atomics.waitAsync(view, 0, 0);
                if (!w.async) throw new Error('expected async waitAsync');
                w.value.then((status) => {
                  resolved = [status, Atomics.load(view, 0)];
                });
                const worker = new Worker(
                  `const { workerData } = require('node:worker_threads');
                   const v = new Int32Array(workerData);
                   setTimeout(() => {
                     Atomics.store(v, 0, 99);
                     Atomics.notify(v, 0, 1);
                   }, 25);`,
                  { eval: true, workerData: sab },
                );
                worker.unref();
                process.on('exit', () => {
                  if (!resolved || resolved[0] !== 'ok' || resolved[1] !== 99) {
                    throw new Error('waitAsync lost wakeup: ' + JSON.stringify(resolved));
                  }
                });
            ";
            let code = run_host_eval(source);
            assert_eq!(code, ExitCode::SUCCESS);
        }

        #[test]
        fn global_this_hides_internal_thinpack_properties() {
            let source = r"
                const { AsyncLocalStorage } = require('node:async_hooks');
                const als = new AsyncLocalStorage();
                als.run('x', () => {
                  const t = setTimeout(() => {}, 10);
                  clearTimeout(t);
                });
                const leaked = Object.keys(globalThis).filter(
                  (key) => key === '__thinpack_async_hooks_active' || key === '__thinpack_timers',
                );
                if (leaked.length !== 0) {
                  throw new Error('enumerable internal globals leaked: ' + leaked.join(','));
                }
                const hooksDesc = Object.getOwnPropertyDescriptor(
                  globalThis,
                  '__thinpack_async_hooks_active',
                );
                const timersDesc = Object.getOwnPropertyDescriptor(
                  globalThis,
                  '__thinpack_timers',
                );
                if (!hooksDesc || hooksDesc.enumerable !== false) {
                  throw new Error('__thinpack_async_hooks_active must be non-enumerable');
                }
                if (!timersDesc || timersDesc.enumerable !== false) {
                  throw new Error('__thinpack_timers must be non-enumerable');
                }
            ";
            let code = run_host_eval(source);
            assert_eq!(code, ExitCode::SUCCESS);
        }
    }
}
