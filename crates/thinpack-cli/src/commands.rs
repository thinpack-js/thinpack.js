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
    Analyzed, analyze_entry, capabilities_json, files_json, format_explain, print_capabilities,
    print_explain, print_files, resolve_entry_and_root, with_analysis_error_hint,
};
use crate::config;
use crate::link_kit::{self, Selection};
use crate::options::{PackOptions, RunOptions, TargetArgs, TargetCommand, TraceOptions};
use crate::templates;
use crate::trace;

pub(crate) fn pack_command(mut options: PackOptions) -> Result<()> {
    let started = std::time::Instant::now();
    let config = config::load_config(&options.common)?;
    if let Some(loaded) = &config {
        config::apply_pack_config(&mut options, loaded);
    }

    let inspecting = options.list_capabilities || options.list_files || options.explain.is_some();
    if !inspecting && let Some(output) = options.output.as_deref() {
        // Fail fast on invalid output targets (directories, `/dev/null`, FIFOs, etc.)
        // before running module analysis or linking a runtime template.
        bundle::check_output_path(output)?;
    }

    let analyzed = analyze_entry(&options.common, Some(&options))?;

    if handle_pack_inspection(&options, &analyzed)? {
        return Ok(());
    }

    let target = analyzed
        .target
        .expect("pack analysis always resolves a target");
    let output = options
        .output
        .take()
        .unwrap_or_else(|| bundle::default_output(&analyzed.entry, target));
    let analysis = &analyzed.analysis;
    let inputs = std::iter::once(analyzed.entry.as_path())
        .chain(analysis.files.iter().map(PathBuf::as_path))
        .chain(analysis.data_files.iter().map(PathBuf::as_path))
        .chain(analysis.manifests.iter().map(PathBuf::as_path))
        .chain(options.assets.iter().map(|asset| asset.path.as_path()))
        .chain(options.trace_files.iter().map(PathBuf::as_path))
        .chain(config.as_ref().map(|loaded| loaded.path.as_path()));
    bundle::check_output(inputs, &output)?;

    if crate::is_verbose() {
        crate::write_stderr_line(format_args!(
            "thinpack: entry={} root={} target={} capabilities={}",
            analyzed.entry.display(),
            analyzed.root.display(),
            target.triple,
            analyzed.capabilities.len()
        ));
    }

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

    emit_pack_summary(
        &options,
        &analyzed.root,
        target,
        &bundle.manifest,
        compression,
        precompile,
        payload_len,
        total,
        &output,
        started,
    )
}

#[allow(clippy::too_many_arguments)]
fn emit_pack_summary(
    options: &PackOptions,
    root: &Path,
    target: thinpack_link::Target,
    manifest: &thinpack_pack::Manifest,
    compression: crate::options::CompressionLevel,
    precompile: bool,
    payload_len: u64,
    total: u64,
    output: &Path,
    started: std::time::Instant,
) -> Result<()> {
    if options.json {
        let compression_name = match compression {
            crate::options::CompressionLevel::Fast => "fast",
            crate::options::CompressionLevel::Balanced => "balanced",
            crate::options::CompressionLevel::Max => "max",
        };
        return crate::write_json(&serde_json::json!({
            "output": output.display().to_string(),
            "entry": manifest.entry,
            "root": root.display().to_string(),
            "target": target.triple,
            "compression": compression_name,
            "precompile": precompile,
            "bytecodeCache": options.bytecode_cache,
            "files": manifest.files.len(),
            "assets": manifest.assets.len(),
            "capabilities": manifest.capabilities,
            "payloadBytes": payload_len,
            "totalBytes": total,
        }));
    }

    if !options.quiet {
        let file_noun = if manifest.files.len() == 1 {
            "file"
        } else {
            "files"
        };
        let capability_noun = if manifest.capabilities.len() == 1 {
            "capability"
        } else {
            "capabilities"
        };
        crate::write_stderr_line(format_args!(
            "packed {} {file_noun}, {} {capability_noun} ({} bytes payload, {} bytes total) -> {}",
            manifest.files.len(),
            manifest.capabilities.len(),
            payload_len,
            total,
            output.display()
        ));
        if crate::is_verbose() {
            crate::write_stderr_line(format_args!(
                "thinpack: completed in {:.2}s (precompile={}, bytecode_cache={})",
                started.elapsed().as_secs_f64(),
                precompile,
                options.bytecode_cache
            ));
        }
    }
    Ok(())
}

