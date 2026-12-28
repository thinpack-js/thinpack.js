//! Target selection for `node-gyp-build` and `require-addon` native addons.
//!
//! A package can ship `build/Release`, `build/Debug`, and
//! `prebuilds/<platform>-<arch>[/+<arch>...]/<tags>.node`. Packing selects the
//! addon the packed executable can load for the requested target, matching
//! `node-gyp-build`'s tuple and tag precedence instead of carrying every
//! platform binary.

use std::fs::File;
use std::path::{Path, PathBuf};

use object::{Architecture, BinaryFormat, Object as _, ReadCache, ReadRef};
use thinpack_resolve::FileSystem;

use super::manifest::NodePreGypBinary;
use crate::TargetPlatform;

// Keep in sync with process.versions in crates/node/process/src/process.js.
const NODE_VERSION: &str = "26.13.1";
const NODE_MODULES_ABI: &str = "147";
const NODE_UV_MAJOR: &str = "1";

/// `node-gyp-build`'s tuple selection: matching platform and architecture,
/// preferring fewer architectures and breaking ties lexicographically.
pub(crate) fn select_prebuild_directory(
    entries: &[PathBuf],
    target: TargetPlatform,
) -> Option<PathBuf> {
    entries
        .iter()
        .filter_map(|entry| {
            let name = entry.file_name()?.to_str()?;
            let (platform, architectures) = name.split_once('-')?;
            if platform != target.os || architectures.contains('-') {
                return None;
            }
            let architectures: Vec<&str> = architectures.split('+').collect();
            if architectures.is_empty()
                || architectures.iter().any(|entry| entry.is_empty())
                || !architectures.contains(&target.arch)
            {
                return None;
            }
            Some((architectures.len(), name, entry))
        })
        .min_by(|(left_count, left_name, _), (right_count, right_name, _)| {
            left_count
                .cmp(right_count)
                .then_with(|| left_name.cmp(right_name))
        })
        .map(|(_, _, path)| path.clone())
}

#[derive(Debug)]
struct Tags<'a> {
    path: &'a Path,
    runtime: Option<&'a str>,
    abi: Option<&'a str>,
    napi: bool,
    uv: Option<&'a str>,
    armv: Option<&'a str>,
    libc: Option<&'a str>,
    specificity: u8,
}

impl<'a> Tags<'a> {
    fn parse(path: &'a Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?;
        let mut parts = name.split('.');
        if parts.next_back()? != "node" {
            return None;
        }
        let mut tags = Self {
            path,
            runtime: None,
            abi: None,
            napi: false,
            uv: None,
            armv: None,
            libc: None,
            specificity: 0,
        };
        for tag in parts {
            if matches!(tag, "node" | "electron" | "node-webkit") {
                tags.runtime = Some(tag);
            } else if tag == "napi" {
                tags.napi = true;
            } else if let Some(abi) = tag.strip_prefix("abi") {
                tags.abi = Some(abi);
            } else if let Some(uv) = tag.strip_prefix("uv") {
                tags.uv = Some(uv);
            } else if let Some(armv) = tag.strip_prefix("armv") {
                tags.armv = Some(armv);
            } else if matches!(tag, "glibc" | "musl") {
                tags.libc = Some(tag);
            } else {
                continue;
            }
            tags.specificity += 1;
        }
        Some(tags)
    }

    fn matches(&self, target: TargetPlatform) -> bool {
        if self.runtime.is_some_and(|runtime| runtime != "node") {
            return false;
        }
        if self
            .abi
            .is_some_and(|abi| abi != NODE_MODULES_ABI && !self.napi)
        {
            return false;
        }
        if self.uv.is_some_and(|uv| uv != NODE_UV_MAJOR) {
            return false;
        }
        let expected_armv = (target.arch == "arm64").then_some("8");
        if self.armv.is_some_and(|armv| Some(armv) != expected_armv) {
            return false;
        }
        if self.libc.is_some_and(|libc| Some(libc) != target.libc) {
            return false;
        }
        true
    }
}

