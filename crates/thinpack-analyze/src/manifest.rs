//! Package manifest fields and Babel config files that select runtime files
//! outside the static module graph: legacy `pkg.assets` globs, oclif command /
//! hook / help / plugin declarations, `node-pre-gyp` binaries, platform
//! constraints, and Babel preset/plugin configs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobSetBuilder};
use rustc_hash::FxHashSet;
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use thinpack_resolve::{EntryKind, FileSystem, HostFs, Resolver, is_declaration, is_javascript};

use crate::{StaticDir, TargetPlatform, pkg_util};

/// The manifest fields discovery understands for one installed package.
#[derive(Debug, Default)]
pub(crate) struct PackageManifest {
    pub(crate) name: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) os: Vec<String>,
    pub(crate) cpu: Vec<String>,
    pub(crate) libc: Vec<String>,
    pub(crate) pkg_assets: Vec<String>,
    pub(crate) dependencies: BTreeSet<String>,
    pub(crate) optional_dependencies: BTreeSet<String>,
    pub(crate) oclif: Option<OclifConfig>,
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

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawPackageManifest {
    #[serde(deserialize_with = "lossy_non_empty_string")]
    name: Option<String>,
    #[serde(deserialize_with = "lossy_non_empty_string")]
    version: Option<String>,
    #[serde(deserialize_with = "lossy_string_list")]
    os: Vec<String>,
    #[serde(deserialize_with = "lossy_string_list")]
    cpu: Vec<String>,
    #[serde(deserialize_with = "lossy_string_list")]
    libc: Vec<String>,
    #[serde(deserialize_with = "lossy_map_option")]
    pkg: Option<RawPkgConfig>,
    #[serde(deserialize_with = "lossy_key_set")]
    dependencies: BTreeSet<String>,
    #[serde(rename = "optionalDependencies", deserialize_with = "lossy_key_set")]
    optional_dependencies: BTreeSet<String>,
    #[serde(rename = "peerDependencies", deserialize_with = "lossy_key_set")]
    peer_dependencies: BTreeSet<String>,
    #[serde(deserialize_with = "lossy_map_option")]
    oclif: Option<RawOclifConfig>,
    #[serde(deserialize_with = "lossy_map_option")]
    binary: Option<RawBinaryConfig>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawPkgConfig {
    #[serde(deserialize_with = "lossy_string_or_list")]
    assets: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawOclifConfig {
    #[serde(deserialize_with = "lossy_string_or_target")]
    commands: Option<String>,
    #[serde(rename = "helpClass", deserialize_with = "lossy_string")]
    help_class: Option<String>,
    #[serde(deserialize_with = "lossy_hooks")]
    hooks: Vec<String>,
    #[serde(deserialize_with = "lossy_string_list")]
    plugins: Vec<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RawBinaryConfig {
    #[serde(deserialize_with = "lossy_non_empty_string")]
    module_name: Option<String>,
    #[serde(deserialize_with = "lossy_non_empty_string")]
    module_path: Option<String>,
    #[serde(deserialize_with = "lossy_u32_list")]
    napi_versions: Vec<u32>,
}

/// Parses the runtime asset, dependency, platform, and binary declarations of a
/// package manifest directly into typed fields without constructing a generic
/// JSON DOM. Malformed field values are ignored.
pub(crate) fn parse(bytes: &[u8]) -> Option<PackageManifest> {
    let raw: RawPackageManifest = serde_json::from_slice(bytes).ok()?;
    let mut dependencies = raw.dependencies;
    dependencies.extend(raw.optional_dependencies.iter().cloned());
    dependencies.extend(raw.peer_dependencies);
    let binary = raw.binary.map(|binary| NodePreGypBinary {
        module_name: binary.module_name,
        module_path: binary.module_path,
        napi_versions: binary.napi_versions,
        package_name: raw.name.clone(),
        version: raw.version.clone(),
    });
    let oclif = raw.oclif.map(|oclif| OclifConfig {
        commands: oclif.commands,
        help_class: oclif.help_class,
        hooks: oclif.hooks,
        plugins: oclif.plugins,
    });
    Some(PackageManifest {
        name: raw.name,
        version: raw.version,
        os: raw.os,
        cpu: raw.cpu,
        libc: raw.libc,
        pkg_assets: raw.pkg.map_or_default(|pkg| pkg.assets),
        dependencies,
        optional_dependencies: raw.optional_dependencies,
        oclif,
        binary,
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

/// The plugin package names a declared oclif plugin pattern selects from the
/// package's declared dependency names.
pub(crate) fn matching_plugin_names(pattern: &str, dependencies: &BTreeSet<String>) -> Vec<String> {
    if !has_glob_meta(pattern) {
        return vec![pattern.to_owned()];
    }
    let Ok(glob) = GlobBuilder::new(pattern).literal_separator(false).build() else {
        return Vec::new();
    };
    let matcher = glob.compile_matcher();
    dependencies
        .iter()
        .filter(|dependency| matcher.is_match(dependency.as_str()))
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
            if fs.is_file(&candidate) {
                files.insert(candidate);
            } else if fs.is_dir(&candidate) && !fs.is_symlink(&candidate) {
                let mut directory_files = Vec::new();
                walk_files(fs, &candidate, &mut directory_files);
                files.extend(directory_files);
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
        if !fs.is_dir(&start) || fs.is_symlink(&start) {
            continue;
        }
        let mut builder = GlobSetBuilder::new();
        for glob in globs {
            builder.add(glob);
        }
        let Ok(matcher) = builder.build() else {
            continue;
        };
        let mut walked = Vec::new();
        walk_files(fs, &start, &mut walked);
        for file in walked {
            if let Some(relative) = relative_posix(package_root, &file)
                && matcher.is_match(&relative)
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

/// Discover preset and plugin packages named in a Babel JSON config.
///
/// Babel resolves those package names relative to the config directory, so a
/// standalone pack has to carry them even though no JavaScript module imports
/// them statically.
#[must_use]
pub fn discover_babel_config_packages(root: &Path) -> Vec<PathBuf> {
    let fs = HostFs;
    let resolver = Resolver::new(&fs);
    discover_babel_config_packages_with(root, &fs, &resolver)
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BabelConfig {
    #[serde(deserialize_with = "lossy_babel_entries")]
    presets: Vec<String>,
    #[serde(deserialize_with = "lossy_babel_entries")]
    plugins: Vec<String>,
}

fn discover_babel_config_packages_with(
    root: &Path,
    fs: &dyn FileSystem,
    resolver: &Resolver<'_>,
) -> Vec<PathBuf> {
    let config_path = [".babelrc", ".babelrc.json", "babel.config.json"]
        .into_iter()
        .map(|name| root.join(name))
        .find(|path| fs.is_file(path));
    let Some(config_path) = config_path else {
        return Vec::new();
    };
    let Ok(bytes) = fs.read(&config_path) else {
        return Vec::new();
    };
    let Ok(config) = serde_json::from_slice::<BabelConfig>(&bytes) else {
        return Vec::new();
    };
    let mut packages = Vec::new();
    for (entries, kind) in [(&config.presets, "preset"), (&config.plugins, "plugin")] {
        for name in entries {
            if name.starts_with('.') || name.starts_with('/') {
                continue;
            }
            let specifier = standardize_babel_package(kind, name);
            let Ok(entry_path) = resolver.resolve_path(&specifier, &config_path) else {
                continue;
            };
            let package_name = thinpack_resolve::package_name(&specifier);
            let package_path = Path::new(package_name);
            let Some(directory) = pkg_util::find_ancestor_dir(
                &entry_path,
                |ancestor| {
                    ancestor.ends_with(package_path) && fs.is_file(&ancestor.join("package.json"))
                },
                |_| false,
            ) else {
                continue;
            };
            if !packages.contains(&directory) {
                packages.push(directory);
            }
        }
    }
    packages
}

fn standardize_babel_package(kind: &str, name: &str) -> String {
    let name = name.strip_prefix("module:").unwrap_or(name);
    if let Some(rest) = name.strip_prefix("@babel/") {
        if rest.starts_with(&format!("{kind}-")) {
            return name.to_owned();
        }
        return format!("@babel/{kind}-{rest}");
    }
    if name.starts_with('@') {
        let Some((scope, package)) = name.split_once('/') else {
            return format!("{name}/babel-{kind}");
        };
        let marker = format!("babel-{kind}");
        if package.starts_with(&format!("{kind}-")) || package.contains(&marker) {
            return name.to_owned();
        }
        return format!("{scope}/babel-{kind}-{package}");
    }
    let prefix = format!("babel-{kind}-");
    if name.starts_with(&prefix) {
        name.to_owned()
    } else {
        format!("{prefix}{name}")
    }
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

// --- Tolerant streaming deserializers for untrusted package.json / Babel JSON ---

macro_rules! ignore_other_json_values {
    ($default:expr) => {
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok($default)
        }
        fn visit_some<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_any(self)
        }
    };
}

fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
    while seq.next_element::<IgnoredAny>()?.is_some() {}
    Ok(())
}

fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
    while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
    Ok(())
}

fn lossy_string<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    struct StringVisitor;
    impl<'de> Visitor<'de> for StringVisitor {
        type Value = Option<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(None);
        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
            Ok(Some(value.to_owned()))
        }
        fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
            Ok(Some(value))
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(None)
        }
    }
    deserializer.deserialize_any(StringVisitor)
}

fn lossy_non_empty_string<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(lossy_string(deserializer)?.filter(|value| !value.is_empty()))
}

struct LossyStringItem(Option<String>);

impl<'de> Deserialize<'de> for LossyStringItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        lossy_string(deserializer).map(Self)
    }
}

fn lossy_string_list<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    struct ListVisitor;
    impl<'de> Visitor<'de> for ListVisitor {
        type Value = Vec<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(Vec::new());
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut items = Vec::new();
            while let Some(LossyStringItem(item)) = seq.next_element()? {
                if let Some(item) = item {
                    items.push(item);
                }
            }
            Ok(items)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(Vec::new())
        }
    }
    deserializer.deserialize_any(ListVisitor)
}

