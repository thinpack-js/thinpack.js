use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use thinpack_analyze::Analysis;
use thinpack_caps::Module;
use thinpack_resolve::normalize;
use walkdir::WalkDir;

pub(crate) const TRACE_OUTPUT_ENV: &str = "THINPACK_INTERNAL_TRACE";
pub(crate) const TRACE_FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TraceManifest {
    pub version: u32,
    #[serde(default)]
    pub modules: BTreeSet<String>,
    #[serde(default)]
    pub assets: BTreeSet<String>,
    #[serde(default)]
    pub capabilities: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub(crate) struct ResolvedTrace {
    pub roots: Vec<PathBuf>,
    pub capabilities: BTreeSet<String>,
    pub capability_sources: BTreeMap<String, BTreeSet<PathBuf>>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PackCheckReport {
    pub missing_capabilities: Vec<String>,
    pub missing_files: Vec<String>,
}

impl PackCheckReport {
    pub(crate) const fn is_clean(&self) -> bool {
        self.missing_capabilities.is_empty() && self.missing_files.is_empty()
    }

    pub(crate) fn format_report(&self) -> String {
        if self.is_clean() {
            return "pack check passed: all traced runtime files and capabilities are covered by static analysis\n"
                .to_owned();
        }
        let mut out =
            String::from("pack check found runtime dependencies missed by static analysis:\n");
        if !self.missing_capabilities.is_empty() {
            let csv = self.missing_capabilities.join(",");
            let _ = writeln!(
                out,
                "  missing capabilities: {}",
                self.missing_capabilities.join(", ")
            );
            let _ = writeln!(out, "    fix: pass `--with {csv}` or `--full`");
        }
        if !self.missing_files.is_empty() {
            let _ = writeln!(out, "  missing files:");
            for file in &self.missing_files {
                let _ = writeln!(out, "    - {file}");
            }
            let _ = writeln!(
                out,
                "    fix: pass `--include <path>` or record with `thinpack trace` and pack with `--trace-file`"
            );
        }
        out
    }
}

pub(crate) fn load_trace_file(path: &Path) -> Result<TraceManifest> {
    let bytes =
        fs::read(path).with_context(|| format!("cannot read trace file {}", path.display()))?;
    let manifest: TraceManifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("{}: invalid trace manifest JSON", path.display()))?;
    if manifest.version != TRACE_FORMAT_VERSION {
        bail!(
            "{}: unsupported trace format version {} (expected {TRACE_FORMAT_VERSION})",
            path.display(),
            manifest.version
        );
    }
    for cap in &manifest.capabilities {
        if thinpack_caps::module(cap).is_none() {
            bail!(
                "{}: unknown capability `{cap}`\nRun `thinpack capabilities` to see the modules supported by this CLI.",
                path.display()
            );
        }
    }
    for entry in &manifest.modules {
        validate_portable_path(path, "modules", entry)?;
    }
    for entry in &manifest.assets {
        validate_portable_path(path, "assets", entry)?;
    }
    Ok(manifest)
}

pub(crate) fn load_raw_trace(path: &Path) -> Result<TraceManifest> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(TraceManifest {
                version: TRACE_FORMAT_VERSION,
                ..Default::default()
            });
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("cannot read runtime trace {}", path.display()));
        }
    };
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(TraceManifest {
            version: TRACE_FORMAT_VERSION,
            ..Default::default()
        });
    }
    let manifest: TraceManifest = serde_json::from_slice(&bytes)
        .with_context(|| format!("{}: invalid runtime trace JSON", path.display()))?;
    if manifest.version != TRACE_FORMAT_VERSION {
        bail!(
            "{}: unsupported runtime trace version {} (expected {TRACE_FORMAT_VERSION})",
            path.display(),
            manifest.version
        );
    }
    Ok(manifest)
}

pub(crate) fn normalize_raw_trace(raw: &TraceManifest, root: &Path) -> TraceManifest {
    let root = normalize(root);
    let canonical_root = canonical_or_normalize(&root);
    let ambient = ambient_closure_names();
    let mut normalized = TraceManifest {
        version: TRACE_FORMAT_VERSION,
        modules: BTreeSet::new(),
        assets: BTreeSet::new(),
        capabilities: BTreeSet::new(),
    };
    for path in &raw.modules {
        if let Some(rel) = normalize_host_entry(path, &root, &canonical_root) {
            normalized.modules.insert(rel);
        }
    }
    for path in &raw.assets {
        if let Some(rel) = normalize_host_entry(path, &root, &canonical_root)
            && !normalized.modules.contains(&rel)
        {
            normalized.assets.insert(rel);
        }
    }
    for cap in &raw.capabilities {
        if thinpack_caps::module(cap).is_some() && !ambient.contains(cap.as_str()) {
            normalized.capabilities.insert(cap.clone());
        }
    }
    normalized
}

