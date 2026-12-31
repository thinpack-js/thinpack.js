use std::collections::BTreeSet;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};

/// Internal environment variable carrying the runtime trace output file path.
pub const TRACE_OUTPUT_ENV: &str = "THINPACK_INTERNAL_TRACE";

/// Current schema version for serialized [`RuntimeTrace`] files.
pub const TRACE_FORMAT_VERSION: u32 = 1;

/// Deduplicated host modules, host assets, and capabilities observed during a
/// runtime execution.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeTrace {
    pub version: u32,
    pub modules: BTreeSet<String>,
    pub assets: BTreeSet<String>,
    pub capabilities: BTreeSet<String>,
}

impl RuntimeTrace {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            version: TRACE_FORMAT_VERSION,
            modules: BTreeSet::new(),
            assets: BTreeSet::new(),
            capabilities: BTreeSet::new(),
        }
    }
}

#[derive(Debug)]
struct TraceRecorder {
    output_path: PathBuf,
    data: Mutex<RuntimeTrace>,
    /// Symbolic links module resolution crossed, as `(canonical, lexical)`
    /// directory or file pairs.
    links: Mutex<BTreeSet<(PathBuf, PathBuf)>>,
}

impl TraceRecorder {
    const fn new(output_path: PathBuf) -> Self {
        Self {
            output_path,
            data: Mutex::new(RuntimeTrace::new()),
            links: Mutex::new(BTreeSet::new()),
        }
    }

    fn record_module(&self, path: &Path) {
        let Some(resolved) = resolve_host_path(path) else {
            return;
        };
        let mut guard = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        guard.modules.insert(resolved);
    }

    fn record_link(&self, lexical: &Path, canonical: &Path) {
        if is_virtual_path(lexical) || lexical == canonical {
            return;
        }
        self.links
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((canonical.to_path_buf(), lexical.to_path_buf()));
    }

    fn record_asset(&self, path: &Path) {
        let Some(resolved) = resolve_host_path(path) else {
            return;
        };
        let mut guard = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        guard.assets.insert(resolved);
    }

    fn record_capability(&self, capability: &str) {
        if capability.is_empty() {
            return;
        }
        let mut guard = self.data.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.capabilities.contains(capability) {
            guard.capabilities.insert(capability.to_owned());
        }
    }

    /// The recorded trace, where every module below a crossed link is also
    /// listed under the link's path so packing recreates the link.
    fn snapshot(&self) -> RuntimeTrace {
        let mut trace = self
            .data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let links = self.links.lock().unwrap_or_else(PoisonError::into_inner);
        let linked: Vec<String> = trace
            .modules
            .iter()
            .flat_map(|module| {
                links.iter().filter_map(|(canonical, lexical)| {
                    let rest = Path::new(module).strip_prefix(canonical).ok()?;
                    let path = if rest.as_os_str().is_empty() {
                        lexical.clone()
                    } else {
                        lexical.join(rest)
                    };
                    Some(path.to_string_lossy().into_owned())
                })
            })
            .collect();
        trace.modules.extend(linked);
        trace
    }

    fn flush(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec_pretty(&self.snapshot())
            .map_err(|error| io::Error::other(format!("serialize runtime trace: {error}")))?;
        if let Some(parent) = self.output_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&self.output_path, bytes)
    }
}

static RECORDER: OnceLock<TraceRecorder> = OnceLock::new();

/// Initializes the process-wide runtime tracer from [`TRACE_OUTPUT_ENV`].
///
/// Must be called once during single-threaded startup before user JavaScript
/// runs. When the environment variable is present, it is removed so user code
/// and child processes never observe it; non-empty values enable tracing.
pub fn init_from_env() {
    let Some(raw) = std::env::var_os(TRACE_OUTPUT_ENV) else {
        return;
    };
    // SAFETY: startup is single-threaded and no user code has run yet.
    unsafe {
        std::env::remove_var(TRACE_OUTPUT_ENV);
    }
    if raw.is_empty() {
        return;
    }
    let raw_path = PathBuf::from(raw);
    let output_path = std::path::absolute(&raw_path).unwrap_or(raw_path);
    if RECORDER.set(TraceRecorder::new(output_path)).is_ok() {
        thinpack_engine::install_trace_hooks(record_capability, record_module);
    }
}