fn handle_pack_inspection(options: &PackOptions, analyzed: &Analyzed) -> Result<bool> {
    if !options.list_capabilities && !options.list_files && options.explain.is_none() {
        return Ok(false);
    }
    if options.json {
        let mut object = serde_json::Map::new();
        if options.list_capabilities {
            object.insert(
                "capabilities".to_owned(),
                capabilities_json(
                    &analyzed.analysis,
                    &analyzed.capabilities,
                    &options.common.with,
                    options.full,
                    &analyzed.root,
                ),
            );
        }
        if options.list_files {
            object.insert(
                "files".to_owned(),
                files_json(&analyzed.analysis, &analyzed.root),
            );
        }
        if let Some(query) = &options.explain {
            object.insert(
                "explain".to_owned(),
                serde_json::json!({
                    "query": query,
                    "details": format_explain(
                        &analyzed.analysis,
                        &analyzed.capabilities,
                        &options.common.with,
                        options.full,
                        &analyzed.root,
                        query,
                    ),
                }),
            );
        }
        crate::write_json(&serde_json::Value::Object(object))?;
        return Ok(true);
    }
    let mut printed = options.list_capabilities;
    if options.list_capabilities {
        print_capabilities(
            &analyzed.analysis,
            &analyzed.capabilities,
            &options.common.with,
            options.full,
            &analyzed.root,
        )?;
    }
    if options.list_files {
        if printed {
            crate::write_stdout("\n")?;
        }
        print_files(&analyzed.analysis, &analyzed.root)?;
        printed = true;
    }
    if let Some(query) = &options.explain {
        if printed {
            crate::write_stdout("\n")?;
        }
        print_explain(
            &analyzed.analysis,
            &analyzed.capabilities,
            &options.common.with,
            options.full,
            &analyzed.root,
            query,
        )?;
    }
    Ok(true)
}

pub(crate) fn warm_cache_command(packed: &Path) -> Result<i32> {
    let manifest = thinpack_pack::read_manifest_from_executable(packed)?
        .ok_or_else(|| anyhow!("{} is not a packed executable", packed.display()))?;
    let template = link_kit::resolve_artifact(packed, &manifest)?;
    let mut command = Command::new(&template.path);
    command.arg("--warm-cache").arg(packed);
    let status = run_child_forwarding_signals(&mut command, &template.path)?;
    Ok(exit_code_or_reraise(status))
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

    let mut command = build_run_command(
        &runtime_path,
        &options,
        analyzed.as_ref(),
        wasm_library.as_deref(),
        trace_path.as_deref(),
    );
    #[cfg(unix)]
    if !options.check_pack {
        use std::io::Write as _;
        use std::os::unix::process::CommandExt as _;

        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        let error = command.exec();
        return Err(error).with_context(|| runtime_path.display().to_string());
    }
    let status = run_child_forwarding_signals(&mut command, &runtime_path)?;
    if let (Some(trace_path), Some(analyzed)) = (&trace_path, &analyzed) {
        let raw = trace::load_raw_trace(trace_path)?;
        let observed = trace::normalize_raw_trace(&raw, &analyzed.root);
        let report = trace::check_pack_parity(
            &analyzed.root,
            &analyzed.analysis,
            &analyzed.capabilities,
            &observed,
        );
        crate::write_stderr(&report.format_report());
        if status.success() && options.common.strict && !report.is_clean() {
            return Ok(1);
        }
    }
    Ok(exit_code_or_reraise(status))
}

fn build_run_command(
    runtime_path: &Path,
    options: &RunOptions,
    analyzed: Option<&Analyzed>,
    wasm_library: Option<&Path>,
    trace_path: Option<&Path>,
) -> Command {
    let mut command = Command::new(runtime_path);
    if let Some(analyzed) = analyzed {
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
        wasm_library,
        trace_path,
    );
    command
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
    let status = run_child_forwarding_signals(&mut command, &runtime_path)?;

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
    crate::write_stderr_line(format_args!(
        "traced {} module(s), {} asset(s), {} capability(ies) -> {}",
        manifest.modules.len(),
        manifest.assets.len(),
        manifest.capabilities.len(),
        options.output.display()
    ));
    Ok(exit_code_or_reraise(status))
}

fn uses_wasm(capabilities: &[&thinpack_caps::Module]) -> bool {
    capabilities.iter().any(|module| module.name == "wasm")
}