pub(crate) fn merge_trace(target: &mut TraceManifest, addition: TraceManifest) {
    target.version = TRACE_FORMAT_VERSION;
    target.modules.extend(addition.modules);
    target.assets.extend(addition.assets);
    target
        .assets
        .retain(|asset| !target.modules.contains(asset));
    target.capabilities.extend(addition.capabilities);
}

pub(crate) fn write_trace_file(path: &Path, trace: &TraceManifest) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create directory {}", parent.display()))?;
    }
    let mut json = serde_json::to_string_pretty(trace).context("failed to serialize trace")?;
    json.push('\n');
    fs::write(path, json).with_context(|| format!("cannot write trace file {}", path.display()))
}

pub(crate) fn resolve_trace_files(paths: &[PathBuf], root: &Path) -> Result<ResolvedTrace> {
    let root = normalize(root);
    let canonical_root = canonical_or_normalize(&root);
    let mut resolved = ResolvedTrace::default();

    for trace_path in paths {
        let manifest = load_trace_file(trace_path)?;
        let trace_source =
            normalize(&std::path::absolute(trace_path).unwrap_or_else(|_| trace_path.clone()));
        for cap in manifest.capabilities {
            resolved
                .capability_sources
                .entry(cap.clone())
                .or_default()
                .insert(trace_source.clone());
            resolved.capabilities.insert(cap);
        }

        let mut seen_in_file = BTreeSet::new();
        for rel in manifest.modules.iter().chain(&manifest.assets) {
            if !seen_in_file.insert(rel.as_str()) {
                continue;
            }
            let joined = normalize(&root.join(rel));
            let metadata = match fs::metadata(&joined) {
                Ok(meta) => meta,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    resolved.warnings.push(format!(
                        "{}: traced path `{rel}` no longer exists; skipping",
                        trace_path.display()
                    ));
                    continue;
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "{}: cannot inspect traced path `{rel}`",
                            trace_path.display()
                        )
                    });
                }
            };
            let canonical = canonicalize_host_path(&joined).with_context(|| {
                format!(
                    "{}: cannot resolve traced path `{rel}`",
                    trace_path.display()
                )
            })?;
            if !canonical.starts_with(&canonical_root) {
                bail!(
                    "{}: traced path `{rel}` resolves to {}, outside the project root {}",
                    trace_path.display(),
                    canonical.display(),
                    root.display()
                );
            }
            if metadata.is_dir() {
                let allow_node_modules = Path::new(rel)
                    .components()
                    .any(|comp| comp.as_os_str() == "node_modules");
                walk_traced_dir(&joined, &canonical_root, allow_node_modules, |file| {
                    resolved.roots.push(file);
                })?;
            } else {
                resolved.roots.push(joined);
            }
        }
    }

    resolved.roots.sort();
    resolved.roots.dedup();
    Ok(resolved)
}

