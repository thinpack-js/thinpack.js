//! Package manifest parsing and asset pattern expansion for Tier-A npm/Node
//! packaging metadata: platform constraints (`os`/`cpu`/`libc`),
//! `node-pre-gyp` `"binary"` descriptors, legacy `pkg.assets`, and the
//! first-class `package.json#thinpack` manifest field.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobSetBuilder};
use rustc_hash::FxHashSet;
use serde_json::Value as JsonValue;
use thinpack_resolve::{EntryKind, FileSystem};

use crate::TargetPlatform;

/// The manifest fields static analysis understands for one package.
#[derive(Debug, Default)]
pub(crate) struct PackageManifest {
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) os: Vec<String>,
    pub(crate) cpu: Vec<String>,
    pub(crate) libc: Vec<String>,
    pub(crate) pkg_assets: Vec<String>,
    pub(crate) thinpack: Option<ThinpackManifest>,
    pub(crate) optional_dependencies: BTreeSet<String>,
    pub(crate) binary: Option<NodePreGypBinary>,
}

impl PackageManifest {
    pub(crate) fn matches_target(&self, target: TargetPlatform) -> bool {
        target.matches_constraints(&self.os, &self.cpu, &self.libc)
    }

    pub(crate) fn identity(&self) -> Option<(&str, Option<&str>)> {
        Some((self.name.as_deref()?, self.version.as_deref()))
    }
}

/// First-class `package.json#thinpack` declaration allowing a package to ship
/// non-statically-reachable files or request runtime capabilities explicitly.
#[derive(Debug, Default)]
pub(crate) struct ThinpackManifest {
    pub(crate) include: Vec<String>,
    pub(crate) with: Vec<String>,
}

/// The `node-pre-gyp` (`@mapbox/node-pre-gyp`) `"binary"` configuration in
/// `package.json`.
#[derive(Debug, Default)]
pub(crate) struct NodePreGypBinary {
    pub(crate) module_name: Option<String>,
    pub(crate) module_path: Option<String>,
    pub(crate) napi_versions: Vec<u32>,
    pub(crate) package_name: Option<String>,
    pub(crate) version: Option<String>,
}

/// Tolerantly parses a `package.json` document into [`PackageManifest`],
/// ignoring malformed or unexpected field types.
pub(crate) fn parse(bytes: &[u8]) -> Option<PackageManifest> {
    let JsonValue::Object(root) = serde_json::from_slice::<JsonValue>(bytes).ok()? else {
        return None;
    };
    let name = non_empty_string(root.get("name"));
    let version = non_empty_string(root.get("version"));
    let os = string_list(root.get("os"));
    let cpu = string_list(root.get("cpu"));
    let libc = string_list(root.get("libc"));
    let optional_dependencies = key_set(root.get("optionalDependencies"));
    let pkg_assets = root
        .get("pkg")
        .and_then(JsonValue::as_object)
        .map_or_default(|pkg| string_or_list(pkg.get("assets")));
    let thinpack = root
        .get("thinpack")
        .and_then(JsonValue::as_object)
        .map(|obj| ThinpackManifest {
            include: string_or_list(obj.get("include")),
            with: string_or_list(obj.get("with")),
        });
    let binary = root
        .get("binary")
        .and_then(JsonValue::as_object)
        .map(|obj| NodePreGypBinary {
            module_name: non_empty_string(obj.get("module_name")),
            module_path: non_empty_string(obj.get("module_path")),
            napi_versions: u32_list(obj.get("napi_versions")),
            package_name: name.clone(),
            version: version.clone(),
        });
    Some(PackageManifest {
        name,
        version,
        os,
        cpu,
        libc,
        pkg_assets,
        thinpack,
        optional_dependencies,
        binary,
    })
}