/// Select the single `.node` winner inside a matching prebuild tuple.
pub(crate) fn select_prebuild_file(files: &[PathBuf], target: TargetPlatform) -> Option<PathBuf> {
    files
        .iter()
        .filter_map(|path| Tags::parse(path))
        .filter(|tags| tags.matches(target))
        .min_by(|left, right| {
            let left_runtime = left.runtime.is_some();
            let right_runtime = right.runtime.is_some();
            left_runtime
                .cmp(&right_runtime)
                .reverse()
                .then_with(|| right.abi.is_some().cmp(&left.abi.is_some()))
                .then_with(|| right.specificity.cmp(&left.specificity))
                .then_with(|| left.path.cmp(right.path))
        })
        .map(|tags| tags.path.to_path_buf())
}

/// Select the `.node` addon `require-addon`/`bare-addon-resolve` loads for a
/// package. The resolver checks `<package root>/prebuilds/<platform>-<arch>`
/// for `<name>@<version>.node` before `<name>.node`, sanitizing a scoped package
/// name by replacing `/` with `__` and dropping the leading `@`.
pub(crate) fn select_require_addon_prebuild(
    root: &Path,
    package: &str,
    version: Option<&str>,
    target: TargetPlatform,
    fs: &dyn FileSystem,
) -> Option<PathBuf> {
    if package.is_empty() || package.contains(['\\', '%']) {
        return None;
    }
    let sanitized = package
        .strip_prefix('@')
        .unwrap_or(package)
        .replace('/', "__");
    if sanitized.is_empty() || sanitized == "." || sanitized == ".." {
        return None;
    }
    let directory = root
        .join("prebuilds")
        .join(format!("{}-{}", target.os, target.arch));
    if !fs.is_dir(&directory) {
        return None;
    }
    let versioned = version
        .filter(|version| {
            !version.is_empty()
                && !version.contains(['/', '\\'])
                && *version != "."
                && *version != ".."
        })
        .map(|version| format!("{sanitized}@{version}.node"));
    versioned
        .into_iter()
        .chain([format!("{sanitized}.node")])
        .map(|name| directory.join(name))
        .find(|path| path.parent() == Some(directory.as_path()) && fs.is_file(path))
}

/// Select the first compatible `.node` in `build/Release` or `build/Debug`.
pub(crate) fn select_build_addon(
    entries: &[PathBuf],
    target: TargetPlatform,
    fs: &dyn FileSystem,
    is_host_fs: bool,
) -> Option<PathBuf> {
    let mut files: Vec<PathBuf> = entries
        .iter()
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "node")
        })
        .cloned()
        .collect();
    files.sort();
    files
        .into_iter()
        .find(|path| addon_matches_target(path, target, fs, is_host_fs))
}

/// Select the first existing addon from the `bindings` loader's search list
/// for a package root and binding file name.
pub(crate) fn select_bindings_addon(
    root: &Path,
    binding: &str,
    target: TargetPlatform,
    fs: &dyn FileSystem,
    is_host_fs: bool,
) -> Option<PathBuf> {
    let binding = binding_filename(binding)?;
    let node_pre_gyp = format!("node-v{NODE_MODULES_ABI}-{}-{}", target.os, target.arch);
    let candidates = [
        root.join("build").join(&binding),
        root.join("build/Debug").join(&binding),
        root.join("build/Release").join(&binding),
        root.join("out/Debug").join(&binding),
        root.join("Debug").join(&binding),
        root.join("out/Release").join(&binding),
        root.join("Release").join(&binding),
        root.join("build/default").join(&binding),
        root.join("compiled")
            .join(NODE_VERSION)
            .join(target.os)
            .join(target.arch)
            .join(&binding),
        root.join("addon-build/release/install-root").join(&binding),
        root.join("addon-build/debug/install-root").join(&binding),
        root.join("addon-build/default/install-root").join(&binding),
        root.join("lib/binding").join(node_pre_gyp).join(&binding),
    ];
    candidates
        .into_iter()
        .find(|path| fs.is_file(path) && addon_matches_target(path, target, fs, is_host_fs))
}