#[cfg(unix)]
fn run_child_forwarding_signals(command: &mut Command, label: &Path) -> Result<ExitStatus> {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI32, Ordering};

    use rustix::process::{Pid, Signal, kill_process};

    const FORWARDED: [Signal; 3] = [Signal::TERM, Signal::INT, Signal::HUP];

    struct SignalGuard {
        child_pid: Arc<AtomicI32>,
        ids: Vec<signal_hook_registry::SigId>,
    }

    impl Drop for SignalGuard {
        fn drop(&mut self) {
            self.child_pid.store(0, Ordering::Release);
            for id in self.ids.drain(..) {
                signal_hook_registry::unregister(id);
            }
        }
    }

    let child_pid = Arc::new(AtomicI32::new(0));
    let pending_sig = Arc::new(AtomicI32::new(0));
    let mut ids = Vec::with_capacity(FORWARDED.len());
    for sig in FORWARDED {
        let pid_ref = Arc::clone(&child_pid);
        let pending_ref = Arc::clone(&pending_sig);
        // SAFETY: closure performs only async-signal-safe atomic ops and `kill(2)`.
        if let Ok(id) = unsafe {
            signal_hook_registry::register(sig.as_raw(), move || {
                if let Some(pid) = Pid::from_raw(pid_ref.load(Ordering::Acquire)) {
                    let _ = kill_process(pid, sig);
                } else {
                    pending_ref.store(sig.as_raw(), Ordering::Release);
                }
            })
        } {
            ids.push(id);
        }
    }
    let guard = SignalGuard {
        child_pid: Arc::clone(&child_pid),
        ids,
    };

    let mut child = command
        .spawn()
        .with_context(|| label.display().to_string())?;
    let raw_pid = i32::try_from(child.id()).unwrap_or(0);
    child_pid.store(raw_pid, Ordering::Release);
    if let Some(pid) = Pid::from_raw(raw_pid)
        && let Some(sig) = Signal::from_named_raw(pending_sig.swap(0, Ordering::AcqRel))
    {
        let _ = kill_process(pid, sig);
    }
    let status = child.wait().with_context(|| label.display().to_string())?;
    drop(guard);
    Ok(status)
}

#[cfg(not(unix))]
fn run_child_forwarding_signals(command: &mut Command, label: &Path) -> Result<ExitStatus> {
    command
        .status()
        .with_context(|| label.display().to_string())
}

/// Preserves Unix Wait and Cooperative Exit (WCE): when the child died from a
/// signal, reset that signal to `SIG_DFL` and re-raise it so our caller observes
/// the exact signal termination instead of a synthetic normal exit.
#[cfg(unix)]
fn exit_code_or_reraise(status: ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;

    if let Some(code) = status.code() {
        return code;
    }
    if let Some(signal) = status.signal()
        && signal > 0
    {
        // SAFETY: resetting the signal disposition to default and re-raising
        // terminates the process with the same signal as the child.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        return 128 + signal;
    }
    1
}

/// Windows termination has no signal component to report.
#[cfg(not(unix))]
fn exit_code_or_reraise(status: ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

const MAX_CAPABILITY_PREVIEW: usize = 8;

pub(crate) fn capabilities_command(json: bool) -> Result<()> {
    if json {
        let ambient = ambient_capability_names();
        let modules: Vec<serde_json::Value> = thinpack_caps::MODULES
            .iter()
            .map(|module| {
                serde_json::json!({
                    "name": module.name,
                    "builtins": module.builtins,
                    "ambient": ambient.contains(module.name),
                })
            })
            .collect();
        return crate::write_json(&serde_json::json!({ "capabilities": modules }));
    }
    let mut out = String::new();
    for module in thinpack_caps::MODULES {
        out.push_str(module.name);
        out.push('\n');
    }
    crate::write_stdout(&out)
}

pub(crate) fn templates_command(json: bool) -> Result<()> {
    let root = thinpack_secure_fs::cache_root()?;
    let mut entries = link_kit::cached_runtimes(&root, None)
        .filter_map(|path| {
            let cached = templates::inspect_cached(&path, None, None).ok()?;
            let size = fs::symlink_metadata(&path).map_or(0, |meta| meta.len());
            Some((cached, path, size))
        })
        .collect::<Vec<_>>();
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
    if json {
        let total_bytes: u64 = entries.iter().map(|(_, _, size)| *size).sum();
        let templates: Vec<serde_json::Value> = entries
            .iter()
            .map(|(cached, path, size)| {
                serde_json::json!({
                    "version": cached.info.version,
                    "backend": cached.info.backend.name(),
                    "target": cached.target,
                    "bytes": size,
                    "capabilitiesHash": format!("{:#018x}", cached.info.capabilities_hash),
                    "capabilities": cached.info.capabilities,
                    "path": path.display().to_string(),
                })
            })
            .collect();
        return crate::write_json(&serde_json::json!({
            "cacheDir": root.join("link-kits").display().to_string(),
            "totalBytes": total_bytes,
            "templates": templates,
        }));
    }
    if entries.is_empty() {
        crate::write_stdout_line("no templates cached yet")?;
        return Ok(());
    }
    crate::write_stdout(&format_templates(&root, &entries))?;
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
        TargetCommand::List(list) => target_list(&cache_root, version, list.json),
        TargetCommand::Add(add) => target_add(cache_root, version, &add),
        TargetCommand::Remove(remove) => target_remove(&cache_root, version, &remove),
    }
}