/// Returns whether runtime tracing is active in this process.
#[inline]
#[must_use]
pub fn is_enabled() -> bool {
    RECORDER.get().is_some()
}

/// Records a resolved or loaded host module path.
pub fn record_module(path: &Path) {
    let Some(recorder) = RECORDER.get() else {
        return;
    };
    recorder.record_module(path);
}

/// Records that module resolution reached the absolute, normalized `lexical`
/// path through symbolic links that resolve to `canonical`.
pub fn record_link(lexical: &Path, canonical: &Path) {
    let Some(recorder) = RECORDER.get() else {
        return;
    };
    recorder.record_link(lexical, canonical);
}

/// Records an accessed host asset file or directory path.
pub fn record_asset(path: &Path) {
    let Some(recorder) = RECORDER.get() else {
        return;
    };
    recorder.record_asset(path);
}

/// Records a runtime capability identifier (e.g. `"fs"`, `"fetch"`, `"wasm"`).
pub fn record_capability(capability: &str) {
    let Some(recorder) = RECORDER.get() else {
        return;
    };
    recorder.record_capability(capability);
}

/// Writes the current runtime trace snapshot to disk as pretty-printed JSON.
///
/// Safe and idempotent if called from both `process.exit()` and normal shutdown.
pub fn flush() {
    let Some(recorder) = RECORDER.get() else {
        return;
    };
    let _ = recorder.flush();
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() && !normalized.has_root() {
                    normalized.push(component.as_os_str());
                }
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

fn is_virtual_path(path: &Path) -> bool {
    let mut saw_root = false;
    for component in path.components() {
        match component {
            Component::RootDir => saw_root = true,
            Component::Prefix(prefix) => {
                if matches!(
                    prefix.kind(),
                    std::path::Prefix::UNC(..) | std::path::Prefix::VerbatimUNC(..)
                ) {
                    return false;
                }
            }
            Component::CurDir => {}
            Component::Normal(segment) if saw_root => {
                #[cfg(windows)]
                return segment.eq_ignore_ascii_case("__thinpack__");
                #[cfg(not(windows))]
                return segment == "__thinpack__";
            }
            Component::Normal(_) | Component::ParentDir => return false,
        }
    }
    false
}

#[cfg(not(windows))]
const fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    path
}

#[cfg(windows)]
fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\")
        && !rest.starts_with("UNC\\")
    {
        return PathBuf::from(rest);
    }
    path
}