fn lossy_string_or_list<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    struct StringOrListVisitor;
    impl<'de> Visitor<'de> for StringOrListVisitor {
        type Value = Vec<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(Vec::new());
        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
            Ok(vec![value.to_owned()])
        }
        fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
            Ok(vec![value])
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut items = Vec::new();
            while let Some(LossyStringItem(item)) = seq.next_element()? {
                if let Some(item) = item {
                    items.push(item);
                }
            }
            Ok(items)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(Vec::new())
        }
    }
    deserializer.deserialize_any(StringOrListVisitor)
}

fn lossy_key_set<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeSet<String>, D::Error> {
    struct KeySetVisitor;
    impl<'de> Visitor<'de> for KeySetVisitor {
        type Value = BTreeSet<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(BTreeSet::new());
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(BTreeSet::new())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(BTreeSet::new())
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut keys = BTreeSet::new();
            while let Some((key, _)) = map.next_entry::<String, IgnoredAny>()? {
                keys.insert(key);
            }
            Ok(keys)
        }
    }
    deserializer.deserialize_any(KeySetVisitor)
}

fn lossy_map_option<'de, T, D>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    struct MapOptionVisitor<T>(std::marker::PhantomData<T>);
    impl<'de, T: Deserialize<'de>> Visitor<'de> for MapOptionVisitor<T> {
        type Value = Option<T>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(None);
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            T::deserialize(de::value::MapAccessDeserializer::new(map)).map(Some)
        }
    }
    deserializer.deserialize_any(MapOptionVisitor(std::marker::PhantomData))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TargetObject {
    #[serde(deserialize_with = "lossy_string")]
    target: Option<String>,
}