fn non_empty_string(value: Option<&JsonValue>) -> Option<String> {
    value
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn string_list(value: Option<&JsonValue>) -> Vec<String> {
    value.and_then(JsonValue::as_array).map_or_default(|items| {
        items
            .iter()
            .filter_map(JsonValue::as_str)
            .map(str::to_owned)
            .collect()
    })
}

fn string_or_list(value: Option<&JsonValue>) -> Vec<String> {
    match value {
        Some(JsonValue::String(text)) => vec![text.clone()],
        Some(JsonValue::Array(_)) => string_list(value),
        _ => Vec::new(),
    }
}

fn key_set(value: Option<&JsonValue>) -> BTreeSet<String> {
    value
        .and_then(JsonValue::as_object)
        .map_or_default(|obj| obj.keys().cloned().collect())
}

fn u32_list(value: Option<&JsonValue>) -> Vec<u32> {
    value.and_then(JsonValue::as_array).map_or_default(|items| {
        items
            .iter()
            .filter_map(|item| match item {
                JsonValue::Number(num) => num.as_u64().and_then(|v| u32::try_from(v).ok()),
                JsonValue::String(text) => text.parse::<u32>().ok(),
                _ => None,
            })
            .collect()
    })
}

const KNOWN_OS_TOKENS: &[&str] = &[
    "linux", "darwin", "win32", "freebsd", "openbsd", "android", "sunos", "aix",
];
const KNOWN_ARCH_TOKENS: &[&str] = &["x64", "arm64", "ia32", "arm", "ppc64", "s390x", "riscv64"];

fn optional_dependency_tokens(name: &str) -> Vec<&str> {
    name.split(['/', '-', '_'])
        .filter(|token| !token.is_empty())
        .collect()
}

/// Whether an optional dependency's package name selects the target platform,
/// such as `@scope/linux-x64` or `@scope/package-linux-x64-gnu`.
pub(crate) fn optional_dependency_matches_target(name: &str, target: TargetPlatform) -> bool {
    let tokens = optional_dependency_tokens(name);
    let targets_os_arch = tokens
        .windows(2)
        .any(|pair| pair[0] == target.os && pair[1] == target.arch);
    if !targets_os_arch {
        return false;
    }
    if target.os == "linux"
        && let Some(libc) = target.libc
        && tokens
            .iter()
            .any(|token| matches!(*token, "gnu" | "glibc" | "musl"))
    {
        let matches_libc = if libc == "musl" {
            tokens.contains(&"musl")
        } else {
            tokens.iter().any(|token| matches!(*token, "gnu" | "glibc"))
        };
        if !matches_libc {
            return false;
        }
    }
    true
}

/// Whether an optional dependency's package name explicitly names a different
/// platform tuple (e.g. `@scope/pkg-darwin-arm64` when targeting `linux-x64`).
pub(crate) fn optional_dependency_targets_other_platform(
    name: &str,
    target: TargetPlatform,
) -> bool {
    let tokens = optional_dependency_tokens(name);
    let names_platform = tokens
        .windows(2)
        .any(|pair| KNOWN_OS_TOKENS.contains(&pair[0]) && KNOWN_ARCH_TOKENS.contains(&pair[1]));
    names_platform && !optional_dependency_matches_target(name, target)
}

/// Expand manifest asset/include glob patterns strictly within `package_root`,
/// rejecting parent-directory escapes (`..`), absolute paths, symbolic link
/// escapes, and `node_modules`.
pub(crate) fn expand_manifest_patterns(
    fs: &dyn FileSystem,
    package_root: &Path,
    patterns: &[String],
) -> Vec<PathBuf> {
    let canonical_root = fs
        .realpath(package_root)
        .unwrap_or_else(|_| thinpack_resolve::normalize(package_root));
    let mut files = BTreeSet::new();
    let mut glob_groups: BTreeMap<PathBuf, Vec<globset::Glob>> = BTreeMap::new();
    for raw in patterns {
        let Some(pattern) = normalize_pattern(raw) else {
            continue;
        };
        if pattern.split('/').any(|part| part == "node_modules") {
            continue;
        }
        if !has_glob_meta(&pattern) {
            let candidate = package_root.join(&pattern);
            if has_symlink_below(fs, package_root, &candidate)
                || !is_within_canonical_root(fs, &canonical_root, &candidate)
            {
                continue;
            }
            if fs.is_file(&candidate) {
                files.insert(candidate);
            } else if fs.is_dir(&candidate) {
                let mut walked = BTreeSet::new();
                walk_files(fs, &candidate, &mut walked);
                for file in walked {
                    if is_within_canonical_root(fs, &canonical_root, &file) {
                        files.insert(file);
                    }
                }
            }
            continue;
        }
        let Ok(glob) = GlobBuilder::new(&pattern).literal_separator(true).build() else {
            continue;
        };
        let start = pattern_start(package_root, &pattern);
        glob_groups.entry(start).or_default().push(glob);
    }

    for (start, globs) in glob_groups {
        if has_symlink_below(fs, package_root, &start)
            || !fs.is_dir(&start)
            || !is_within_canonical_root(fs, &canonical_root, &start)
        {
            continue;
        }
        let mut builder = GlobSetBuilder::new();
        for glob in globs {
            builder.add(glob);
        }
        let Ok(matcher) = builder.build() else {
            continue;
        };
        let mut walked = BTreeSet::new();
        walk_files(fs, &start, &mut walked);
        for file in walked {
            if let Some(relative) = relative_posix(package_root, &file)
                && matcher.is_match(&relative)
                && is_within_canonical_root(fs, &canonical_root, &file)
            {
                files.insert(file);
            }
        }
    }
    files.into_iter().collect()
}

/// Whether any path component strictly below `root` up to and including
/// `target` is a symbolic link.
fn has_symlink_below(fs: &dyn FileSystem, root: &Path, target: &Path) -> bool {
    let Ok(relative) = target.strip_prefix(root) else {
        return true;
    };
    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component.as_os_str());
        if fs.is_symlink(&current) {
            return true;
        }
    }
    false
}