pub(crate) fn check_pack_parity(
    root: &Path,
    analysis: &Analysis,
    static_caps: &[&'static Module],
    observed: &TraceManifest,
) -> PackCheckReport {
    let covered_caps: BTreeSet<&str> = static_caps.iter().map(|module| module.name).collect();
    let ambient = ambient_closure_names();
    let missing_capabilities: Vec<String> = observed
        .capabilities
        .iter()
        .filter(|cap| !covered_caps.contains(cap.as_str()) && !ambient.contains(cap.as_str()))
        .cloned()
        .collect();

    let normalized_root = normalize(root);
    let canonical_root = canonical_or_normalize(&normalized_root);

    let mut covered_files = BTreeSet::new();
    for path in analysis
        .files
        .iter()
        .chain(&analysis.data_files)
        .chain(&analysis.manifests)
    {
        covered_files.insert(canonical_or_normalize(path));
        covered_files.insert(normalize(path));
    }

    let enumerated_dirs: BTreeSet<PathBuf> = analysis
        .static_dirs
        .iter()
        .filter(|(_, filter)| filter.is_enumerated())
        .map(|(dir, _)| canonical_or_normalize(dir))
        .collect();

    let observed_paths: BTreeSet<&str> = observed
        .modules
        .iter()
        .chain(&observed.assets)
        .map(String::as_str)
        .collect();

    let mut missing_files = Vec::new();
    for rel in observed_paths {
        let joined = normalize(&normalized_root.join(rel));
        let canonical = canonicalize_host_path(&joined)
            .unwrap_or_else(|_| normalize(&canonical_root.join(rel)));
        if fs::metadata(&canonical).is_ok_and(|meta| meta.is_dir()) {
            if enumerated_dirs.contains(&canonical) {
                continue;
            }
            let allow_node_modules = Path::new(rel)
                .components()
                .any(|comp| comp.as_os_str() == "node_modules");
            let mut has_uncovered = false;
            let _ = walk_traced_dir(&canonical, &canonical_root, allow_node_modules, |file| {
                let canon_file = canonical_or_normalize(&file);
                if !covered_files.contains(&canon_file) && !covered_files.contains(&file) {
                    has_uncovered = true;
                }
            });
            if has_uncovered {
                missing_files.push(rel.to_owned());
            }
        } else if !covered_files.contains(&canonical) && !covered_files.contains(&joined) {
            missing_files.push(rel.to_owned());
        }
    }

    PackCheckReport {
        missing_capabilities,
        missing_files,
    }
}

fn validate_portable_path(trace_path: &Path, field: &str, entry: &str) -> Result<()> {
    if entry.is_empty() {
        bail!("{}: `{field}` contains an empty path", trace_path.display());
    }
    if entry.contains('\\') {
        bail!(
            "{}: `{field}` path `{entry}` must use `/` separators",
            trace_path.display()
        );
    }
    let path = Path::new(entry);
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(_) => has_normal = true,
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!(
                    "{}: `{field}` path `{entry}` must be relative to the project root without `..`",
                    trace_path.display()
                );
            }
        }
    }
    if !has_normal {
        bail!(
            "{}: `{field}` path `{entry}` must name a path inside the project root",
            trace_path.display()
        );
    }
    Ok(())
}

fn to_posix_relative(relative: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(segment) => {
                if segment == ".git" {
                    return None;
                }
                parts.push(segment.to_string_lossy());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn ambient_closure_names() -> BTreeSet<&'static str> {
    let roots: Vec<String> = thinpack_caps::baseline()
        .map(|module| module.name.to_owned())
        .collect();
    thinpack_caps::closure(&roots)
        .unwrap_or_default()
        .into_iter()
        .map(|module| module.name)
        .collect()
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

fn canonicalize_host_path(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path).map(strip_windows_verbatim)
}

/// Maps a recorded host path to a project-relative entry. The target must lie
/// inside the root; the lexical spelling wins when it does, so symbolic links
/// the program resolved through (pnpm or workspace packages) are packed too.
fn normalize_host_entry(raw_path: &str, root: &Path, canonical_root: &Path) -> Option<String> {
    let path = Path::new(raw_path);
    if path.as_os_str().is_empty() {
        return None;
    }
    let canonical = canonicalize_host_path(path).ok()?;
    let canonical_relative = canonical.strip_prefix(canonical_root).ok()?;
    let relative = path
        .strip_prefix(root)
        .or_else(|_| path.strip_prefix(canonical_root))
        .unwrap_or(canonical_relative);
    to_posix_relative(relative)
}

fn canonical_or_normalize(path: &Path) -> PathBuf {
    canonicalize_host_path(path).unwrap_or_else(|_| normalize(path))
}

fn walk_traced_dir(
    dir: &Path,
    canonical_root: &Path,
    allow_node_modules: bool,
    mut visit: impl FnMut(PathBuf),
) -> Result<()> {
    let walker = WalkDir::new(dir)
        .follow_links(true)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.path_is_symlink()
                && !canonicalize_host_path(entry.path())
                    .is_ok_and(|target| target.starts_with(canonical_root))
            {
                return false;
            }
            !entry.file_type().is_dir()
                || (entry.file_name() != ".git"
                    && (allow_node_modules || entry.file_name() != "node_modules"))
        });
    for entry in walker {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if is_dangling_symlink_error(&error) => continue,
            Err(error) => return Err(io::Error::from(error).into()),
        };
        if !entry.file_type().is_file() {
            continue;
        }
        if canonicalize_host_path(entry.path())
            .is_ok_and(|target| target.starts_with(canonical_root))
        {
            visit(normalize(entry.path()));
        }
    }
    Ok(())
}

