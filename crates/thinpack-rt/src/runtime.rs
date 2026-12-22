use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use thinpack_core::worker::{WorkerContext, WorkerEntry};
use thinpack_core::{
    Assets, BACKEND, BuiltinSources, Error, Invocation, IsMainIsolate, IsolateInputs, Runtime,
};
use thinpack_loader::{Main, ModuleFs};
use thinpack_pack::Pack;
use thinpack_resolve::FileSystem;
use thinpack_vfs::Vfs;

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

/// Environment keys the packed runtime consumes and removes before user code runs.
const FORK_ENTRY_ENV: &str = "THINPACK_INTERNAL_FORK_ENTRY";
const FORK_ARGV0_ENV: &str = "THINPACK_INTERNAL_FORK_ARGV0";
const FORK_EXEC_ARGV_ENV: &str = "THINPACK_INTERNAL_FORK_EXEC_ARGV";
const NODE_QUERY_ENV: &str = "THINPACK_INTERNAL_NODE_QUERY";
const SELF_EXEC_ENV: &str = "THINPACK_INTERNAL_SELF_EXEC";
const SELF_SCRIPT_ENV: &str = "THINPACK_INTERNAL_SELF_SCRIPT";
/// One self-exec carrying Node CLI options is indistinguishable from an app's
/// own leading `--require`/`--import` option; a second nested one is re-execution
/// and is rejected before the app can spawn again.
const SELF_EXEC_DEPTH_LIMIT: u32 = 2;