/// Select a `node-pre-gyp` (`@mapbox/node-pre-gyp`) addon for a package from
/// its `"binary"` manifest field (`module_path` template expansion) or by
/// scanning `lib/binding/` (and the static prefix of `module_path`) for a
/// target-matching directory.
pub(crate) fn select_node_pre_gyp_addon(
    root: &Path,
    binary: Option<&NodePreGypBinary>,
    target: TargetPlatform,
    fs: &dyn FileSystem,
    is_host_fs: bool,
) -> Option<PathBuf> {
    let module_name = binary
        .and_then(|spec| spec.module_name.as_deref())
        .and_then(binding_filename);
    let mut scan_roots = Vec::new();
    if let Some(spec) = binary
        && let Some(template) = spec.module_path.as_deref()
    {
        for relative in expand_node_pre_gyp_paths(template, spec, target) {
            let dir = normalize_under_root(root, &relative)?;
            if let Some(path) =
                pick_addon_in_dir(&dir, module_name.as_deref(), target, fs, is_host_fs)
            {
                return Some(path);
            }
        }
        if let Some(prefix) = static_template_prefix(template)
            && let Some(dir) = normalize_under_root(root, &prefix)
            && dir != root
            && dir.file_name().is_none_or(|name| name != "node_modules")
        {
            scan_roots.push(dir);
        }
    }
    let default_binding = root.join("lib/binding");
    if !scan_roots.contains(&default_binding) {
        scan_roots.push(default_binding);
    }
    for scan_root in scan_roots {
        if let Some(path) =
            scan_node_pre_gyp_dir(&scan_root, module_name.as_deref(), target, fs, is_host_fs)
        {
            return Some(path);
        }
    }
    None
}

fn binding_filename(name: &str) -> Option<String> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) || matches!(name, "." | "..") {
        return None;
    }
    Some(
        if Path::new(name)
            .extension()
            .is_some_and(|extension| extension == "node")
        {
            name.to_owned()
        } else {
            format!("{name}.node")
        },
    )
}

fn normalize_under_root(root: &Path, relative: &str) -> Option<PathBuf> {
    let normalized = relative.replace('\\', "/");
    let trimmed = normalized.strip_prefix("./").unwrap_or(&normalized);
    if trimmed.starts_with('/') {
        return None;
    }
    let candidate = thinpack_resolve::normalize(&root.join(trimmed));
    candidate.starts_with(root).then_some(candidate)
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "node-pre-gyp module_path template placeholders"
)]
fn expand_node_pre_gyp_paths(
    template: &str,
    spec: &NodePreGypBinary,
    target: TargetPlatform,
) -> Vec<String> {
    let abi = format!("node-v{NODE_MODULES_ABI}");
    let libc = target.libc.unwrap_or("unknown");
    let mut expanded = template
        .replace("{platform}", target.os)
        .replace("{arch}", target.arch)
        .replace("{libc}", libc)
        .replace("{node_abi}", &abi);
    if let Some(module_name) = spec.module_name.as_deref() {
        expanded = expanded.replace("{module_name}", module_name);
    }
    if let Some(package_name) = spec.package_name.as_deref() {
        expanded = expanded.replace("{package_name}", package_name);
    }
    if let Some(version) = spec.version.as_deref() {
        expanded = expanded.replace("{version}", version);
    }

    let mut paths = vec![expanded];
    if paths[0].contains("{configuration}") {
        paths = paths
            .into_iter()
            .flat_map(|path| {
                ["Release", "Debug"]
                    .into_iter()
                    .map(move |config| path.replace("{configuration}", config))
            })
            .collect();
    }
    if paths
        .iter()
        .any(|path| path.contains("{napi_build_version}"))
    {
        if spec.napi_versions.is_empty() {
            return Vec::new();
        }
        let mut versions = spec.napi_versions.clone();
        versions.sort_unstable_by(|left, right| right.cmp(left));
        versions.dedup();
        paths = paths
            .into_iter()
            .flat_map(|path| {
                let versions = versions.clone();
                versions
                    .into_iter()
                    .map(move |version| path.replace("{napi_build_version}", &version.to_string()))
            })
            .collect();
    }
    paths.retain(|path| !path.contains('{'));
    paths
}

