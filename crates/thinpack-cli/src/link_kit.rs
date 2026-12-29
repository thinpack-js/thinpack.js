use std::collections::BTreeSet;
use std::fs;
use std::io::{self, IsTerminal as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use thinpack_caps::Module;
use thinpack_link::{FetchConfig, FetchEvent, KitManifest, LinkRequest, Linker, Platform, Target};
use thinpack_pack::{Backend, TEMPLATE_API};

use crate::secure_cache;
use crate::templates::{
    CachedTemplate, ResolvedTemplate, TemplateInfo, TemplateMetadata, inspect, inspect_cached,
    runtime_binary,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SPINNER_FRAMES: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const SPINNER_INTERVAL: Duration = Duration::from_millis(120);

struct HostTool {
    root: PathBuf,
}

fn executable_dir() -> Result<PathBuf> {
    let executable = std::env::current_exe()?.canonicalize()?;
    executable
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| anyhow!("thinpack executable has no parent directory"))
}

impl HostTool {
    fn discover() -> Result<Self> {
        let directory = executable_dir()?.join("host");
        let root = directory.canonicalize().with_context(|| {
            format!(
                "{}: cannot open host linker tool; install a complete Thinpack distribution",
                directory.display()
            )
        })?;
        Ok(Self { root })
    }
}

struct Kit {
    root: PathBuf,
    target: Target,
    manifest: KitManifest,
    backend: Backend,
}

pub(crate) enum WasmSupport {
    /// WAMR (`inputs/libiwasm.a`) is statically linked into the runtime when
    /// `wasm` is selected; no shared library asset needs to be embedded.
    Static,
    /// Dynamic WAMR shared library bundled in an older kit or specified via
    /// `THINPACK_WAMR_LIB`.
    Dynamic(PathBuf),
    /// Neither static `inputs/libiwasm.a` nor a dynamic WAMR shared library is
    /// available for this kit.
    Unavailable,
}

impl WasmSupport {
    pub(crate) fn dynamic_library(self) -> Option<PathBuf> {
        match self {
            Self::Dynamic(path) => Some(path),
            Self::Static | Self::Unavailable => None,
        }
    }
}

pub(crate) struct Selection {
    root: PathBuf,
    target: Target,
    kit_id: String,
    linker: Linker,
    wamr: Option<String>,
    modules: Vec<&'static Module>,
    pub(crate) info: TemplateInfo,
}

fn host_target() -> Result<Target> {
    Target::current().ok_or_else(|| anyhow!("link kits do not support this host target"))
}

fn install_hint(error: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{error:#}\nInstall the matching Thinpack distribution.")
}

/// Resolve the target when `--target` is omitted: an explicit kit names its own target.
pub(crate) fn resolve_target(requested: Option<Target>, kit: Option<&Path>) -> Result<Target> {
    if let Some(target) = requested {
        return Ok(target);
    }
    if let Some(root) = kit {
        let manifest_path = root.join("kit.json");
        let manifest = KitManifest::load(&manifest_path).map_err(anyhow::Error::msg)?;
        return Target::parse(manifest.target()).ok_or_else(|| {
            anyhow!(
                "{}: unsupported link kit target {}",
                manifest_path.display(),
                manifest.target()
            )
        });
    }
    host_target()
}

pub(crate) fn exe_dir() -> Option<PathBuf> {
    executable_dir().ok()
}

#[expect(
    clippy::cast_precision_loss,
    reason = "human-readable MiB size display tolerates f64 precision on byte counts"
)]
pub(crate) fn format_mib(bytes: u64) -> String {
    format!("{:.1} MiB", bytes as f64 / 1_048_576.0)
}