fn is_dangling_symlink_error(error: &walkdir::Error) -> bool {
    error
        .path()
        .is_some_and(|p| fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()))
        && error.io_error().is_some_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|&s| s.to_owned()).collect()
    }

    #[test]
    fn normalize_raw_trace_filters_outside_git_root_duplicates_and_ambient_caps() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside.js");
        let root = dir.path().join("project");
        let mod_a = root.join("src/a.js");
        let asset_b = root.join("data/b.json");
        let git_head = root.join(".git/HEAD");
        write(&outside, "module.exports = 0;");
        write(&mod_a, "module.exports = 1;");
        write(&asset_b, "{}");
        write(&git_head, "ref: refs/heads/main\n");

        let raw = TraceManifest {
            version: TRACE_FORMAT_VERSION,
            modules: BTreeSet::from([
                mod_a.to_string_lossy().into_owned(),
                outside.to_string_lossy().into_owned(),
                root.to_string_lossy().into_owned(),
                git_head.to_string_lossy().into_owned(),
                root.join("missing.js").to_string_lossy().into_owned(),
            ]),
            assets: BTreeSet::from([
                mod_a.to_string_lossy().into_owned(),
                asset_b.to_string_lossy().into_owned(),
                git_head.to_string_lossy().into_owned(),
            ]),
            capabilities: set(&[
                "fs",
                "fetch",
                "console",
                "buffer",
                "util",
                "querystring",
                "not_a_real_cap",
            ]),
        };

        let normalized = normalize_raw_trace(&raw, &root);
        assert_eq!(normalized.version, TRACE_FORMAT_VERSION);
        assert_eq!(normalized.modules, set(&["src/a.js"]));
        assert_eq!(normalized.assets, set(&["data/b.json"]));
        assert_eq!(normalized.capabilities, set(&["fetch", "fs"]));
    }

    #[test]
    fn merge_trace_unions_entries_and_promotes_assets_to_modules() {
        let mut target = TraceManifest {
            version: 0,
            modules: set(&["src/a.js"]),
            assets: set(&["src/b.js", "data/1.json"]),
            capabilities: set(&["fs"]),
        };
        let addition = TraceManifest {
            version: TRACE_FORMAT_VERSION,
            modules: set(&["src/b.js", "src/c.js"]),
            assets: set(&["src/a.js", "data/2.json"]),
            capabilities: set(&["fetch", "fs"]),
        };

        merge_trace(&mut target, addition);
        assert_eq!(target.version, TRACE_FORMAT_VERSION);
        assert_eq!(target.modules, set(&["src/a.js", "src/b.js", "src/c.js"]));
        assert_eq!(target.assets, set(&["data/1.json", "data/2.json"]));
        assert_eq!(target.capabilities, set(&["fetch", "fs"]));
    }

    #[test]
    fn load_trace_file_validates_version_paths_and_capabilities() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("trace.json");

        for (json, needle) in [
            (
                r#"{"version":99,"modules":[],"assets":[],"capabilities":[]}"#,
                "unsupported trace format version 99",
            ),
            (
                r#"{"version":1,"modules":["../escape.js"],"assets":[],"capabilities":[]}"#,
                "must be relative to the project root without `..`",
            ),
            (
                r#"{"version":1,"modules":[],"assets":["/abs/file.json"],"capabilities":[]}"#,
                "must be relative to the project root without `..`",
            ),
            (
                r#"{"version":1,"modules":[],"assets":[""],"capabilities":[]}"#,
                "contains an empty path",
            ),
            (
                r#"{"version":1,"modules":["src\\win.js"],"assets":[],"capabilities":[]}"#,
                "must use `/` separators",
            ),
            (
                r#"{"version":1,"modules":[],"assets":[],"capabilities":["bogus_cap"]}"#,
                "unknown capability `bogus_cap`",
            ),
        ] {
            write(&file, json);
            let err = load_trace_file(&file).expect_err(needle).to_string();
            assert!(err.contains(needle), "expected {needle:?} in {err}");
        }

        let valid = TraceManifest {
            version: TRACE_FORMAT_VERSION,
            modules: set(&["src/plugin.js"]),
            assets: set(&["data/config.json"]),
            capabilities: set(&["fs", "zlib"]),
        };
        let nested = dir.path().join("nested/thinpack.trace.json");
        write_trace_file(&nested, &valid).unwrap();
        assert_eq!(load_trace_file(&nested).unwrap(), valid);
    }

    #[test]
    fn load_raw_trace_handles_missing_and_empty_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.json");
        let empty_expected = TraceManifest {
            version: TRACE_FORMAT_VERSION,
            ..Default::default()
        };
        assert_eq!(load_raw_trace(&missing).unwrap(), empty_expected);

        let empty = dir.path().join("empty.json");
        write(&empty, "  \n");
        assert_eq!(load_raw_trace(&empty).unwrap(), empty_expected);
    }

    #[test]
    fn resolve_trace_files_expands_files_dirs_and_warns_on_missing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        write(&root.join("src/a.js"), "module.exports = 1;");
        write(&root.join("assets/one.json"), "{}");
        write(&root.join("assets/.git/HEAD"), "ref: main");
        write(&root.join("assets/node_modules/skip/index.js"), "");
        write(
            &root.join("node_modules/pkg/index.js"),
            "module.exports = 2;",
        );

        let trace_path = root.join("thinpack.trace.json");
        let manifest = TraceManifest {
            version: TRACE_FORMAT_VERSION,
            modules: set(&["src/a.js", "src/gone.js"]),
            assets: set(&["assets", "node_modules/pkg"]),
            capabilities: set(&["fetch"]),
        };
        write_trace_file(&trace_path, &manifest).unwrap();

        let resolved = resolve_trace_files(&[trace_path], &root).unwrap();
        assert_eq!(resolved.capabilities, set(&["fetch"]));
        assert_eq!(resolved.warnings.len(), 1);
        assert!(
            resolved.warnings[0].contains("src/gone.js")
                && resolved.warnings[0].contains("no longer exists"),
            "{:?}",
            resolved.warnings
        );
        assert_eq!(
            resolved.roots,
            vec![
                normalize(&root.join("assets/one.json")),
                normalize(&root.join("node_modules/pkg/index.js")),
                normalize(&root.join("src/a.js")),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolve_trace_files_rejects_symlink_escape() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("secret.txt");
        let root = dir.path().join("project");
        write(&outside, "secret");
        fs::create_dir_all(&root).unwrap();
        symlink(&outside, root.join("leak.txt")).unwrap();

        let trace_path = root.join("trace.json");
        write_trace_file(
            &trace_path,
            &TraceManifest {
                version: TRACE_FORMAT_VERSION,
                modules: BTreeSet::new(),
                assets: set(&["leak.txt"]),
                capabilities: BTreeSet::new(),
            },
        )
        .unwrap();

        let err = resolve_trace_files(&[trace_path], &root)
            .expect_err("escape must fail")
            .to_string();
        assert!(err.contains("outside the project root"), "{err}");
    }

    #[test]
    fn check_pack_parity_detects_missing_capabilities_files_and_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        let entry = root.join("index.js");
        write(
            &entry,
            "const fs = require('node:fs');\n\
             const path = require('node:path');\n\
             fs.readdirSync(path.join(__dirname, 'enum-dir'));\n",
        );
        write(&root.join("enum-dir/a.txt"), "ok");
        write(&root.join("untracked-dir/b.txt"), "missed");
        write(&root.join("plugin.js"), "module.exports = 1;");

        let analyzed = crate::capabilities::analyze_entry(
            &crate::options::CommonOptions {
                entry: Some(entry),
                root: Some(root),
                no_config: true,
                ..Default::default()
            },
            None,
        )
        .unwrap();

        let clean_observed = TraceManifest {
            version: TRACE_FORMAT_VERSION,
            modules: set(&["index.js"]),
            assets: set(&["enum-dir", "enum-dir/a.txt"]),
            capabilities: set(&["fs", "path"]),
        };
        let clean = check_pack_parity(
            &analyzed.root,
            &analyzed.analysis,
            &analyzed.capabilities,
            &clean_observed,
        );
        assert!(clean.is_clean(), "{clean:?}");
        assert_eq!(
            clean.format_report(),
            "pack check passed: all traced runtime files and capabilities are covered by static analysis\n"
        );

        let dirty_observed = TraceManifest {
            version: TRACE_FORMAT_VERSION,
            modules: set(&["index.js", "plugin.js"]),
            assets: set(&["enum-dir", "untracked-dir"]),
            capabilities: set(&["fs", "fetch", "zlib"]),
        };
        let dirty = check_pack_parity(
            &analyzed.root,
            &analyzed.analysis,
            &analyzed.capabilities,
            &dirty_observed,
        );
        assert!(!dirty.is_clean());
        assert_eq!(dirty.missing_capabilities, vec!["fetch", "zlib"]);
        assert_eq!(dirty.missing_files, vec!["plugin.js", "untracked-dir"]);
        let rendered = dirty.format_report();
        assert!(rendered.contains("--with fetch,zlib"), "{rendered}");
        assert!(rendered.contains("--full"), "{rendered}");
        assert!(rendered.contains("plugin.js"), "{rendered}");
        assert!(rendered.contains("untracked-dir"), "{rendered}");
        assert!(rendered.contains("--include <path>"), "{rendered}");
        assert!(rendered.contains("thinpack trace"), "{rendered}");
    }
}
