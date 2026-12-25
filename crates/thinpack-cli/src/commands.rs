use std::path::Path;
use std::process::{Command, ExitStatus};

use anyhow::{Context as _, Result, anyhow};

use crate::bundle;
use crate::capabilities::{analyze_entry, print_capabilities, with_analysis_error_hint};
use crate::config;
use crate::link_kit::{self, Selection};
use crate::options::{PackOptions, RunOptions, TargetArgs, TargetCommand};
use crate::templates;

pub(crate) fn pack_command(mut options: PackOptions) -> Result<()> {
    if let Some(loaded) = config::load_config(&options.common)? {
        config::apply_pack_config(&mut options, &loaded);
    }

    let analyzed = analyze_entry(&options.common, Some(&options))?;

    if options.list_capabilities {
        print_capabilities(
            &analyzed.analysis,
            &analyzed.capabilities,
            &options.common.with,
            &analyzed.root,
        );
        return Ok(());
    }

    let target = analyzed
        .target
        .expect("pack analysis always resolves a target");
    let output = options
        .output
        .take()
        .unwrap_or_else(|| bundle::default_output(&analyzed.entry, target));
    bundle::check_output(&analyzed.entry, &output)?;

    let (runtime, wasm_library) =
        bundle::Runtime::resolve(&options, target, &analyzed.capabilities)?;
    if uses_wasm(&analyzed.capabilities) {
        let library = wasm_library.ok_or_else(|| {
            anyhow!(
                "this app uses WebAssembly, but this link kit has no bundled WAMR shared \
                 library; static musl binaries cannot dlopen one, and dynamically linked \
                 targets need a kit built with its WAMR library (or THINPACK_WAMR_LIB)"
            )
        })?;
        options.assets.push(crate::options::AssetInput {
            key: thinpack_pack::WASM_LIBRARY_ASSET.to_owned(),
            path: library,
        });
    }
    let compression = options.compression();
    // Consume `analyzed.analysis` by value so its `contents` and `stripped`
    // buffers drop before Brotli compression runs in `bundle::write`.
    let bundle = bundle::build(
        &analyzed.root,
        &analyzed.entry,
        &analyzed.capabilities,
        runtime.info(),
        analyzed.analysis,
        &options.assets,
        &options.common.conditions,
        options.common.strict,
        compression,
        options.bytecode_cache,
    )
    .map_err(with_analysis_error_hint)?;
    let (payload_len, total) = bundle::write(
        &runtime,
        &bundle.manifest,
        &bundle.blob,
        compression,
        &output,
    )?;

    println!(
        "packed {} files, {} capabilities ({} bytes payload, {} bytes total) -> {}",
        bundle.manifest.files.len(),
        bundle.manifest.capabilities.len(),
        payload_len,
        total,
        output.display()
    );
    Ok(())
}

pub(crate) fn warm_cache_command(packed: &Path) -> Result<i32> {
    let manifest = thinpack_pack::read_manifest_from_executable(packed)?
        .ok_or_else(|| anyhow!("{} is not a packed executable", packed.display()))?;
    let template = link_kit::resolve_artifact(packed, &manifest)?;
    let status = Command::new(&template.path)
        .arg("--warm-cache")
        .arg(packed)
        .status()
        .with_context(|| template.path.display().to_string())?;
    Ok(exit_code(status))
}

pub(crate) fn run_command(mut options: RunOptions) -> Result<i32> {
    if let Some(loaded) = config::load_config(&options.common)? {
        config::apply_common_config(&mut options.common, &loaded);
    }

    let analyzed = analyze_entry(&options.common, None)?;
    let use_exact = options.exact_capabilities || !options.common.without.is_empty();

    let (runtime_path, wasm_library) = if !use_exact && !link_kit::has_host_link_kit() {
        if let Some(sibling) =
            link_kit::find_sibling_dev_runtime(options.common.backend, &analyzed.capabilities)
        {
            let wasm_lib = std::env::var_os("THINPACK_WAMR_LIB")
                .filter(|value| !value.is_empty())
                .map(std::path::PathBuf::from);
            (sibling.path, wasm_lib)
        } else {
            let selection =
                Selection::open_host_dev(options.common.backend, &analyzed.capabilities)?;
            let wasm_library = selection.wasm_library();
            let template = selection.resolve(&thinpack_secure_fs::cache_root()?)?;
            (template.path, wasm_library)
        }
    } else if use_exact {
        let selection = Selection::open_host(options.common.backend, &analyzed.capabilities)?;
        let wasm_library = uses_wasm(&analyzed.capabilities)
            .then(|| selection.wasm_library())
            .flatten();
        let template = selection.resolve(&thinpack_secure_fs::cache_root()?)?;
        (template.path, wasm_library)
    } else {
        let selection = Selection::open_host_dev(options.common.backend, &analyzed.capabilities)?;
        let wasm_library = selection.wasm_library();
        let template = selection.resolve(&thinpack_secure_fs::cache_root()?)?;
        (template.path, wasm_library)
    };

    let mut command = Command::new(&runtime_path);
    command.arg(analyzed.entry).args(&options.rest);
    if options.common.conditions.is_empty() {
        command.env_remove("THINPACK_INTERNAL_CONDITIONS");
    } else {
        command.env(
            "THINPACK_INTERNAL_CONDITIONS",
            options.common.conditions.join(","),
        );
    }
    if let Some(library) = wasm_library {
        command.env("THINPACK_INTERNAL_WAMR_LIB", library);
    }
    let status = command
        .status()
        .with_context(|| runtime_path.display().to_string())?;
    Ok(exit_code(status))
}