pub(crate) fn report_fetch_event(event: &FetchEvent<'_>) {
    if crate::is_quiet() {
        return;
    }
    match *event {
        FetchEvent::Downloading { archive, .. } => {
            let _ = writeln!(io::stderr(), "thinpack: downloading {archive}...");
        }
        FetchEvent::Installed { archive, bytes, .. } => {
            let _ = writeln!(
                io::stderr(),
                "thinpack: installed {archive} ({})",
                format_mib(bytes)
            );
        }
    }
}

fn locate_kit(target: Target, explicit: Option<&Path>, offline: bool) -> Result<PathBuf> {
    if let Some(root) = explicit {
        return root
            .canonicalize()
            .with_context(|| format!("{}: cannot open link kit", root.display()))
            .map_err(install_hint);
    }
    let directory = executable_dir()?;
    let preferred = if Target::current() == Some(target) {
        directory.join("link-kit")
    } else {
        directory.join("link-kits").join(target.triple)
    };
    if preferred.is_dir() {
        return preferred
            .canonicalize()
            .with_context(|| format!("{}: cannot open link kit", preferred.display()))
            .map_err(install_hint);
    }
    if Target::current() == Some(target) {
        if let Ok(cache_root) = thinpack_secure_fs::cache_root()
            && let Some(cached) =
                thinpack_link::kit_fetch::find_cached_kit(&cache_root, VERSION, target)
        {
            return cached
                .canonicalize()
                .with_context(|| format!("{}: cannot open link kit", cached.display()))
                .map_err(install_hint);
        }
        return Err(anyhow!(
            "{}: cannot open link kit\n{}",
            preferred.display(),
            thinpack_link::kit_fetch::missing_kit_diagnostic(target, None, offline),
        ));
    }
    let adjacent = directory.join("link-kit");
    if adjacent.is_dir()
        && let Ok(manifest) = KitManifest::load(&adjacent.join("kit.json"))
        && manifest.target() == target.triple
    {
        return adjacent
            .canonicalize()
            .with_context(|| format!("{}: cannot open link kit", adjacent.display()))
            .map_err(install_hint);
    }
    let cache_root = thinpack_secure_fs::cache_root()?;
    let config = FetchConfig::from_env(cache_root, VERSION, offline);
    let fetched = thinpack_link::kit_fetch::ensure_kit_with_reporter(&config, target, |event| {
        report_fetch_event(&event);
    })
    .map_err(anyhow::Error::msg)?;
    fetched
        .canonicalize()
        .with_context(|| format!("{}: cannot open link kit", fetched.display()))
}

impl Kit {
    fn load(target: Target, explicit: Option<&Path>, offline: bool) -> Result<Self> {
        let root = locate_kit(target, explicit, offline)?;
        let path = root.join("kit.json");
        let manifest = KitManifest::load(&path)
            .map_err(anyhow::Error::msg)
            .map_err(install_hint)?;
        let backend = manifest
            .validate(target, VERSION, TEMPLATE_API)
            .map_err(anyhow::Error::msg)
            .with_context(|| path.display().to_string())
            .map_err(install_hint)?;
        Ok(Self {
            root,
            target,
            manifest,
            backend,
        })
    }