fn target_list(cache_root: &Path, version: &str, json: bool) -> Result<()> {
    let exe_dir = link_kit::exe_dir();
    let statuses = thinpack_link::kit_fetch::list_targets(cache_root, version, exe_dir.as_deref());
    if json {
        let targets: Vec<serde_json::Value> = statuses
            .iter()
            .map(|status| {
                let (installed, location, path) =
                    status
                        .installed
                        .as_ref()
                        .map_or((false, None, None), |kit| {
                            (
                                true,
                                Some(match kit.location {
                                    thinpack_link::KitLocation::Bundled => "bundled",
                                    thinpack_link::KitLocation::Cached => "cached",
                                }),
                                Some(kit.path.display().to_string()),
                            )
                        });
                serde_json::json!({
                    "triple": status.target.triple,
                    "aliases": status.target.aliases(),
                    "isHost": status.is_host,
                    "installed": installed,
                    "location": location,
                    "path": path,
                })
            })
            .collect();
        return crate::write_json(&serde_json::json!({ "targets": targets }));
    }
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
    let mut out = String::new();
    let _ = writeln!(
        out,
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
        let _ = writeln!(
            out,
            "{:<target_width$}  {:<alias_width$}  {state}",
            status.target.triple, aliases
        );
    }
    crate::write_stdout(&out)
}

fn target_add(
    cache_root: PathBuf,
    version: &str,
    add: &crate::options::TargetAddArgs,
) -> Result<()> {
    crate::set_verbosity(add.quiet, false);
    let config = thinpack_link::FetchConfig::from_env(cache_root, version, add.offline);
    let result = thinpack_link::kit_fetch::add_kit_with_reporter(&config, add.target, |event| {
        link_kit::report_fetch_event(&event);
    })
    .map_err(anyhow::Error::msg)?;
    if add.json {
        let (status, archive, bytes) = match result.status {
            thinpack_link::InstallStatus::AlreadyCached => ("already_cached", None, None),
            thinpack_link::InstallStatus::Downloaded { archive, bytes } => {
                ("downloaded", Some(archive), Some(bytes))
            }
        };
        return crate::write_json(&serde_json::json!({
            "target": add.target.triple,
            "status": status,
            "archive": archive,
            "bytes": bytes,
            "path": result.path.display().to_string(),
        }));
    }
    if !add.quiet {
        match result.status {
            thinpack_link::InstallStatus::AlreadyCached => {
                crate::write_stdout_line(format_args!(
                    "{} ({}) is already installed at {}",
                    add.target.triple,
                    add.target.short_name(),
                    result.path.display()
                ))?;
            }
            thinpack_link::InstallStatus::Downloaded { archive, bytes } => {
                crate::write_stdout_line(format_args!(
                    "installed {} ({archive}, {}) -> {}",
                    add.target.triple,
                    link_kit::format_mib(bytes),
                    result.path.display()
                ))?;
            }
        }
    }
    Ok(())
}

fn target_remove(
    cache_root: &Path,
    version: &str,
    remove: &crate::options::TargetRemoveArgs,
) -> Result<()> {
    crate::set_verbosity(remove.quiet, false);
    let result = thinpack_link::kit_fetch::remove_kit(cache_root, version, remove.target)
        .map_err(anyhow::Error::msg)?;
    if remove.json {
        let (removed, path) = match result {
            thinpack_link::RemoveKitResult::Removed(path) => (true, path),
            thinpack_link::RemoveKitResult::NotInstalled(path) => (false, path),
        };
        return crate::write_json(&serde_json::json!({
            "target": remove.target.triple,
            "removed": removed,
            "path": path.display().to_string(),
        }));
    }
    if !remove.quiet {
        match result {
            thinpack_link::RemoveKitResult::Removed(path) => {
                crate::write_stdout_line(format_args!(
                    "removed {} link kit ({})",
                    remove.target.triple,
                    path.display()
                ))?;
            }
            thinpack_link::RemoveKitResult::NotInstalled(path) => {
                crate::write_stdout_line(format_args!(
                    "{} link kit is not installed in cache ({})",
                    remove.target.triple,
                    path.display()
                ))?;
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
