use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

use anyhow::{Context as _, Result, anyhow};

use crate::bundle;
use crate::cache;
use crate::capabilities::{
    Analyzed, analyze_entry, print_capabilities, print_explain, print_files,
    resolve_entry_and_root, with_analysis_error_hint,
};
use crate::config;
use crate::link_kit::{self, Selection};
use crate::options::{PackOptions, RunOptions, TargetArgs, TargetCommand, TraceOptions};
use crate::templates;
use crate::trace;

pub(crate) fn pack_command(mut options: PackOptions) -> Result<()> {
    if let Some(loaded) = config::load_config(&options.common)? {
        config::apply_pack_config(&mut options, &loaded);
    }

    let analyzed = analyze_entry(&options.common, Some(&options))?;

    if handle_pack_inspection(&options, &analyzed) {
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

    let (runtime, wasm_support) =
        bundle::Runtime::resolve(&options, target, &analyzed.capabilities)?;
    let wasm_requested = analyzed.analysis.global_modules.contains("wasm")
        || options.common.with.iter().any(|name| name == "wasm");
    if uses_wasm(&analyzed.capabilities) {
        match wasm_support {
            link_kit::WasmSupport::Dynamic(library) => {
                options.assets.push(crate::options::AssetInput {
                    key: thinpack_pack::WASM_LIBRARY_ASSET.to_owned(),
                    path: library,
                });
            }
            link_kit::WasmSupport::Unavailable if wasm_requested || !options.full => {
                return Err(anyhow!(
                    "this app uses WebAssembly, but this link kit has neither static \
                     libiwasm.a nor a bundled WAMR shared library (or THINPACK_WAMR_LIB)"
                ));
            }
            link_kit::WasmSupport::Static | link_kit::WasmSupport::Unavailable => {}
        }
    }
    let compression = options.compression();
    let precompile = options.should_precompile();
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
        precompile,
    )
    .map_err(with_analysis_error_hint)?;
    let (payload_len, total) = bundle::write(
        &runtime,
        &bundle.manifest,
        &bundle.blob,
        compression,
        &output,
    )?;

    let file_noun = if bundle.manifest.files.len() == 1 {
        "file"
    } else {
        "files"
    };
    let capability_noun = if bundle.manifest.capabilities.len() == 1 {
        "capability"
    } else {
        "capabilities"
    };
    println!(
        "packed {} {file_noun}, {} {capability_noun} ({} bytes payload, {} bytes total) -> {}",
        bundle.manifest.files.len(),
        bundle.manifest.capabilities.len(),
        payload_len,
        total,
        output.display()
    );
    Ok(())
}

fn handle_pack_inspection(options: &PackOptions, analyzed: &Analyzed) -> bool {
    if !options.list_capabilities && !options.list_files && options.explain.is_none() {
        return false;
    }
    let mut printed = options.list_capabilities;
    if options.list_capabilities {
        print_capabilities(
            &analyzed.analysis,
            &analyzed.capabilities,
            &options.common.with,
            options.full,
            &analyzed.root,
        );
    }
    if options.list_files {
        if printed {
            println!();
        }
        print_files(&analyzed.analysis, &analyzed.root);
        printed = true;
    }
    if let Some(query) = &options.explain {
        if printed {
            println!();
        }
        print_explain(
            &analyzed.analysis,
            &analyzed.capabilities,
            &options.common.with,
            options.full,
            &analyzed.root,
            query,
        );
    }
    true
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

fn resolve_run_runtime(
    capabilities: &[&'static thinpack_caps::Module],
    use_exact: bool,
) -> Result<(PathBuf, Option<PathBuf>)> {
    if !use_exact && !link_kit::has_host_link_kit() {
        if let Some(sibling) = link_kit::find_sibling_dev_runtime(capabilities) {
            let wasm_lib = std::env::var_os("THINPACK_WAMR_LIB")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from);
            Ok((sibling.path, wasm_lib))
        } else {
            let selection = Selection::open_host_dev(capabilities)?;
            let wasm_library = selection.wasm_support().dynamic_library();
            let template = selection.resolve(&thinpack_secure_fs::cache_root()?)?;
            Ok((template.path, wasm_library))
        }
    } else if use_exact {
        let selection = Selection::open_host(capabilities)?;
        let wasm_library = uses_wasm(capabilities)
            .then(|| selection.wasm_support().dynamic_library())
            .flatten();
        let template = selection.resolve(&thinpack_secure_fs::cache_root()?)?;
        Ok((template.path, wasm_library))
    } else {
        let selection = Selection::open_host_dev(capabilities)?;
        let wasm_library = selection.wasm_support().dynamic_library();
        let template = selection.resolve(&thinpack_secure_fs::cache_root()?)?;
        Ok((template.path, wasm_library))
    }
}

fn inline_run_capabilities(
    common: &crate::options::CommonOptions,
) -> Result<Vec<&'static thinpack_caps::Module>> {
    let mut excluded = BTreeSet::new();
    for name in &common.without {
        if !thinpack_caps::MODULES
            .iter()
            .any(|module| module.name == name)
        {
            return Err(anyhow!("unknown capability module `{name}`"));
        }
        excluded.insert(name.as_str());
    }
    for name in &common.with {
        if !thinpack_caps::MODULES
            .iter()
            .any(|module| module.name == name)
        {
            return Err(anyhow!("unknown capability module `{name}`"));
        }
    }
    let roots: Vec<String> = thinpack_caps::MODULES
        .iter()
        .filter(|module| !excluded.contains(module.name))
        .map(|module| module.name.to_owned())
        .collect();
    thinpack_caps::closure(&roots).map_err(|error| anyhow!(error))
}