fn static_template_prefix(template: &str) -> Option<String> {
    let brace = template.find('{')?;
    let before = &template[..brace];
    let slash = before.rfind(['/', '\\'])?;
    let prefix = before[..slash].trim();
    (!prefix.is_empty() && prefix != ".").then(|| prefix.to_owned())
}

fn pick_addon_in_dir(
    dir: &Path,
    module_name: Option<&str>,
    target: TargetPlatform,
    fs: &dyn FileSystem,
    is_host_fs: bool,
) -> Option<PathBuf> {
    if !fs.is_dir(dir) {
        return None;
    }
    if let Some(name) = module_name {
        let candidate = dir.join(name);
        if fs.is_file(&candidate) && addon_matches_target(&candidate, target, fs, is_host_fs) {
            return Some(candidate);
        }
    }
    let entries = fs.read_dir(dir).ok()?;
    select_build_addon(&entries, target, fs, is_host_fs)
}

fn scan_node_pre_gyp_dir(
    binding_root: &Path,
    module_name: Option<&str>,
    target: TargetPlatform,
    fs: &dyn FileSystem,
    is_host_fs: bool,
) -> Option<PathBuf> {
    let entries = fs.read_dir(binding_root).ok()?;
    let mut candidates = Vec::new();
    for entry in entries {
        if !fs.is_dir(&entry) {
            continue;
        }
        let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Some(config_rank) = match name {
            "Release" => Some(0u8),
            "Debug" => Some(1u8),
            _ => None,
        } {
            if let Ok(children) = fs.read_dir(&entry) {
                for child in children {
                    if !fs.is_dir(&child) {
                        continue;
                    }
                    let Some(child_name) = child.file_name().and_then(|name| name.to_str()) else {
                        continue;
                    };
                    if let Some((libc_rank, napi_ver)) = node_pre_gyp_dir_rank(child_name, target) {
                        candidates.push((config_rank, libc_rank, napi_ver, child));
                    }
                }
            }
            continue;
        }
        if let Some((libc_rank, napi_ver)) = node_pre_gyp_dir_rank(name, target) {
            candidates.push((0u8, libc_rank, napi_ver, entry));
        }
    }
    candidates.sort_by(
        |(l_cfg, l_libc, l_napi, l_path), (r_cfg, r_libc, r_napi, r_path)| {
            l_cfg
                .cmp(r_cfg)
                .then_with(|| l_libc.cmp(r_libc))
                .then_with(|| r_napi.cmp(l_napi))
                .then_with(|| l_path.cmp(r_path))
        },
    );
    candidates
        .into_iter()
        .find_map(|(_, _, _, dir)| pick_addon_in_dir(&dir, module_name, target, fs, is_host_fs))
}

fn node_pre_gyp_dir_rank(name: &str, target: TargetPlatform) -> Option<(u8, u32)> {
    let tokens: Vec<&str> = name.split('-').collect();
    if !tokens.contains(&target.os) || !tokens.contains(&target.arch) {
        return None;
    }
    let has_glibc = tokens.contains(&"glibc");
    let has_musl = tokens.contains(&"musl");
    let has_unknown = tokens.contains(&"unknown");
    let libc_rank = if has_glibc || has_musl {
        let dir_libc = if has_musl { "musl" } else { "glibc" };
        if target.libc != Some(dir_libc) {
            return None;
        }
        0
    } else if has_unknown {
        if target.libc.is_some() {
            return None;
        }
        2
    } else {
        1
    };
    let mut napi_ver = 0;
    for pair in tokens.windows(2) {
        if pair[0] == "node"
            && let Some(abi) = pair[1].strip_prefix('v')
            && abi.bytes().all(|byte| byte.is_ascii_digit())
            && abi != NODE_MODULES_ABI
        {
            return None;
        }
        if pair[0] == "napi"
            && let Some(ver) = pair[1].strip_prefix('v')
            && let Ok(parsed) = ver.parse::<u32>()
        {
            napi_ver = parsed;
        }
    }
    Some((libc_rank, napi_ver))
}