fn is_within_canonical_root(fs: &dyn FileSystem, canonical_root: &Path, path: &Path) -> bool {
    fs.realpath(path)
        .is_ok_and(|real| real.starts_with(canonical_root))
}

fn normalize_pattern(pattern: &str) -> Option<String> {
    let pattern = pattern.trim();
    if pattern.is_empty() || pattern.starts_with('!') {
        return None;
    }
    let pattern = pattern.replace('\\', "/");
    let pattern = pattern
        .strip_prefix("./")
        .unwrap_or(pattern.as_str())
        .to_owned();
    if pattern.starts_with('/')
        || Path::new(&pattern).components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return None;
    }
    Some(pattern)
}

fn has_glob_meta(pattern: &str) -> bool {
    pattern
        .chars()
        .any(|character| matches!(character, '*' | '?' | '[' | '{'))
}

fn pattern_start(package_root: &Path, pattern: &str) -> PathBuf {
    let mut start = package_root.to_path_buf();
    for part in pattern.split('/') {
        if has_glob_meta(part) {
            break;
        }
        if !part.is_empty() {
            start.push(part);
        }
    }
    start
}

fn relative_posix(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root)
        .ok()
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
}

fn walk_files(fs: &dyn FileSystem, directory: &Path, files: &mut BTreeSet<PathBuf>) {
    let mut pending = vec![directory.to_path_buf()];
    let mut seen = FxHashSet::default();
    while let Some(current) = pending.pop() {
        if !seen.insert(current.clone()) {
            continue;
        }
        let Ok(entries) = fs.read_dir(&current) else {
            continue;
        };
        for path in entries {
            if fs.is_symlink(&path) {
                continue;
            }
            match fs.entry_kind(&path) {
                EntryKind::Dir => {
                    if path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| matches!(name, ".git" | "node_modules"))
                    {
                        continue;
                    }
                    pending.push(path);
                }
                EntryKind::File => {
                    files.insert(path);
                }
                EntryKind::Missing => {}
            }
        }
    }
}