fn configure_runtime_env(
    command: &mut Command,
    conditions: &[String],
    wasm_library: Option<&Path>,
    trace_output: Option<&Path>,
) {
    if conditions.is_empty() {
        command.env_remove("THINPACK_INTERNAL_CONDITIONS");
    } else {
        command.env("THINPACK_INTERNAL_CONDITIONS", conditions.join(","));
    }
    if let Some(library) = wasm_library {
        command.env("THINPACK_INTERNAL_WAMR_LIB", library);
    }
    if let Some(path) = trace_output {
        command.env(trace::TRACE_OUTPUT_ENV, path.as_os_str());
    } else {
        command.env_remove(trace::TRACE_OUTPUT_ENV);
    }
}

pub(crate) fn run_command(mut options: RunOptions) -> Result<i32> {
    let explicit_inline = options.eval.is_some() || options.print.is_some() || options.stdin;
    let loaded_config = if explicit_inline {
        None
    } else {
        config::load_config(&options.common)?
    };
    let check_pack_options = if options.check_pack {
        let mut pack = PackOptions {
            common: options.common.clone(),
            ..PackOptions::default()
        };
        if let Some(loaded) = &loaded_config {
            config::apply_pack_config(&mut pack, loaded);
        }
        options.common = pack.common.clone();
        Some(pack)
    } else {
        if let Some(loaded) = &loaded_config {
            config::apply_common_config(&mut options.common, loaded);
        }
        None
    };
    let read_stdin = options.stdin
        || (options.eval.is_none()
            && options.print.is_none()
            && options.common.entry.is_none()
            && !std::io::stdin().is_terminal());
    let is_inline = options.eval.is_some() || options.print.is_some() || read_stdin;
    if options.check_pack && is_inline {
        return Err(anyhow!("--check-pack requires an entry script file"));
    }

    let use_exact = options.exact_capabilities || !options.common.without.is_empty();
    let (runtime_path, wasm_library, analyzed) = if is_inline {
        let capabilities = inline_run_capabilities(&options.common)?;
        let (runtime_path, wasm_library) = resolve_run_runtime(&capabilities, use_exact)?;
        (runtime_path, wasm_library, None)
    } else {
        let analyzed = if let Some(pack) = &check_pack_options {
            // `--check-pack --strict` enforces parity against what actually ran
            // rather than aborting before execution on dynamic static warnings
            // that `thinpack.json` (`include` / `traceFiles`) may already cover.
            let mut analyze_common = options.common.clone();
            analyze_common.strict = false;
            analyze_entry(&analyze_common, Some(pack))?
        } else {
            analyze_entry(&options.common, None)?
        };
        let (runtime_path, wasm_library) = resolve_run_runtime(&analyzed.capabilities, use_exact)?;
        (runtime_path, wasm_library, Some(analyzed))
    };

    let trace_path = if options.check_pack {
        Some(
            tempfile::NamedTempFile::new()
                .context("failed to create temporary trace file for --check-pack")?
                .into_temp_path(),
        )
    } else {
        None
    };

    let mut command = Command::new(&runtime_path);
    if let Some(analyzed) = &analyzed {
        command.arg(&analyzed.entry);
    } else {
        if let Some(input_type) = options.input_type {
            command.arg(format!("--input-type={}", input_type.as_str()));
        }
        if let Some(code) = &options.eval {
            command.arg("-e").arg(code);
        } else if let Some(code) = &options.print {
            command.arg("-p").arg(code);
        } else {
            command.arg("-");
        }
    }
    command.args(&options.rest);
    configure_runtime_env(
        &mut command,
        &options.common.conditions,
        wasm_library.as_deref(),
        trace_path.as_deref(),
    );
    let status = command
        .status()
        .with_context(|| runtime_path.display().to_string())?;
    let code = exit_code(status);
    if let (Some(trace_path), Some(analyzed)) = (&trace_path, &analyzed) {
        let raw = trace::load_raw_trace(trace_path)?;
        let observed = trace::normalize_raw_trace(&raw, &analyzed.root);
        let report = trace::check_pack_parity(
            &analyzed.root,
            &analyzed.analysis,
            &analyzed.capabilities,
            &observed,
        );
        eprint!("{}", report.format_report());
        if code == 0 && options.common.strict && !report.is_clean() {
            return Ok(1);
        }
    }
    Ok(code)
}