fn resolve_host_path(path: &Path) -> Option<String> {
    if path.as_os_str().is_empty() {
        return None;
    }
    // Check lexical normalization of rooted paths first so `/__thinpack__/...`
    // is recognized as virtual on every platform (including Windows where a
    // drive-less leading `/` is not `is_absolute()`).
    if path.has_root() {
        let normalized = normalize_lexical(path);
        if is_virtual_path(&normalized) {
            return None;
        }
    }
    let absolute = if path.is_absolute() {
        normalize_lexical(path)
    } else if let Ok(cwd) = std::env::current_dir() {
        normalize_lexical(&cwd.join(path))
    } else {
        normalize_lexical(path)
    };
    if is_virtual_path(&absolute) {
        return None;
    }
    let resolved = std::fs::canonicalize(&absolute)
        .map(strip_windows_verbatim)
        .unwrap_or(absolute);
    if is_virtual_path(&resolved) {
        return None;
    }
    Some(resolved.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        RuntimeTrace, TRACE_FORMAT_VERSION, TraceRecorder, is_virtual_path, normalize_lexical,
        resolve_host_path, strip_windows_verbatim,
    };

    #[test]
    fn skips_virtual_paths_and_normalizes_host_paths() {
        for virtual_path in [
            "/__thinpack__",
            "/__thinpack__/main.js",
            "/__thinpack__/lib/../data.json",
            "/../__thinpack__/entry.mjs",
        ] {
            assert!(
                is_virtual_path(&normalize_lexical(Path::new(virtual_path))),
                "{virtual_path} must be treated as virtual"
            );
            assert!(
                resolve_host_path(Path::new(virtual_path)).is_none(),
                "{virtual_path} must be skipped"
            );
        }

        assert!(resolve_host_path(Path::new("")).is_none());

        for host_path in [
            "/__thinpack__/../etc/hosts",
            "/__thinpack__extra/file.js",
            "relative/__thinpack__/data.txt",
        ] {
            assert!(
                resolve_host_path(Path::new(host_path)).is_some(),
                "{host_path} must resolve as a host path"
            );
        }
    }

    #[test]
    fn recorder_deduplicates_resolves_flushes_and_roundtrips_json() {
        let base = std::env::temp_dir().join(format!("thinpack-trace-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create temp dir");

        let module_file = base.join("entry.js");
        let asset_file = base.join("data.txt");
        std::fs::write(&module_file, "console.log(1);\n").expect("write module");
        std::fs::write(&asset_file, "payload").expect("write asset");

        let output = base.join("nested").join("trace.json");
        let recorder = TraceRecorder::new(output.clone());

        // Virtual and empty entries are ignored.
        recorder.record_module(Path::new("/__thinpack__/main.js"));
        recorder.record_asset(Path::new("/__thinpack__/asset.txt"));
        recorder.record_capability("");

        // Duplicate host entries with non-normalized spellings deduplicate cleanly.
        recorder.record_module(&module_file);
        recorder.record_module(&base.join("sub").join("..").join("entry.js"));
        recorder.record_asset(&asset_file);
        recorder.record_asset(&base.join(".").join("data.txt"));
        recorder.record_capability("fs");
        recorder.record_capability("fetch");
        recorder.record_capability("fs");

        // Flush is idempotent and creates missing parent directories.
        recorder.flush().expect("first flush");
        recorder.flush().expect("second flush");

        let raw = std::fs::read_to_string(&output).expect("read trace output");
        let parsed: RuntimeTrace = serde_json::from_str(&raw).expect("parse RuntimeTrace JSON");

        let expected_module = std::fs::canonicalize(&module_file)
            .map_or_else(|_| module_file.clone(), strip_windows_verbatim)
            .to_string_lossy()
            .into_owned();
        let expected_asset = std::fs::canonicalize(&asset_file)
            .map_or_else(|_| asset_file.clone(), strip_windows_verbatim)
            .to_string_lossy()
            .into_owned();

        assert_eq!(parsed.version, TRACE_FORMAT_VERSION);
        assert_eq!(parsed.modules.len(), 1);
        assert!(parsed.modules.contains(&expected_module));
        assert_eq!(parsed.assets.len(), 1);
        assert!(parsed.assets.contains(&expected_asset));
        assert_eq!(
            parsed.capabilities.iter().cloned().collect::<Vec<_>>(),
            vec!["fetch".to_owned(), "fs".to_owned()]
        );

        // Relative paths resolve against current_dir even when non-existent.
        let cwd = std::env::current_dir().expect("cwd");
        let relative = PathBuf::from("nonexistent-thinpack-trace-asset.bin");
        let resolved_rel = resolve_host_path(&relative).expect("resolve relative path");
        assert_eq!(
            PathBuf::from(&resolved_rel),
            normalize_lexical(&cwd.join(&relative))
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn snapshot_lists_modules_under_crossed_links() {
        let recorder = TraceRecorder::new(PathBuf::from("unused.json"));
        let store = Path::new("/p/node_modules/.pnpm/semver@7/node_modules/semver");
        let link = Path::new("/p/node_modules/semver");
        let files = ["index.js", "classes/range.js"];
        let text = |path: PathBuf| path.to_string_lossy().into_owned();
        {
            let mut data = recorder.data.lock().unwrap();
            data.modules.insert("/p/main.cjs".to_owned());
            data.modules
                .extend(files.iter().map(|file| text(store.join(file))));
        }
        recorder.record_link(link, store);
        recorder.record_link(Path::new("/p/main.cjs"), Path::new("/p/main.cjs"));
        recorder.record_link(Path::new("/__thinpack__/node_modules/x"), store);

        let modules = recorder.snapshot().modules;
        for file in files {
            let expected = text(link.join(file));
            assert!(
                modules.contains(&expected),
                "{expected} missing: {modules:?}"
            );
        }
        assert_eq!(modules.len(), 5, "{modules:?}");
    }
}