fn addon_matches_target(
    path: &Path,
    target: TargetPlatform,
    fs: &dyn FileSystem,
    is_host_fs: bool,
) -> bool {
    if is_host_fs {
        let Ok(file) = File::open(path) else {
            return false;
        };
        if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return false;
        }
        let cached = ReadCache::new(file);
        let Ok(file) = object::File::parse(&cached) else {
            // A file the object parser does not understand is left to the
            // addon diagnostics rather than silently dropping a possible addon.
            return true;
        };
        return object_matches_target(&file, target);
    }
    let Ok(bytes) = fs.read(path) else {
        return false;
    };
    let Ok(file) = object::File::parse(bytes.as_slice()) else {
        return true;
    };
    object_matches_target(&file, target)
}

fn object_matches_target<'a, R: ReadRef<'a>>(
    file: &object::File<'a, R>,
    target: TargetPlatform,
) -> bool {
    expected_format(target).is_some_and(|format| file.format() == format)
        && file.architecture() == expected_arch(target)
}

fn expected_format(target: TargetPlatform) -> Option<BinaryFormat> {
    match target.os {
        "linux" | "android" => Some(BinaryFormat::Elf),
        "darwin" | "ios" => Some(BinaryFormat::MachO),
        "win32" => Some(BinaryFormat::Pe),
        _ => None,
    }
}