    fn select(self, required: &[&'static Module]) -> Result<Selection> {
        self.manifest
            .check_modules(required)
            .map_err(anyhow::Error::msg)?;
        let mut modules = required.to_vec();
        modules.sort_unstable_by_key(|module| module.registration_order);
        let names: Vec<_> = modules.iter().map(|module| module.name).collect();
        let info = TemplateInfo {
            version: self.manifest.version,
            backend: self.backend,
            capabilities_hash: thinpack_caps::capabilities_hash(&names),
            capabilities: names.into_iter().map(str::to_owned).collect(),
        };
        Ok(Selection {
            root: self.root,
            target: self.target,
            kit_id: self.manifest.id,
            linker: self.manifest.linker,
            wamr: self.manifest.wamr,
            modules,
            info,
        })
    }

    fn select_dev(self, required: &[&'static Module]) -> Result<Selection> {
        self.manifest
            .check_modules(required)
            .map_err(anyhow::Error::msg)?;
        let all: Vec<&'static Module> = thinpack_caps::MODULES.iter().collect();
        let kit_modules = match self.manifest.check_modules(&all) {
            Ok(()) => all,
            Err(thinpack_link::Error::MissingCapabilities(missing)) => all
                .into_iter()
                .filter(|module| !missing.contains(&module.name))
                .collect(),
            Err(error) => return Err(anyhow::Error::msg(error)),
        };
        self.select(&kit_modules)
    }
}

struct LinkProgress {
    stop: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl LinkProgress {
    fn start(
        is_tty: bool,
        artifact: &'static str,
        target: &'static str,
        cache_miss_caps: Option<usize>,
        started: Instant,
    ) -> Self {
        if crate::is_quiet() {
            return Self {
                stop: None,
                handle: None,
            };
        }
        if !is_tty {
            if let Some(count) = cache_miss_caps {
                let _ = writeln!(
                    io::stderr(),
                    "thinpack: runtime cache miss for {count}-capability closure; linking {artifact} for {target}..."
                );
            } else {
                let _ = writeln!(io::stderr(), "thinpack: linking {artifact} for {target}...");
            }
            return Self {
                stop: None,
                handle: None,
            };
        }

        let (tx, rx) = mpsc::channel();
        let handle = thread::spawn(move || {
            let mut frame = 0usize;
            loop {
                let line =
                    format_spinner_line(frame, artifact, target, started.elapsed().as_secs_f64());
                frame = frame.wrapping_add(1);
                {
                    let mut stderr = io::stderr().lock();
                    let _ = write!(stderr, "\r\x1b[2K{line}");
                    let _ = stderr.flush();
                }
                match rx.recv_timeout(SPINNER_INTERVAL) {
                    Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            let mut stderr = io::stderr().lock();
            let _ = write!(stderr, "\r\x1b[2K");
            let _ = stderr.flush();
        });
        Self {
            stop: Some(tx),
            handle: Some(handle),
        }
    }

    fn finish(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        drop(self.stop.take());
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LinkProgress {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn format_spinner_line(
    frame_index: usize,
    artifact: &str,
    target: &str,
    elapsed_secs: f64,
) -> String {
    let glyph = SPINNER_FRAMES[frame_index % SPINNER_FRAMES.len()];
    format!("{glyph} thinpack: linking {artifact} for {target} ({elapsed_secs:.1}s)")
}

impl Selection {
    fn link(&self, output: &Path, cache_miss: bool) -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let selection = scratch.path().canonicalize()?.join("selection.o");
        fs::write(
            &selection,
            thinpack_link::selection(self.target, &self.modules)?,
        )?;
        let host = HostTool::discover()?;
        let export_napi = self.modules.iter().any(|module| module.name == "napi");
        let mut command = self
            .linker
            .command(&LinkRequest {
                target_kit: &self.root,
                host_tool: &host.root,
                target: self.target,
                scratch: scratch.path(),
                selection: &selection,
                payload: None,
                output,
                export_napi,
            })
            .map_err(anyhow::Error::msg)?;
        let artifact = "runtime";
        let started = Instant::now();
        let progress = LinkProgress::start(
            io::stderr().is_terminal(),
            artifact,
            self.target.triple,
            cache_miss.then_some(self.modules.len()),
            started,
        );
        let result = command.output().with_context(|| {
            format!(
                "{}: cannot run host linker",
                Path::new(command.get_program()).display()
            )
        });
        progress.finish();
        let result = result?;
        if !result.status.success() {
            bail!(
                "{}: host linker failed ({}): {}{}",
                self.root.display(),
                result.status,
                String::from_utf8_lossy(&result.stderr).trim(),
                String::from_utf8_lossy(&result.stdout).trim()
            );
        }
        if !crate::is_quiet() {
            let _ = writeln!(
                io::stderr(),
                "thinpack: linked {artifact} for {} in {:.1}s",
                self.target.triple,
                started.elapsed().as_secs_f64()
            );
        }
        Ok(())
    }

    pub(crate) fn open(
        target: Target,
        explicit_kit: Option<&Path>,
        offline: bool,
        required: &[&'static Module],
    ) -> Result<Self> {
        let kit = Kit::load(target, explicit_kit, offline)?;
        kit.select(required)
    }

    pub(crate) fn open_host(required: &[&'static Module]) -> Result<Self> {
        Self::open(host_target()?, None, false, required)
    }

    /// Open the host link kit selecting all capabilities supported by that kit
    /// (while still verifying `required` are supported), so iterative `thinpack run`
    /// sessions share a single cached dev runtime without relinking on import edits.
    pub(crate) fn open_host_dev(required: &[&'static Module]) -> Result<Self> {
        let kit = Kit::load(host_target()?, None, false)?;
        kit.select_dev(required)
    }

    /// How this target kit provides the WAMR WebAssembly runtime.
    pub(crate) fn wasm_support(&self) -> WasmSupport {
        if self.wamr.is_none() && self.root.join("inputs/libiwasm.a").is_file() {
            return WasmSupport::Static;
        }
        self.dynamic_wasm_library()
            .map_or(WasmSupport::Unavailable, WasmSupport::Dynamic)
    }

    /// Legacy/override dynamic WAMR shared library path when WAMR is not linked statically.
    fn dynamic_wasm_library(&self) -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("THINPACK_WAMR_LIB")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
        {
            return Some(path);
        }
        if let Some(relative) = self.wamr.as_deref() {
            let candidate = self.root.join(relative);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        let names: &[&str] = match self.target.platform {
            Platform::Gnu => &["libiwasm.so"],
            Platform::Darwin => &["libiwasm.dylib"],
            Platform::GnuPe => &["iwasm.dll", "libiwasm.dll"],
            Platform::Musl => return None,
        };
        names
            .iter()
            .map(|name| self.root.join("lib").join(name))
            .chain(names.iter().map(|name| self.root.join(name)))
            .find(|path| path.is_file())
    }

    fn cached_runtime(&self, runtime: &Path) -> Option<ResolvedTemplate> {
        if !secure_cache::is_private_cache_file(runtime) {
            return None;
        }
        let cached = inspect_cached(runtime, Some(&self.info), Some(&self.target)).ok()?;
        (cached.info == self.info).then(|| {
            crate::cache::touch_template_access(runtime);
            ResolvedTemplate {
                path: runtime.to_owned(),
                info: cached.info,
            }
        })
    }

    fn prepare_cache_dir(&self, root: &Path) -> Result<PathBuf> {
        let link_kits = cache_root(root);
        let kit = link_kits.join(&self.kit_id);
        let cache = self.cache_dir(root);
        for directory in [root, link_kits.as_path(), kit.as_path(), cache.as_path()] {
            secure_cache::prepare_private_directory(directory, true).with_context(|| {
                format!("{}: unsafe runtime cache directory", directory.display())
            })?;
        }
        Ok(cache)
    }

    pub(crate) fn resolve(&self, root: &Path) -> Result<ResolvedTemplate> {
        let cache = self.prepare_cache_dir(root)?;
        let runtime = cache.join(runtime_binary(self.target));
        if let Some(cached) = self.cached_runtime(&runtime) {
            if crate::is_verbose() {
                crate::write_stderr_line(format_args!(
                    "thinpack: runtime cache hit ({})",
                    cached.path.display()
                ));
            }
            return Ok(cached);
        }

        let mut lock_options = fs::File::options();
        lock_options
            .read(true)
            .write(true)
            .create(true)
            .truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;

            lock_options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        let lock = lock_options.open(cache.join("runtime.lock"))?;
        lock.lock()?;
        if let Some(cached) = self.cached_runtime(&runtime) {
            if crate::is_verbose() {
                crate::write_stderr_line(format_args!(
                    "thinpack: runtime cache hit ({})",
                    cached.path.display()
                ));
            }
            return Ok(cached);
        }

        let staging = tempfile::tempdir_in(cache.canonicalize()?)?;
        let output = staging.path().join(runtime_binary(self.target));
        self.link(&output, true)?;
        // Linkers inherit the process umask, so permissive umasks (e.g. 0002 or 0000)
        // produce group/world-writable binaries that `is_private_cache_file` rejects.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;

            let mode = fs::symlink_metadata(&output)?.permissions().mode() & 0o700;
            fs::set_permissions(&output, fs::Permissions::from_mode(mode))?;
        }
        let info = if target_is_host(self.target) {
            let info = inspect(&output)?;
            if info != self.info {
                bail!(
                    "{}: linked runtime metadata does not match the selected {} closure ({})",
                    self.root.display(),
                    self.info.backend,
                    self.info.capabilities.join(", ")
                );
            }
            info
        } else {
            self.target
                .validate_binary(&output)
                .map_err(anyhow::Error::msg)?;
            self.info.clone()
        };
        let metadata = TemplateMetadata::new(&output, &info, self.target.triple)?;
        metadata.write(&output)?;
        let metadata_path = output.with_file_name("meta.json");
        let runtime_metadata = runtime.with_file_name("meta.json");
        #[cfg(windows)]
        for path in [&runtime_metadata, &runtime] {
            if fs::symlink_metadata(path).is_ok() {
                fs::remove_file(path)?;
            }
        }
        fs::rename(&metadata_path, &runtime_metadata)?;
        fs::rename(&output, &runtime)?;
        drop(lock);
        let _ = crate::cache::prune_templates_after_link(root, &cache);
        Ok(ResolvedTemplate {
            path: runtime,
            info,
        })
    }

    fn cache_dir(&self, root: &Path) -> PathBuf {
        cache_root(root)
            .join(&self.kit_id)
            .join(format!("{:016x}", self.info.capabilities_hash))
    }
}

pub(crate) fn has_host_link_kit() -> bool {
    executable_dir().is_ok_and(|dir| dir.join("link-kit").is_dir())
}

/// Dev-build fallback for `thinpack run` when no host `link-kit` directory is
/// installed next to the CLI (for example `cargo run` with a sibling `thinpack-rt`).
pub(crate) fn find_sibling_dev_runtime(required: &[&'static Module]) -> Option<ResolvedTemplate> {
    let host = Target::current()?;
    let path = executable_dir().ok()?.join(runtime_binary(host));
    if !path.is_file() {
        return None;
    }
    let info = inspect(&path).ok()?;
    if info.version != VERSION {
        return None;
    }
    if !required
        .iter()
        .all(|module| info.capabilities.iter().any(|name| name == module.name))
    {
        return None;
    }
    Some(ResolvedTemplate { path, info })
}

/// Collect kit IDs referenced by installed kits beside the CLI or under `<cache>/kits/<version>/`.
pub(crate) fn installed_kit_ids(cache_dir: &Path) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    let mut inspect_kit = |kit_dir: PathBuf| {
        if let Ok(manifest) = KitManifest::load(&kit_dir.join("kit.json"))
            && manifest.version == VERSION
        {
            ids.insert(manifest.id);
        }
    };
    if let Ok(exe_dir) = executable_dir() {
        inspect_kit(exe_dir.join("link-kit"));
        for entry in fs::read_dir(exe_dir.join("link-kits"))
            .into_iter()
            .flatten()
            .flatten()
        {
            inspect_kit(entry.path());
        }
    }
    let cached_kits = cache_dir.join("kits").join(VERSION);
    for entry in fs::read_dir(cached_kits).into_iter().flatten().flatten() {
        inspect_kit(entry.path());
    }
    ids
}

fn target_is_host(target: Target) -> bool {
    Target::current() == Some(target)
}

fn cache_root(root: &Path) -> PathBuf {
    root.join("link-kits")
}

pub(crate) fn cached_runtimes(root: &Path, hash: Option<u64>) -> impl Iterator<Item = PathBuf> {
    let owned_root = root.to_path_buf();
    let names: BTreeSet<_> = Target::ALL.into_iter().map(runtime_binary).collect();
    cached_selections(root, hash).flat_map(move |selection| {
        let mut runtimes = Vec::new();
        if secure_cache::is_private_cache_descendant(&owned_root, &selection) {
            for name in &names {
                let runtime = selection.join(name);
                if secure_cache::is_private_cache_file(&runtime) {
                    runtimes.push(runtime);
                }
            }
        }
        runtimes.into_iter()
    })
}

pub(crate) fn resolve_artifact(
    packed: &Path,
    manifest: &thinpack_pack::Manifest,
) -> Result<ResolvedTemplate> {
    let target = &manifest.template;
    if target.version != VERSION {
        bail!(
            "{} was packed by thinpack {}; use the matching thinpack CLI instead of {VERSION}",
            packed.display(),
            target.version
        );
    }
    let host = host_target()?;
    if host.binary_target_matches(packed) == Some(false) {
        bail!(
            "{} targets a different platform than {}",
            packed.display(),
            host.triple
        );
    }
    let root = thinpack_secure_fs::cache_root()?;
    for path in cached_runtimes(&root, Some(target.capabilities_hash)) {
        if let Ok(CachedTemplate { info, .. }) = inspect_cached(&path, None, Some(&host))
            && info.matches_target(target)
            && manifest
                .capabilities
                .iter()
                .all(|name| info.capabilities.contains(name))
        {
            crate::cache::touch_template_access(&path);
            return Ok(ResolvedTemplate { path, info });
        }
    }
    let modules = manifest
        .capabilities
        .iter()
        .map(|name| {
            thinpack_caps::module(name)
                .ok_or_else(|| anyhow!("artifact requires unknown capability `{name}`"))
        })
        .collect::<Result<Vec<_>>>()?;
    let selection = Selection::open(host, None, false, &modules)?;
    if !selection.info.matches_target(target) {
        bail!(
            "link kit selection has capabilities hash {:016x}; the artifact requires {:016x}",
            selection.info.capabilities_hash,
            target.capabilities_hash,
        );
    }
    selection.resolve(&root)
}

fn cached_selections(root: &Path, hash: Option<u64>) -> impl Iterator<Item = PathBuf> {
    let hash = hash.map(|hash| format!("{hash:016x}"));
    fs::read_dir(cache_root(root))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(move |kit| {
            let hash = hash.clone();
            fs::read_dir(kit.path())
                .into_iter()
                .flatten()
                .flatten()
                .filter(move |entry| {
                    hash.as_ref()
                        .is_none_or(|hash| entry.file_name() == hash.as_str())
                })
                .map(|entry| entry.path())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spinner_line_formats_frame_target_and_elapsed_time() {
        let line = format_spinner_line(0, "runtime", "x86_64-unknown-linux-gnu", 12.43);
        assert_eq!(
            line,
            "⠋ thinpack: linking runtime for x86_64-unknown-linux-gnu (12.4s)"
        );
        let wrapped = format_spinner_line(
            SPINNER_FRAMES.len() + 1,
            "executable",
            "aarch64-apple-darwin",
            0.0,
        );
        assert_eq!(
            wrapped,
            "⠙ thinpack: linking executable for aarch64-apple-darwin (0.0s)"
        );
    }

    #[test]
    fn link_progress_non_tty_starts_and_finishes_without_spawning() {
        let progress = LinkProgress::start(
            false,
            "runtime",
            "x86_64-unknown-linux-gnu",
            Some(7),
            Instant::now(),
        );
        assert!(progress.handle.is_none());
        progress.finish();
    }
}