pub(crate) fn run_packed(pack: &Arc<Pack>) -> ExitCode {
    // `child_process.fork` and script-target self-spawns ask the same executable
    // to run a different module. Read the request before the pack is validated
    // and remove it so user code never observes the runtime's internal variables.
    let fork_entry = std::env::var_os(FORK_ENTRY_ENV).map(PathBuf::from);
    let fork_argv0 = std::env::var(FORK_ARGV0_ENV).ok();
    let fork_exec_argv = std::env::var(FORK_EXEC_ARGV_ENV).ok();
    let node_query = std::env::var(NODE_QUERY_ENV).ok();
    let self_script = std::env::var_os(SELF_SCRIPT_ENV).is_some();
    let self_exec_depth = std::env::var(SELF_EXEC_ENV)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    // SAFETY: startup is single-threaded and no user code has run yet.
    unsafe {
        std::env::remove_var(FORK_ENTRY_ENV);
        std::env::remove_var(FORK_ARGV0_ENV);
        std::env::remove_var(FORK_EXEC_ARGV_ENV);
        std::env::remove_var(NODE_QUERY_ENV);
        std::env::remove_var(SELF_EXEC_ENV);
        std::env::remove_var(SELF_SCRIPT_ENV);
    }

    if let Err(error) = validate_pack(pack) {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }

    if node_query.as_deref() == Some("--v8-options") {
        // v8flags calls `process.execPath --v8-options` to discover flags. The
        // runtime has no V8, so report an empty option table with the section
        // marker that parser searches for; allowedNodeEnvironmentFlags still
        // supplies Node's policy flags.
        println!("The following syntax for options is accepted (both '-' and '--' are ok):");
        println!();
        println!("Options:");
        return ExitCode::SUCCESS;
    }

    if self_exec_depth >= SELF_EXEC_DEPTH_LIMIT {
        eprintln!(
            "packed executable cannot start: nested self-re-exec through process.execPath \
             with Node CLI options (--require, --import, --loader) is not supported; \
             the runtime does not interpret Node CLI options"
        );
        return ExitCode::FAILURE;
    }

    if let Some(library) = pack.asset(thinpack_pack::WASM_LIBRARY_ASSET) {
        thinpack_core::install_wasm_library(library.into_owned());
    }

    let (fs, assets) = match packed_parts(pack) {
        Ok(parts) => parts,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let (input, invocation) = fork_entry.map_or_else(
        || {
            script_argument(&fs, self_script).map_or_else(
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
                    exec_argv: fork_exec_argv
                        .map_or_default(|value| value.split('\0').map(str::to_owned).collect()),
                    self_exec_depth,
                    script_argv_consumed: 0,
                },
            )
        },
    );
    match run(input, fs, assets, Some(invocation)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

struct ScriptArgument {
    /// The resolved script file the runtime executes as the main module.
    path: PathBuf,
    /// The script path as Node exposes it at `process.argv[1]`.
    label: String,
    /// Leading OS arguments consumed from `process.argv`: 1 for `app script`,
    /// 2 for `app -- script`.
    consumed: u8,
}

/// Resolves the first OS argument as a JavaScript script target, matching
/// Node's `node script.js` and `node -- script.js` file-as-script behavior.
///
/// Direct invocation only recognizes payload scripts (`/app/...`) so ordinary
/// app arguments such as host `.js` files stay arguments. A self-spawn marked
/// by `child_process` through `SELF_SCRIPT_ENV` may also name a host file.
fn script_argument(fs: &ModuleFs, self_script: bool) -> Option<ScriptArgument> {
    let mut arguments = std::env::args_os().skip(1);
    let first = arguments.next()?;
    let (argument, consumed) = if first.to_str() == Some("--") {
        (arguments.next()?, 2)
    } else {
        (first, 1)
    };
    let argument = argument.to_str()?;
    if argument.is_empty() || (consumed == 1 && argument.starts_with('-')) {
        return None;
    }
    let base = payload_script_path(argument).or_else(|| {
        if !self_script {
            return None;
        }
        let path = Path::new(argument);
        if path.is_absolute() {
            return Some(thinpack_resolve::normalize(path));
        }
        std::env::current_dir()
            .ok()
            .map(|cwd| thinpack_resolve::normalize(&cwd.join(path)))
    })?;
    let path = resolve_script_file(fs, &base)?;
    Some(ScriptArgument {
        path,
        label: fs.js_path(&base),
        consumed,
    })
}

/// Resolves an entry path the way Node does: the exact file first, then
/// `.js`, `.json`, and `.node` in order. Only JavaScript entries dispatch;
/// other existing payload files remain app arguments.
fn resolve_script_file(fs: &ModuleFs, base: &Path) -> Option<PathBuf> {
    if fs.is_file(base) {
        return thinpack_resolve::is_javascript(base).then(|| base.to_path_buf());
    }
    for extension in ["js", "json", "node"] {
        let mut name = base.as_os_str().to_os_string();
        name.push(".");
        name.push(extension);
        let candidate = PathBuf::from(name);
        if fs.is_file(&candidate) {
            return thinpack_resolve::is_javascript(&candidate).then_some(candidate);
        }
    }
    None
}

#[cfg(not(any(windows, test)))]
fn payload_script_path(argument: &str) -> Option<PathBuf> {
    let path = Path::new(argument);
    if !path.starts_with(thinpack_vfs::ROOT) {
        return None;
    }
    let normalized = thinpack_resolve::normalize(path);
    normalized
        .starts_with(thinpack_vfs::ROOT)
        .then_some(normalized)
}

/// Normalizes Windows spellings of payload paths (`C:\app\...`, `\app\...`)
/// to the POSIX `/app/...` namespace, like the payload executable staging path.
#[cfg(any(windows, test))]
fn payload_script_path(argument: &str) -> Option<PathBuf> {
    let bytes = argument.as_bytes();
    let path = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &argument[2..]
    } else {
        argument
    };
    let rest = path.strip_prefix(['/', '\\'])?;
    let mut segments = rest.split(['/', '\\']);
    let root = segments.next()?;
    if !root.eq_ignore_ascii_case(thinpack_vfs::ROOT.trim_start_matches('/')) {
        return None;
    }
    let mut normalized = PathBuf::from(thinpack_vfs::ROOT);
    for segment in segments {
        match segment {
            "" | "." => {}
            ".." => {
                if !normalized.pop() || !normalized.starts_with(thinpack_vfs::ROOT) {
                    return None;
                }
            }
            segment => normalized.push(segment),
        }
    }
    Some(normalized)
}

pub(crate) fn warm_from_executable(path: &Path) -> Result<usize, Box<dyn std::error::Error>> {
    let pack = thinpack_pack::read_from_executable(path)?
        .ok_or_else(|| format!("{} is not a packed executable", path.display()))?;
    warm(&Arc::new(pack))
}

pub(crate) fn warm(pack: &Arc<Pack>) -> Result<usize, Box<dyn std::error::Error>> {
    validate_pack(pack)?;
    crate::cache::prepare_bytecode_cache();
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
        let mut runtime = isolate_runtime(input, &fs, assets, false, None, None)?;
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

pub(crate) fn run(
    input: Main,
    fs: ModuleFs,
    assets: Assets,
    invocation: Option<Invocation>,
) -> Result<(), Box<dyn std::error::Error>> {
    crate::cache::prepare_bytecode_cache();
    #[cfg(feature = "node-worker-threads")]
    if registry::selected("worker_threads") {
        let worker_fs = fs.clone();
        let worker_assets = assets.clone();
        thinpack_core::worker::install_boot(move |spec| {
            run_worker(spec, worker_fs.clone(), worker_assets.clone())
        });
    }

    let entry = match &input {
        Main::File(path) => Some((path.clone(), thinpack_loader::is_esm(path, &fs))),
        Main::Eval(_) | Main::WorkerEval(_) => None,
    };
    event_loop(registry::needs_io())?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, true, invocation, None)?;
        execute(&mut runtime, entry).await
    })?;
    Ok(())
}

fn event_loop(enable_io: bool) -> Result<tokio::runtime::Runtime, std::io::Error> {
    let mut builder = tokio::runtime::Builder::new_current_thread();
    builder.enable_time();
    #[cfg(any(
        feature = "node-net",
        feature = "node-dgram",
        feature = "node-dns",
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
    invocation: Option<Invocation>,
    worker: Option<WorkerContext>,
) -> Result<Runtime, Error> {
    let files = payload_files(fs);
    let (extensions, builtins, loader) = isolate_parts(input, fs, &assets, true);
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

#[cfg(feature = "node-worker-threads")]
fn worker_eval_module_specifier() -> String {
    // Node's getEvalModuleUrl names eval modules file://<cwd>/[evalN]
    // (`lib/internal/process/execution.js`); each worker isolate starts at 1.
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
    let context = spec.context();
    let (input, entry, module_eval) = match spec.entry {
        WorkerEntry::File(path) => {
            let esm = thinpack_loader::is_esm(&path, &fs);
            (Main::File(path.clone()), Some((path, esm)), None)
        }
        WorkerEntry::Eval(source) => (Main::WorkerEval(source), None, None),
        WorkerEntry::ModuleEval(source) => (Main::WorkerEval(source.clone()), None, Some(source)),
    };

    event_loop(registry::needs_io())?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, false, None, Some(context))?;
        if let Some(source) = module_eval {
            let specifier = worker_eval_module_specifier();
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