pub(crate) fn trace_command(mut options: TraceOptions) -> Result<i32> {
    if let Some(loaded) = config::load_config(&options.common)? {
        config::apply_common_config(&mut options.common, &loaded);
    }
    let (entry, root) = resolve_entry_and_root(&options.common)?;
    let all_caps = inline_run_capabilities(&options.common)?;
    let use_exact = !options.common.without.is_empty();
    let (runtime_path, wasm_library) = resolve_run_runtime(&all_caps, use_exact)?;

    let raw_trace_path = tempfile::NamedTempFile::new()
        .context("failed to create temporary trace file")?
        .into_temp_path();

    let mut command = Command::new(&runtime_path);
    command.arg(&entry);
    command.args(&options.rest);
    configure_runtime_env(
        &mut command,
        &options.common.conditions,
        wasm_library.as_deref(),
        Some(&raw_trace_path),
    );
    let status = command
        .status()
        .with_context(|| runtime_path.display().to_string())?;
    let code = exit_code(status);

    let raw = trace::load_raw_trace(&raw_trace_path)?;
    let normalized = trace::normalize_raw_trace(&raw, &root);
    let manifest = if options.merge && options.output.exists() {
        let mut existing = trace::load_trace_file(&options.output)?;
        trace::merge_trace(&mut existing, normalized);
        existing
    } else {
        normalized
    };
    trace::write_trace_file(&options.output, &manifest)?;
    eprintln!(
        "traced {} module(s), {} asset(s), {} capability(ies) -> {}",
        manifest.modules.len(),
        manifest.assets.len(),
        manifest.capabilities.len(),
        options.output.display()
    );
    Ok(code)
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

const MAX_CAPABILITY_PREVIEW: usize = 8;

pub(crate) fn templates_command() -> Result<()> {
    let root = thinpack_secure_fs::cache_root()?;
    let mut entries = link_kit::cached_runtimes(&root, None)
        .filter_map(|path| {
            let cached = templates::inspect_cached(&path, None, None).ok()?;
            let size = fs::symlink_metadata(&path).map_or(0, |meta| meta.len());
            Some((cached, path, size))
        })
        .collect::<Vec<_>>();
    if entries.is_empty() {
        println!("no templates cached yet");
        return Ok(());
    }
    entries.sort_unstable_by(|left, right| {
        left.0
            .target
            .cmp(&right.0.target)
            .then_with(|| left.0.info.version.cmp(&right.0.info.version))
            .then_with(|| {
                left.0
                    .info
                    .capabilities
                    .len()
                    .cmp(&right.0.info.capabilities.len())
            })
            .then_with(|| {
                left.0
                    .info
                    .capabilities_hash
                    .cmp(&right.0.info.capabilities_hash)
            })
            .then_with(|| left.1.cmp(&right.1))
    });
    print!("{}", format_templates(&root, &entries));
    Ok(())
}

fn format_templates(
    root: &Path,
    entries: &[(templates::CachedTemplate, std::path::PathBuf, u64)],
) -> String {
    let mut total_bytes = 0u64;
    let rows: Vec<_> = entries
        .iter()
        .map(|(cached, _, size)| {
            total_bytes = total_bytes.saturating_add(*size);
            (
                cached.info.version.as_str(),
                cached.info.backend.name(),
                cached.target.as_str(),
                cache::format_bytes(*size),
                cached.info.capabilities.len().to_string(),
                format_template_capabilities(&cached.info.capabilities),
            )
        })
        .collect();

    let vw = rows.iter().fold("version".len(), |w, r| w.max(r.0.len()));
    let bw = rows.iter().fold("backend".len(), |w, r| w.max(r.1.len()));
    let tw = rows.iter().fold("target".len(), |w, r| w.max(r.2.len()));
    let sw = rows.iter().fold("size".len(), |w, r| w.max(r.3.len()));
    let mw = rows.iter().fold("modules".len(), |w, r| w.max(r.4.len()));

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<vw$}  {:<bw$}  {:<tw$}  {:>sw$}  {:>mw$}  capabilities",
        "version", "backend", "target", "size", "modules"
    );
    for (version, backend, target, size, modules, capabilities) in &rows {
        let _ = writeln!(
            out,
            "{version:<vw$}  {backend:<bw$}  {target:<tw$}  {size:>sw$}  {modules:>mw$}  {capabilities}"
        );
    }
    let noun = if rows.len() == 1 {
        "template"
    } else {
        "templates"
    };
    let _ = writeln!(
        out,
        "\n{} {noun}, {} total (cache: {})",
        rows.len(),
        cache::format_bytes(total_bytes),
        root.join("link-kits").display()
    );
    out
}