fn lossy_string_or_target<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    struct TargetVisitor;
    impl<'de> Visitor<'de> for TargetVisitor {
        type Value = Option<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(None);
        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
            Ok(Some(value.to_owned()))
        }
        fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
            Ok(Some(value))
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(None)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            TargetObject::deserialize(de::value::MapAccessDeserializer::new(map))
                .map(|obj| obj.target)
        }
    }
    deserializer.deserialize_any(TargetVisitor)
}

struct HookTargets(Vec<String>);

impl<'de> Deserialize<'de> for HookTargets {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HookVisitor;
        impl<'de> Visitor<'de> for HookVisitor {
            type Value = Vec<String>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }
            ignore_other_json_values!(Vec::new());
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(vec![value.to_owned()])
            }
            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(vec![value])
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut targets = Vec::new();
                while let Some(HookTargets(mut nested)) = seq.next_element()? {
                    targets.append(&mut nested);
                }
                Ok(targets)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                let obj = TargetObject::deserialize(de::value::MapAccessDeserializer::new(map))?;
                Ok(obj.target.into_iter().collect())
            }
        }
        deserializer.deserialize_any(HookVisitor).map(Self)
    }
}

fn lossy_hooks<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    struct HooksMapVisitor;
    impl<'de> Visitor<'de> for HooksMapVisitor {
        type Value = Vec<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(Vec::new());
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            drain_seq(seq)?;
            Ok(Vec::new())
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut hooks = Vec::new();
            while let Some((_, HookTargets(mut targets))) =
                map.next_entry::<IgnoredAny, HookTargets>()?
            {
                hooks.append(&mut targets);
            }
            Ok(hooks)
        }
    }
    deserializer.deserialize_any(HooksMapVisitor)
}

