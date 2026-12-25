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

fn decode_fork_exec_argv(raw: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\x1f' => items.push(std::mem::take(&mut current)),
            '\\' => match chars.next() {
                Some('s') => current.push('\x1f'),
                Some(escaped) => current.push(escaped),
                None => current.push('\\'),
            },
            _ => current.push(ch),
        }
    }
    items.push(current);
    items
}

fn take_startup_env() -> StartupEnv {
    // `child_process.fork` and script-target self-spawns ask the same executable
    // to run a different module. Read the request before the pack is validated
    // and remove it so user code never observes the runtime's internal variables.
    let env = StartupEnv {
        fork_entry: std::env::var_os(internal_env::FORK_ENTRY).map(PathBuf::from),
        fork_argv0: std::env::var(internal_env::FORK_ARGV0).ok(),
        fork_exec_argv: std::env::var(internal_env::FORK_EXEC_ARGV)
            .ok()
            .map_or_default(|value| decode_fork_exec_argv(&value)),
        node_query: std::env::var(internal_env::NODE_QUERY).ok(),
        self_script: std::env::var_os(internal_env::SELF_SCRIPT).is_some(),
        self_exec_depth: std::env::var(internal_env::SELF_EXEC)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0),
    };
    // SAFETY: startup is single-threaded and no user code has run yet.
    unsafe {
        for key in internal_env::ALL {
            std::env::remove_var(key);
        }
    }
    env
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
    let startup = take_startup_env();

    if let Err(error) = validate_pack(pack) {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }

    if let Some(code) = handle_node_query(startup.node_query.as_deref()) {
        return code;
    }

    if startup.self_exec_depth >= SELF_EXEC_DEPTH_LIMIT {
        eprintln!(
            "packed executable cannot start: nested self-re-exec through process.execPath \
             with Node CLI options (--require, --import, --loader) is not supported; \
             the runtime does not interpret Node CLI options"
        );
        return ExitCode::FAILURE;
    }

    let parsed = match read_env_files(
        &startup.fork_exec_argv,
        startup.fork_entry.is_none() && startup.self_script,
    ) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let self_action = parsed.action;
    let env_files = parsed.env_files;
    let script_offset = parsed.script_offset;

    if matches!(self_action, Some(SelfExecAction::Version)) {
        println!("{NODE_VERSION}");
        return ExitCode::SUCCESS;
    }

    if let Err(error) = load_env_files(&env_files) {
        eprintln!("{error}");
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
            eprintln!("{error}");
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
    match run(input, fs, assets, Some(invocation)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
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
    if is_env_flag_enabled(std::env::var_os("THINPACK_NO_BC_CACHE").as_deref()) {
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

pub(crate) fn run(
    input: Main,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
) -> Result<(), Box<dyn std::error::Error>> {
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
) -> Result<(), Box<dyn std::error::Error>> {
    run_with_eval_source(Main::Eval(source), fs, assets, invocation, None)
}

fn run_with_eval_source(
    input: Main,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
    eval_source: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    prepare_run(&fs, &assets);
    let entry = match &input {
        Main::File(path) => Some((path.clone(), thinpack_loader::is_esm(path, &fs))),
        Main::Eval(_) | Main::WorkerEval(_) => None,
    };
    let error_fs = fs.clone();
    event_loop(registry::needs_io())?
        .block_on(async move {
            let mut runtime = isolate_runtime(input, &fs, assets, true, true, invocation, None)
                .map_err(|error| error.to_string())?;
            execute(&mut runtime, entry).await.map_err(|error| {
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
) -> Result<(), Box<dyn std::error::Error>> {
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
                runtime.execute_script("<finish>", "__thinpack_finish()")?;
                Ok::<(), Error>(())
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

async fn execute(
    runtime: &mut Runtime,
    entry: Option<(PathBuf, bool)>,
) -> Result<(), thinpack_core::Error> {
    if let Some((path, true)) = entry {
        runtime.run_esm_file(&path).await?;
    } else {
        thinpack_loader::run(runtime)?;
        runtime.run_event_loop().await?;
    }
    runtime.execute_script("<finish>", "__thinpack_finish()")?;
    Ok(())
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
    let (input, entry, module_eval) = match entry {
        WorkerEntry::File(path) => {
            let esm = thinpack_loader::is_esm(&path, &fs);
            (Main::File(path.clone()), Some((path, esm)), None)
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
            Ok(())
        } else {
            execute(&mut runtime, entry).await
        }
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

    use super::{decode_fork_exec_argv, is_env_flag_enabled};

    #[test]
    fn decodes_escaped_fork_exec_argv_entries() {
        assert_eq!(
            decode_fork_exec_argv("--title=worker"),
            vec!["--title=worker"]
        );
        assert_eq!(
            decode_fork_exec_argv("--env-file=C:\\\\dir\\\\test.env\x1fa\\sb\x1fc\\\\sd\x1f"),
            vec![r"--env-file=C:\dir\test.env", "a\x1fb", r"c\sd", ""]
        );
    }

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
}