fn ambient_capability_names() -> BTreeSet<&'static str> {
    let roots: Vec<String> = thinpack_caps::baseline()
        .map(|module| module.name.to_owned())
        .collect();
    thinpack_caps::closure(&roots)
        .map(|modules| modules.into_iter().map(|m| m.name).collect())
        .unwrap_or_default()
}

fn format_capability_preview(names: &[&str]) -> String {
    if names.len() <= MAX_CAPABILITY_PREVIEW {
        names.join(", ")
    } else {
        format!(
            "{}, +{} more",
            names[..MAX_CAPABILITY_PREVIEW].join(", "),
            names.len() - MAX_CAPABILITY_PREVIEW
        )
    }
}

fn format_template_capabilities(capabilities: &[String]) -> String {
    if capabilities.is_empty() {
        return "-".to_owned();
    }
    let present: BTreeSet<&str> = capabilities.iter().map(String::as_str).collect();
    let all: BTreeSet<&str> = thinpack_caps::MODULES.iter().map(|m| m.name).collect();
    let missing: Vec<&str> = all.difference(&present).copied().collect();
    if missing.is_empty() {
        return "all".to_owned();
    }
    if missing.len() <= 3 && present.len() > all.len() / 2 {
        return format!("all except {}", missing.join(", "));
    }
    let ambient = ambient_capability_names();
    if !ambient.is_empty() && ambient.is_subset(&present) {
        let extras: Vec<&str> = present.difference(&ambient).copied().collect();
        if extras.is_empty() {
            let base: Vec<&str> = ambient.into_iter().collect();
            return format!("ambient ({})", base.join(", "));
        }
        return format!("ambient + {}", format_capability_preview(&extras));
    }
    let sorted: Vec<&str> = present.into_iter().collect();
    format_capability_preview(&sorted)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_template_capabilities_summarizes_common_shapes() {
        assert_eq!(format_template_capabilities(&[]), "-");

        let all: Vec<String> = thinpack_caps::MODULES
            .iter()
            .map(|m| m.name.to_owned())
            .collect();
        assert_eq!(format_template_capabilities(&all), "all");

        let mut without_wasm = all;
        without_wasm.retain(|name| name != "wasm");
        assert_eq!(
            format_template_capabilities(&without_wasm),
            "all except wasm"
        );

        let ambient: Vec<String> = ambient_capability_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let ambient_text = format_template_capabilities(&ambient);
        assert!(
            ambient_text.starts_with("ambient (") && ambient_text.contains("console"),
            "{ambient_text}"
        );

        let mut with_two = ambient.clone();
        with_two.extend(["path".to_owned(), "fs".to_owned()]);
        assert_eq!(
            format_template_capabilities(&with_two),
            "ambient + fs, path"
        );

        let mut with_many = ambient;
        with_many.extend(
            [
                "assert", "crypto", "dns", "events", "fs", "http", "https", "net", "os", "path",
            ]
            .into_iter()
            .map(str::to_owned),
        );
        assert_eq!(
            format_template_capabilities(&with_many),
            "ambient + assert, crypto, dns, events, fs, http, https, net, +2 more"
        );

        let partial = vec!["fs".to_owned(), "console".to_owned()];
        assert_eq!(format_template_capabilities(&partial), "console, fs");
    }
}