fn uses_wasm(capabilities: &[&thinpack_caps::Module]) -> bool {
    capabilities.iter().any(|module| module.name == "wasm")
}

/// Shells report a process killed by a signal as `128 + signal`.
#[cfg(unix)]
fn exit_code(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;

    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

/// Windows termination has no signal component to report.
#[cfg(not(unix))]
fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

pub(crate) fn templates_command() -> Result<()> {
    let root = thinpack_secure_fs::cache_root()?;
    let mut entries = link_kit::cached_runtimes(&root, None)
        .filter_map(|path| {
            let cached = templates::inspect_cached(&path, None, None).ok()?;
            Some((cached, path))
        })
        .collect::<Vec<_>>();
    if entries.is_empty() {
        println!("no templates cached yet");
        return Ok(());
    }
    println!(
        "{:<10} {:<8} {:<28} {:>9}  path",
        "version", "backend", "target", "modules"
    );
    entries.sort_unstable_by(|left, right| left.1.cmp(&right.1));
    for (cached, path) in entries {
        println!(
            "{:<10} {:<8} {:<28} {:>9}  {}",
            cached.info.version,
            cached.info.backend,
            cached.target,
            cached.info.capabilities.len(),
            path.display()
        );
    }
    Ok(())
}

pub(crate) fn target_command(args: TargetArgs) -> Result<()> {
    let cache_root = thinpack_secure_fs::cache_root()?;
    let version = env!("CARGO_PKG_VERSION");
    match args.command {
        TargetCommand::List => {
            let exe_dir = link_kit::exe_dir();
            let statuses =
                thinpack_link::kit_fetch::list_targets(&cache_root, version, exe_dir.as_deref());
            let target_width = statuses
                .iter()
                .map(|status| status.target.triple.len())
                .max()
                .unwrap_or(6)
                .max("target".len());
            let alias_strings: Vec<String> = statuses
                .iter()
                .map(|status| status.target.aliases().join(", "))
                .collect();
            let alias_width = alias_strings
                .iter()
                .map(String::len)
                .max()
                .unwrap_or(7)
                .max("aliases".len());
            println!(
                "{:<target_width$}  {:<alias_width$}  status",
                "target", "aliases"
            );
            for (status, aliases) in statuses.iter().zip(&alias_strings) {
                let state = match (&status.installed, status.is_host) {
                    (Some(kit), true) => match kit.location {
                        thinpack_link::KitLocation::Bundled => "installed (host, bundled)",
                        thinpack_link::KitLocation::Cached => "installed (host, cached)",
                    },
                    (Some(kit), false) => match kit.location {
                        thinpack_link::KitLocation::Bundled => "installed (bundled)",
                        thinpack_link::KitLocation::Cached => "installed (cached)",
                    },
                    (None, true) => "not installed (host)",
                    (None, false) => "not installed",
                };
                println!(
                    "{:<target_width$}  {:<alias_width$}  {state}",
                    status.target.triple, aliases
                );
            }
        }
        TargetCommand::Add(add) => {
            let config = thinpack_link::FetchConfig::from_env(cache_root, version, add.offline);
            let result =
                thinpack_link::kit_fetch::add_kit_with_reporter(&config, add.target, |event| {
                    link_kit::report_fetch_event(&event);
                })
                .map_err(anyhow::Error::msg)?;
            match result.status {
                thinpack_link::InstallStatus::AlreadyCached => {
                    println!(
                        "{} ({}) is already installed at {}",
                        add.target.triple,
                        add.target.short_name(),
                        result.path.display()
                    );
                }
                thinpack_link::InstallStatus::Downloaded { archive, bytes } => {
                    println!(
                        "installed {} ({archive}, {}) -> {}",
                        add.target.triple,
                        link_kit::format_mib(bytes),
                        result.path.display()
                    );
                }
            }
        }
        TargetCommand::Remove(remove) => {
            let result = thinpack_link::kit_fetch::remove_kit(&cache_root, version, remove.target)
                .map_err(anyhow::Error::msg)?;
            match result {
                thinpack_link::RemoveKitResult::Removed(path) => {
                    println!(
                        "removed {} link kit ({})",
                        remove.target.triple,
                        path.display()
                    );
                }
                thinpack_link::RemoveKitResult::NotInstalled(path) => {
                    println!(
                        "{} link kit is not installed in cache ({})",
                        remove.target.triple,
                        path.display()
                    );
                }
            }
        }
    }
    Ok(())
}
