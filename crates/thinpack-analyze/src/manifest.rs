//! Package manifest fields that select runtime files outside the static module
//! graph: legacy `pkg.assets` globs and oclif command, hook, help, and plugin
//! declarations.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use glob::{MatchOptions, Pattern};
use rustc_hash::FxHashSet;
use serde_json::Value;
use thinpack_resolve::{EntryKind, FileSystem, is_declaration, is_javascript};

use crate::{StaticDir, TargetPlatform};

/// The manifest fields discovery understands for one installed package.
#[derive(Debug, Default)]
pub(crate) struct PackageManifest {
    pub(crate) pkg_assets: Vec<String>,
    pub(crate) dependencies: BTreeSet<String>,
    pub(crate) optional_dependencies: BTreeSet<String>,
    pub(crate) oclif: Option<OclifConfig>,
    pub(crate) binary: Option<NodePreGypBinary>,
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

/// The oclif configuration an installed package declares for its commands,
/// custom help class, hooks, and child plugins.
#[derive(Debug, Default)]
pub(crate) struct OclifConfig {
    pub(crate) commands: Option<String>,
    pub(crate) help_class: Option<String>,
    pub(crate) hooks: Vec<String>,
    pub(crate) plugins: Vec<String>,
}

/// Parses the runtime asset declarations of a package manifest. Other fields,
/// including malformed non-object values, are ignored.
pub(crate) fn parse(bytes: &[u8]) -> Option<PackageManifest> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let object = value.as_object()?;
    let pkg_assets = object
        .get("pkg")
        .and_then(Value::as_object)
        .and_then(|pkg| pkg.get("assets"))
        .map_or_default(asset_patterns);
    let dependencies = dependency_names(object);
    let optional_dependencies = dependency_names_of(object, "optionalDependencies");
    let oclif = object
        .get("oclif")
        .and_then(Value::as_object)
        .map(oclif_config);
    let binary = object
        .get("binary")
        .and_then(Value::as_object)
        .map(|binary| node_pre_gyp_binary(object, binary));
    Some(PackageManifest {
        pkg_assets,
        dependencies,
        optional_dependencies,
        oclif,
        binary,
    })
}

/// Whether the `os`, `cpu`, and `libc` fields in raw `package.json` bytes accept
/// `target`. Missing, malformed, or unconstrained manifests return `true`.
pub(crate) fn matches_target_bytes(bytes: &[u8], target: TargetPlatform) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
        return true;
    };
    let Some(object) = value.as_object() else {
        return true;
    };
    target.matches_constraints(
        &string_list(object, "os"),
        &string_list(object, "cpu"),
        &string_list(object, "libc"),
    )
}

