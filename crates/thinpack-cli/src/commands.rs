use std::error::Error;
use std::process::ExitStatus;

use crate::bundle;
use crate::capabilities::{analyze_entry, print_capabilities};
use crate::link_kit::{self, Selection};
use crate::native;
use crate::options::{parse_options, parse_warm_cache};
use crate::templates;

pub(crate) fn pack_command(args: Vec<String>) -> Result<(), Box<dyn Error>> {
    let parsed = parse_options(args, true)?;
    if parsed.help {
        println!("{}", crate::USAGE);
        return Ok(());
    }
    let mut options = parsed.options;
    if options.native {
        return native::pack(&options);
    }
    let analyzed = analyze_entry(&options, true)?;

    if options.list_capabilities {
        print_capabilities(&analyzed.analysis, &analyzed.capabilities, &analyzed.root);
        return Ok(());
    }

    let output = options
        .output
        .take()
        .unwrap_or_else(|| bundle::default_output(&analyzed.entry));
    bundle::check_output(&analyzed.entry, &output)?;

    let runtime = bundle::Runtime::resolve(&options, &analyzed.capabilities)?;
    let bundle = bundle::build(
        &analyzed.root,
        &analyzed.entry,
        &analyzed.capabilities,
        runtime.info(),
        &analyzed.analysis,
        &options.assets,
        &options.conditions,
    )?;
    let (payload_len, total) = bundle::write(
        &runtime,
        &bundle.manifest,
        &bundle.blob,
        options.compression.unwrap_or_default(),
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

pub(crate) fn warm_cache_command(args: Vec<String>) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_warm_cache(args)?;
    if parsed.help {
        println!("{}", crate::USAGE);
        return Ok(0);
    }
    let packed = parsed.packed.expect("warm-cache checks for a packed path");
    let manifest = thinpack_pack::read_manifest_from_executable(&packed)?
        .ok_or_else(|| format!("{} is not a packed executable", packed.display()))?;
    let template = link_kit::resolve_artifact(&packed, &manifest)?;
    let status = std::process::Command::new(&template.path)
        .arg("--warm-cache")
        .arg(&packed)
        .status()
        .map_err(|error| format!("{}: {error}", template.path.display()))?;
    Ok(exit_code(status))
}

pub(crate) fn run_command(args: Vec<String>) -> Result<i32, Box<dyn Error>> {
    let parsed = parse_options(args, false)?;
    if parsed.help {
        println!("{}", crate::USAGE);
        return Ok(0);
    }
    let options = parsed.options;
    let analyzed = analyze_entry(&options, false)?;
    let template = Selection::open(options.backend, &analyzed.capabilities)?
        .resolve(&thinpack_pack::cache_root()?)?;
    let status = std::process::Command::new(&template.path)
        .arg(analyzed.entry)
        .args(&parsed.rest)
        .status()
        .map_err(|error| format!("{}: {error}", template.path.display()))?;
    Ok(exit_code(status))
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

pub(crate) fn templates_command() -> Result<(), Box<dyn Error>> {
    let root = thinpack_pack::cache_root()?;
    let mut entries = link_kit::cached_runtimes(&root, None)
        .filter_map(|path| Some((templates::inspect_cached(&path, None).ok()?, path)))
        .collect::<Vec<_>>();
    if entries.is_empty() {
        println!("no templates cached yet");
        return Ok(());
    }
    println!("{:<10} {:<8} {:>9}  path", "version", "backend", "modules");
    entries.sort_unstable_by(|left, right| left.1.cmp(&right.1));
    for (info, path) in entries {
        println!(
            "{:<10} {:<8} {:>9}  {}",
            info.version,
            info.backend,
            info.capabilities.len(),
            path.display()
        );
    }
    Ok(())
}