struct LossyU32Item(Option<u32>);

impl<'de> Deserialize<'de> for LossyU32Item {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct U32Visitor;
        impl<'de> Visitor<'de> for U32Visitor {
            type Value = Option<u32>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }
            fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(u32::try_from(value).ok())
            }
            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(u32::try_from(value).ok())
            }
            fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_none<E>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(value.parse().ok())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(None)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(None)
            }
        }
        deserializer.deserialize_any(U32Visitor).map(Self)
    }
}

fn lossy_u32_list<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u32>, D::Error> {
    struct U32ListVisitor;
    impl<'de> Visitor<'de> for U32ListVisitor {
        type Value = Vec<u32>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(Vec::new());
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut items = Vec::new();
            while let Some(LossyU32Item(item)) = seq.next_element()? {
                if let Some(item) = item {
                    items.push(item);
                }
            }
            Ok(items)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(Vec::new())
        }
    }
    deserializer.deserialize_any(U32ListVisitor)
}

struct BabelEntry(Option<String>);

impl<'de> Deserialize<'de> for BabelEntry {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct EntryVisitor;
        impl<'de> Visitor<'de> for EntryVisitor {
            type Value = Option<String>;
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("any JSON value")
            }
            ignore_other_json_values!(None);
            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(Some(value.to_owned()))
            }
            fn visit_string<E>(self, value: String) -> Result<Self::Value, E> {
                Ok(Some(value))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let first = seq
                    .next_element::<LossyStringItem>()?
                    .and_then(|item| item.0);
                drain_seq(seq)?;
                Ok(first)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(None)
            }
        }
        deserializer.deserialize_any(EntryVisitor).map(Self)
    }
}

fn lossy_babel_entries<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    struct EntriesVisitor;
    impl<'de> Visitor<'de> for EntriesVisitor {
        type Value = Vec<String>;
        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("any JSON value")
        }
        ignore_other_json_values!(Vec::new());
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(Vec::new())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut entries = Vec::new();
            while let Some(BabelEntry(entry)) = seq.next_element()? {
                if let Some(entry) = entry {
                    entries.push(entry);
                }
            }
            Ok(entries)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            drain_map(map)?;
            Ok(Vec::new())
        }
    }
    deserializer.deserialize_any(EntriesVisitor)
}