fn string_list(object: &serde_json::Map<String, Value>, field: &str) -> Vec<String> {
    object
        .get(field)
        .and_then(Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
}

fn node_pre_gyp_binary(
    manifest: &serde_json::Map<String, Value>,
    binary: &serde_json::Map<String, Value>,
) -> NodePreGypBinary {
    let non_empty = |map: &serde_json::Map<String, Value>, key: &str| {
        map.get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let napi_versions = binary
        .get("napi_versions")
        .and_then(Value::as_array)
        .map_or_default(|items| {
            items
                .iter()
                .filter_map(|item| {
                    item.as_u64()
                        .and_then(|value| u32::try_from(value).ok())
                        .or_else(|| item.as_str().and_then(|value| value.parse().ok()))
                })
                .collect()
        });
    NodePreGypBinary {
        module_name: non_empty(binary, "module_name"),
        module_path: non_empty(binary, "module_path"),
        napi_versions,
        package_name: non_empty(manifest, "name"),
        version: non_empty(manifest, "version"),
    }
}

fn dependency_names_of(object: &serde_json::Map<String, Value>, field: &str) -> BTreeSet<String> {
    object
        .get(field)
        .and_then(Value::as_object)
        .map_or_default(|dependencies| dependencies.keys().cloned().collect())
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

/// The package name and optional version a native addon resolver reads from an
/// installed manifest.
pub(crate) fn package_identity(bytes: &[u8]) -> Option<(String, Option<String>)> {
    let value: Value = serde_json::from_slice(bytes).ok()?;
    let object = value.as_object()?;
    let name = object
        .get("name")?
        .as_str()
        .filter(|name| !name.is_empty())?;
    let version = object
        .get("version")
        .and_then(Value::as_str)
        .filter(|version| !version.is_empty())
        .map(str::to_owned);
    Some((name.to_owned(), version))
}

fn asset_patterns(value: &Value) -> Vec<String> {
    match value {
        Value::String(pattern) => vec![pattern.clone()],
        Value::Array(patterns) => patterns
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn dependency_names(object: &serde_json::Map<String, Value>) -> BTreeSet<String> {
    ["dependencies", "optionalDependencies", "peerDependencies"]
        .into_iter()
        .filter_map(|field| object.get(field).and_then(Value::as_object))
        .flat_map(serde_json::Map::keys)
        .cloned()
        .collect()
}

fn oclif_config(object: &serde_json::Map<String, Value>) -> OclifConfig {
    let commands = object.get("commands").and_then(|value| {
        value.as_str().map(str::to_owned).or_else(|| {
            value
                .as_object()
                .and_then(|commands| commands.get("target"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    });
    let help_class = object
        .get("helpClass")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let hooks = object
        .get("hooks")
        .and_then(Value::as_object)
        .map_or_default(|hooks| hooks.values().flat_map(hook_targets).collect());
    let plugins = object
        .get("plugins")
        .and_then(Value::as_array)
        .map_or_default(|plugins| {
            plugins
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        });
    OclifConfig {
        commands,
        help_class,
        hooks,
        plugins,
    }
}

fn hook_targets(value: &Value) -> Vec<String> {
    match value {
        Value::String(target) => vec![target.clone()],
        Value::Array(targets) => targets.iter().flat_map(hook_targets).collect(),
        Value::Object(target) => target
            .get("target")
            .and_then(Value::as_str)
            .map_or_else(Vec::new, |target| vec![target.to_owned()]),
        _ => Vec::new(),
    }
}

/// The plugin package names a declared oclif plugin pattern selects from the
/// package's declared dependency names.
pub(crate) fn matching_plugin_names(pattern: &str, dependencies: &BTreeSet<String>) -> Vec<String> {
    if !pattern
        .chars()
        .any(|character| matches!(character, '*' | '?' | '[' | '{'))
    {
        return vec![pattern.to_owned()];
    }
    let Ok(matcher) = Pattern::new(pattern) else {
        return Vec::new();
    };
    dependencies
        .iter()
        .filter(|dependency| matcher.matches(dependency))
        .cloned()
        .collect()
}

/// Every file matched by the package's legacy `pkg.assets` patterns, resolved
/// relative to the package root.
pub(crate) fn pkg_asset_files(
    fs: &dyn FileSystem,
    package_root: &Path,
    patterns: &[String],
) -> Vec<PathBuf> {
    let options = MatchOptions {
        case_sensitive: true,
        require_literal_separator: true,
        require_literal_leading_dot: false,
    };
    let mut files = BTreeSet::new();
    for raw in patterns {
        let Some(pattern) = normalize_pattern(raw) else {
            continue;
        };
        if pattern.split('/').any(|part| part == "node_modules") {
            continue;
        }
        if !has_glob_meta(&pattern) {
            let candidate = package_root.join(&pattern);
            if fs.is_file(&candidate) {
                files.insert(candidate);
            } else if fs.is_dir(&candidate) && !fs.is_symlink(&candidate) {
                let mut directory_files = Vec::new();
                walk_files(fs, &candidate, &mut directory_files);
                files.extend(directory_files);
            }
            continue;
        }
        let Ok(matcher) = Pattern::new(&pattern) else {
            continue;
        };
        let start = pattern_start(package_root, &pattern);
        if !fs.is_dir(&start) || fs.is_symlink(&start) {
            continue;
        }
        let mut walked = Vec::new();
        walk_files(fs, &start, &mut walked);
        for file in walked {
            if let Some(relative) = relative_posix(package_root, &file)
                && matcher.matches_with(&relative, options)
            {
                files.insert(file);
            }
        }
    }
    files.into_iter().collect()
}

/// Command modules loaded by oclif's pattern strategy. Declarations and test
/// or spec files are excluded like oclif's own discovery globs.
pub(crate) fn oclif_command_files(fs: &dyn FileSystem, target: &Path) -> Vec<PathBuf> {
    let mut files = BTreeSet::new();
    if fs.is_file(target) {
        if is_oclif_command(target) {
            files.insert(target.to_path_buf());
        }
        return files.into_iter().collect();
    }
    if !fs.is_dir(target) || fs.is_symlink(target) {
        return Vec::new();
    }
    let mut walked = Vec::new();
    walk_files(fs, target, &mut walked);
    files.extend(walked.into_iter().filter(|path| is_oclif_command(path)));
    files.into_iter().collect()
}

fn is_oclif_command(path: &Path) -> bool {
    if !is_javascript(path) || is_declaration(path) {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let suffix = stem.rsplit('.').next().unwrap_or(stem);
    !matches!(suffix, "test" | "spec")
}

/// Every shipped runtime file of a dependency package: JavaScript modules and
/// data, without tests, docs, declarations, or source maps.
pub(crate) fn runtime_package_files(fs: &dyn FileSystem, root: &Path) -> Vec<PathBuf> {
    let filter = StaticDir::runtime_package();
    let mut files = Vec::new();
    walk_files_filtered(
        fs,
        root,
        |path, is_dir| filter.accepts_runtime_entry(root, path, is_dir),
        &mut files,
    );
    files.sort();
    files.dedup();
    files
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
        if part
            .chars()
            .any(|character| matches!(character, '*' | '?' | '[' | '{'))
        {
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

fn walk_files(fs: &dyn FileSystem, directory: &Path, files: &mut Vec<PathBuf>) {
    walk_files_filtered(fs, directory, |_, _| true, files);
}

fn walk_files_filtered(
    fs: &dyn FileSystem,
    directory: &Path,
    mut accept: impl FnMut(&Path, bool) -> bool,
    files: &mut Vec<PathBuf>,
) {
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
            let is_dir = match fs.entry_kind(&path) {
                EntryKind::Dir => true,
                EntryKind::File => false,
                EntryKind::Missing => continue,
            };
            if !accept(&path, is_dir) {
                continue;
            }
            if is_dir {
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| matches!(name, ".git" | "node_modules"))
                {
                    continue;
                }
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
}
