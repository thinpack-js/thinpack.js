use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::rc::Rc;
use std::sync::Arc;

use thinpack_core::worker::WorkerContext;
use thinpack_core::{
    Assets, BACKEND, BuiltinSources, Error, Invocation, IsMainIsolate, IsolateInputs, Runtime,
};
use thinpack_loader::{Main, ModuleFs};
use thinpack_pack::Pack;
use thinpack_vfs::Vfs;

use crate::{bootstrap, registry};

/// Checks that this build can execute or warm `pack`.
///
/// A packed executable and the host `warm-cache` command both use this check, so a
/// payload is never warmed by a template other than the one that produced it.
fn validate_pack(pack: &Pack) -> Result<(), String> {
    let enabled = registry::enabled();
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

    let missing: Vec<&str> = pack
        .manifest
        .capabilities
        .iter()
        .map(String::as_str)
        .filter(|capability| !enabled.contains(capability))
        .collect();

    if !missing.is_empty() {
        return Err(format!(
            "this build is missing required capabilities: {}\n\
             pack with a runtime that provides them",
            missing.join(", ")
        ));
    }
    Ok(())
}

pub(crate) fn run_packed(pack: &Arc<Pack>) -> ExitCode {
    if let Err(error) = validate_pack(pack) {
        eprintln!("{error}");
        return ExitCode::FAILURE;
    }

    let input = Main::File(PathBuf::from(&pack.manifest.entry));
    let (fs, assets) = match packed_parts(pack) {
        Ok(parts) => parts,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let invocation = Invocation(
        std::env::args_os()
            .next()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
    );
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
    event_loop()?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, false, None, None)?;
        for (name, source) in scripts {
            runtime.execute_script(&name, source)?;
        }
        for path in modules {
            runtime.precompile_esm(&path).await?;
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
        Main::Eval(_) => None,
    };
    event_loop()?.block_on(async move {
        let mut runtime = isolate_runtime(input, &fs, assets, true, invocation, None)?;
        execute(&mut runtime, entry).await
    })?;
    Ok(())
}

fn event_loop() -> Result<tokio::runtime::Runtime, std::io::Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .enable_io()
        .build()
}

fn isolate_runtime(
    input: Main,
    fs: &ModuleFs,
    assets: Assets,
    is_main: bool,
    invocation: Option<Invocation>,
    worker: Option<WorkerContext>,
) -> Result<Runtime, Error> {
    let (extensions, builtins, loader) = isolate_parts(input, fs, &assets, true)?;
    Runtime::with_state_init(extensions, builtins, loader.clone(), move |state| {
        state.put(assets);
        state.put(IsMainIsolate(is_main));
        state.put(loader);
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
    runtime.execute_script("<finish>", "__thinpack_finish()".to_owned())?;
    Ok(())
}

type RuntimeParts = (
    Vec<thinpack_engine::Extension>,
    BuiltinSources,
    Rc<thinpack_loader::EsmLoader>,
);

fn isolate_parts(
    main: Main,
    fs: &ModuleFs,
    assets: &Assets,
    allow_hooks: bool,
) -> Result<RuntimeParts, Error> {
    let files: Option<thinpack_core::VirtualFilesRef> = match fs {
        ModuleFs::Host => None,
        ModuleFs::Packed(vfs) => Some(vfs.clone()),
    };
    let isolate = IsolateInputs::new(files);
    let mut extensions = vec![
        thinpack_loader::init(main, fs.clone()),
        thinpack_core::io::init(),
        thinpack_node_internals::init(),
        bootstrap::init(),
    ];
    extensions.extend(capability_extensions(&isolate));
    let builtins = BuiltinSources::collect(&mut extensions)?;
    let loader = isolate_loader(fs, assets, allow_hooks, &builtins);
    Ok((extensions, builtins, loader))
}

fn capability_extensions(isolate: &IsolateInputs) -> Vec<thinpack_engine::Extension> {
    let mut extensions = registry::extensions(isolate);
    // The registry lists the shared child layer before module extensions.
    // Its IPC startup script needs the process global.
    if let Some(child) = extensions
        .iter()
        .position(|ext| ext.name == "thinpack_child")
        && let Some(process) = extensions[child..]
            .iter()
            .position(|ext| ext.name == "thinpack_node_process")
    {
        extensions[child..=child + process].rotate_left(1);
    }
    extensions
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
            Box::new(move || hook_parts(&fs, &assets)),
        );
    }
    #[cfg(not(feature = "node-module"))]
    let _ = (assets, allow_hooks);
    thinpack_loader::esm_loader(fs.clone(), builtins.clone())
}

#[cfg(feature = "node-module")]
fn hook_parts(fs: &ModuleFs, assets: &Assets) -> Result<thinpack_loader::HookRuntimeParts, String> {
    let (extensions, builtins, loader) =
        isolate_parts(Main::Eval(String::new()), fs, assets, false)
            .map_err(|error| error.to_string())?;
    Ok(thinpack_loader::HookRuntimeParts {
        extensions,
        builtins,
        assets: assets.clone(),
        loader,
    })
}

#[cfg(feature = "node-worker-threads")]
fn run_worker(
    spec: thinpack_core::worker::WorkerSpec,
    fs: ModuleFs,
    assets: Assets,
) -> Result<(), Error> {
    let context = spec.context();
    let entry = spec.script;
    let esm = thinpack_loader::is_esm(&entry, &fs);

    event_loop()?.block_on(async move {
        let mut runtime = isolate_runtime(
            Main::File(entry.clone()),
            &fs,
            assets,
            false,
            None,
            Some(context),
        )?;
        execute(&mut runtime, Some((entry, esm))).await
    })
}

fn packed_parts(pack: &Arc<Pack>) -> Result<(ModuleFs, Assets), thinpack_pack::Error> {
    let assets = Assets::from_pack(Arc::clone(pack))?;
    let fs = ModuleFs::Packed(Arc::new(Vfs::from_shared(Arc::clone(pack))?));
    Ok((fs, assets))
}