fn expected_arch(target: TargetPlatform) -> Architecture {
    match target.arch {
        "x64" | "x86_64" => Architecture::X86_64,
        "ia32" | "x86" => Architecture::I386,
        "arm64" | "aarch64" => Architecture::Aarch64,
        "arm" => Architecture::Arm,
        _ => Architecture::Unknown,
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::super::manifest::NodePreGypBinary;
    use crate::TargetPlatform;

    use super::{
        select_bindings_addon, select_node_pre_gyp_addon, select_prebuild_directory,
        select_prebuild_file, select_require_addon_prebuild,
    };

    const LINUX_X64_GNU: TargetPlatform = TargetPlatform::new("linux", "x64", Some("glibc"));
    const LINUX_ARM64_MUSL: TargetPlatform = TargetPlatform::new("linux", "arm64", Some("musl"));

    #[test]
    fn selects_the_matching_tuple_and_prefers_single_architecture() {
        let entries = vec![
            PathBuf::from("/pkg/prebuilds/linux-x64+arm64"),
            PathBuf::from("/pkg/prebuilds/linux-x64"),
            PathBuf::from("/pkg/prebuilds/win32-x64"),
        ];
        assert_eq!(
            select_prebuild_directory(&entries, LINUX_X64_GNU),
            Some(PathBuf::from("/pkg/prebuilds/linux-x64"))
        );
        assert_eq!(
            select_prebuild_directory(&entries[..1], LINUX_X64_GNU),
            Some(PathBuf::from("/pkg/prebuilds/linux-x64+arm64"))
        );
        assert_eq!(
            select_prebuild_directory(&entries, LINUX_ARM64_MUSL),
            Some(PathBuf::from("/pkg/prebuilds/linux-x64+arm64"))
        );
    }

    #[test]
    fn selects_the_most_specific_matching_tag_and_libc() {
        let files = vec![
            PathBuf::from("/pkg/prebuilds/linux-x64/node.napi.glibc.node"),
            PathBuf::from("/pkg/prebuilds/linux-x64/node.napi.musl.node"),
            PathBuf::from("/pkg/prebuilds/linux-x64/node.abi147.glibc.node"),
        ];
        assert_eq!(
            select_prebuild_file(&files, LINUX_X64_GNU),
            Some(PathBuf::from(
                "/pkg/prebuilds/linux-x64/node.abi147.glibc.node"
            ))
        );
        assert_eq!(
            select_prebuild_file(&files, TargetPlatform::new("linux", "x64", Some("musl"))),
            Some(PathBuf::from(
                "/pkg/prebuilds/linux-x64/node.napi.musl.node"
            ))
        );
    }

    #[test]
    fn bindings_selects_the_first_search_path_and_node_pre_gyp_layout() {
        let fs = crate::tests::MemoryFs::new(&[
            ("/pkg/build/Debug/widget.node", "debug addon"),
            ("/pkg/build/Release/widget.node", "release addon"),
            (
                "/pkg/lib/binding/node-v147-linux-x64/widget.node",
                "node-pre-gyp addon",
            ),
            (
                "/pkg/compiled/26.13.1/linux/x64/widget.node",
                "compiled addon",
            ),
        ]);
        assert_eq!(
            select_bindings_addon(Path::new("/pkg"), "widget.node", LINUX_X64_GNU, &fs, false),
            Some(PathBuf::from("/pkg/build/Debug/widget.node"))
        );

        let pre_gyp = crate::tests::MemoryFs::new(&[(
            "/pkg/lib/binding/node-v147-linux-x64/widget.node",
            "node-pre-gyp addon",
        )]);
        assert_eq!(
            select_bindings_addon(Path::new("/pkg"), "widget", LINUX_X64_GNU, &pre_gyp, false),
            Some(PathBuf::from(
                "/pkg/lib/binding/node-v147-linux-x64/widget.node"
            ))
        );

        let compiled = crate::tests::MemoryFs::new(&[(
            "/pkg/compiled/26.13.1/linux/x64/widget.node",
            "compiled addon",
        )]);
        assert_eq!(
            select_bindings_addon(
                Path::new("/pkg"),
                "widget.node",
                LINUX_X64_GNU,
                &compiled,
                false
            ),
            Some(PathBuf::from("/pkg/compiled/26.13.1/linux/x64/widget.node"))
        );
    }

    #[test]
    fn selects_a_require_addon_prebuild_by_scoped_package_and_version() {
        let fs = crate::tests::MemoryFs::new(&[
            ("/pkg/prebuilds/linux-x64/scope__native.node", "unversioned"),
            (
                "/pkg/prebuilds/linux-x64/scope__native@1.2.3.node",
                "versioned",
            ),
            ("/pkg/prebuilds/linux-x64/other.node", "other"),
            ("/pkg/prebuilds/darwin-x64/scope__native.node", "darwin"),
        ]);
        assert_eq!(
            select_require_addon_prebuild(
                Path::new("/pkg"),
                "@scope/native",
                Some("1.2.3"),
                LINUX_X64_GNU,
                &fs,
            ),
            Some(PathBuf::from(
                "/pkg/prebuilds/linux-x64/scope__native@1.2.3.node"
            ))
        );
        assert_eq!(
            select_require_addon_prebuild(
                Path::new("/pkg"),
                "@scope/native",
                Some("2.0.0"),
                LINUX_X64_GNU,
                &fs,
            ),
            Some(PathBuf::from("/pkg/prebuilds/linux-x64/scope__native.node"))
        );
    }

    #[test]
    fn node_pre_gyp_expands_binary_module_path_placeholders() {
        let fs = crate::tests::MemoryFs::new(&[
            (
                "/pkg/lib/binding/napi-v3-linux-glibc-x64/node_sqlite3.node",
                "napi3 glibc",
            ),
            (
                "/pkg/lib/binding/napi-v6-linux-glibc-x64/node_sqlite3.node",
                "napi6 glibc",
            ),
            (
                "/pkg/lib/binding/napi-v6-linux-musl-x64/node_sqlite3.node",
                "napi6 musl",
            ),
            (
                "/pkg/lib/binding/napi-v6-darwin-unknown-arm64/node_sqlite3.node",
                "darwin arm64",
            ),
            (
                "/pkg/lib/binding/Debug/node_sqlite3/node-v147-linux-x64/node_sqlite3.node",
                "debug",
            ),
            (
                "/pkg/lib/binding/Release/node_sqlite3/node-v147-linux-x64/node_sqlite3.node",
                "release",
            ),
        ]);
        let napi_spec = NodePreGypBinary {
            module_name: Some("node_sqlite3".to_owned()),
            module_path: Some(
                "./lib/binding/napi-v{napi_build_version}-{platform}-{libc}-{arch}".to_owned(),
            ),
            napi_versions: vec![3, 6],
            package_name: Some("sqlite3".to_owned()),
            version: Some("5.1.7".to_owned()),
        };
        assert_eq!(
            select_node_pre_gyp_addon(
                Path::new("/pkg"),
                Some(&napi_spec),
                LINUX_X64_GNU,
                &fs,
                false
            ),
            Some(PathBuf::from(
                "/pkg/lib/binding/napi-v6-linux-glibc-x64/node_sqlite3.node"
            ))
        );
        assert_eq!(
            select_node_pre_gyp_addon(
                Path::new("/pkg"),
                Some(&napi_spec),
                TargetPlatform::new("linux", "x64", Some("musl")),
                &fs,
                false,
            ),
            Some(PathBuf::from(
                "/pkg/lib/binding/napi-v6-linux-musl-x64/node_sqlite3.node"
            ))
        );
        assert_eq!(
            select_node_pre_gyp_addon(
                Path::new("/pkg"),
                Some(&napi_spec),
                TargetPlatform::new("darwin", "arm64", None),
                &fs,
                false,
            ),
            Some(PathBuf::from(
                "/pkg/lib/binding/napi-v6-darwin-unknown-arm64/node_sqlite3.node"
            ))
        );

        let config_spec = NodePreGypBinary {
            module_name: Some("node_sqlite3".to_owned()),
            module_path: Some(
                "./lib/binding/{configuration}/{module_name}/{node_abi}-{platform}-{arch}"
                    .to_owned(),
            ),
            napi_versions: Vec::new(),
            package_name: None,
            version: None,
        };
        assert_eq!(
            select_node_pre_gyp_addon(
                Path::new("/pkg"),
                Some(&config_spec),
                LINUX_X64_GNU,
                &fs,
                false
            ),
            Some(PathBuf::from(
                "/pkg/lib/binding/Release/node_sqlite3/node-v147-linux-x64/node_sqlite3.node"
            ))
        );
    }

    #[test]
    fn node_pre_gyp_scans_lib_binding_and_rejects_path_traversal() {
        let fs = crate::tests::MemoryFs::new(&[
            ("/pkg/lib/binding/napi-v3-linux-glibc-x64/demo.node", "v3"),
            ("/pkg/lib/binding/napi-v6-linux-glibc-x64/demo.node", "v6"),
            ("/pkg/lib/binding/napi-v6-linux-musl-x64/demo.node", "musl"),
            ("/pkg/lib/binding/node-v99-linux-x64/demo.node", "wrong abi"),
            ("/pkg/lib/binding/napi-v6-win32-x64/demo.node", "win32"),
            ("/outside/demo.node", "outside"),
        ]);
        let traversal = NodePreGypBinary {
            module_name: Some("demo".to_owned()),
            module_path: Some("../outside".to_owned()),
            napi_versions: Vec::new(),
            package_name: None,
            version: None,
        };
        assert_eq!(
            select_node_pre_gyp_addon(
                Path::new("/pkg"),
                Some(&traversal),
                LINUX_X64_GNU,
                &fs,
                false
            ),
            None
        );

        let no_versions = NodePreGypBinary {
            module_name: Some("demo".to_owned()),
            module_path: Some(
                "./lib/binding/napi-v{napi_build_version}-{platform}-{libc}-{arch}".to_owned(),
            ),
            napi_versions: Vec::new(),
            package_name: None,
            version: None,
        };
        assert_eq!(
            select_node_pre_gyp_addon(
                Path::new("/pkg"),
                Some(&no_versions),
                LINUX_X64_GNU,
                &fs,
                false
            ),
            Some(PathBuf::from(
                "/pkg/lib/binding/napi-v6-linux-glibc-x64/demo.node"
            ))
        );
        assert_eq!(
            select_node_pre_gyp_addon(
                Path::new("/pkg"),
                None,
                TargetPlatform::new("linux", "x64", Some("musl")),
                &fs,
                false,
            ),
            Some(PathBuf::from(
                "/pkg/lib/binding/napi-v6-linux-musl-x64/demo.node"
            ))
        );
        assert_eq!(
            select_node_pre_gyp_addon(Path::new("/pkg"), None, LINUX_ARM64_MUSL, &fs, false),
            None
        );
    }
}
