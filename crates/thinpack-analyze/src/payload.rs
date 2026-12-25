use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use rustc_hash::FxHashSet;
use thinpack_resolve::{EXTERNAL_MOUNT_SEGMENT, FileSystem, Format, normalize};

use crate::{Analysis, Error};

#[derive(Debug)]
pub struct PayloadFile<'a> {
    pub path: String,
    pub source: PayloadSource<'a>,
}

#[derive(Debug)]
pub enum PayloadSource<'a> {
    Host(Cow<'a, Path>),
    JavaScript(&'a str),
    Bytes(&'a [u8]),
}

/// A virtual symbolic link recorded in the packed payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PayloadSymlink {
    pub path: String,
    pub target: String,
}

/// The complete virtual payload tree produced from an [`Analysis`].
#[derive(Debug)]
pub struct PayloadLayout<'a> {
    pub entry: String,
    pub files: Vec<PayloadFile<'a>>,
    pub symlinks: Vec<PayloadSymlink>,
    pub formats: Vec<(String, Format)>,
}

struct ExternalMount {
    base: PathBuf,
    virtual_prefix: String,
}

struct VirtualPathMap {
    canonical_root: PathBuf,
    mounts: Vec<ExternalMount>,
}

impl VirtualPathMap {
    fn build(analysis: &Analysis, root: &Path, fs: &impl FileSystem) -> Self {
        let canonical_root = fs.realpath(root).unwrap_or_else(|_| normalize(root));
        if analysis.symlinks.is_empty() {
            return Self {
                canonical_root,
                mounts: Vec::new(),
            };
        }

        let mut bases: Vec<PathBuf> = Vec::new();
        loop {
            let mut changed = false;

            for (link, target) in &analysis.symlinks {
                if link == target
                    || !is_covered(&canonical_root, &bases, link)
                    || is_covered(&canonical_root, &bases, target)
                {
                    continue;
                }
                let seed = if fs.is_dir(target) {
                    target.clone()
                } else {
                    target.parent().unwrap_or(target).to_path_buf()
                };
                changed |= add_or_merge_mount(&mut bases, seed);
            }

            for (from, to) in &analysis.direct_edges {
                if from.starts_with(&canonical_root) || to.starts_with(&canonical_root) {
                    continue;
                }
                let Some(idx) = bases.iter().position(|base| from.starts_with(base)) else {
                    continue;
                };
                if to.starts_with(&bases[idx]) {
                    continue;
                }
                let to_dir = if fs.is_dir(to) {
                    to.as_path()
                } else {
                    to.parent().unwrap_or(to)
                };
                changed |= widen_mount(&mut bases, idx, to_dir);
            }

            for manifest in &analysis.manifests {
                if manifest.starts_with(&canonical_root) {
                    continue;
                }
                let Some(manifest_dir) = manifest.parent() else {
                    continue;
                };
                let Some(idx) = bases
                    .iter()
                    .position(|base| base.starts_with(manifest_dir) && base != manifest_dir)
                else {
                    continue;
                };
                changed |= widen_mount(&mut bases, idx, manifest_dir);
            }

            if !changed {
                break;
            }
        }

        let ordered_bases = order_external_mounts(&canonical_root, &bases, &analysis.symlinks);
        let mounts = ordered_bases
            .into_iter()
            .enumerate()
            .map(|(index, base)| {
                let target_at_base = analysis.symlinks.values().any(|target| {
                    target == &base
                        || (!fs.is_dir(target) && target.parent() == Some(base.as_path()))
                });
                let leaf = target_at_base
                    .then(|| base.file_name().and_then(|name| name.to_str()))
                    .flatten()
                    .filter(|name| !name.is_empty() && *name != "." && *name != "..");
                let virtual_prefix = leaf.map_or_else(
                    || format!("{VIRTUAL_ROOT}/{EXTERNAL_MOUNT_SEGMENT}/{index}"),
                    |leaf| format!("{VIRTUAL_ROOT}/{EXTERNAL_MOUNT_SEGMENT}/{index}/{leaf}"),
                );
                ExternalMount {
                    base,
                    virtual_prefix,
                }
            })
            .collect();

        Self {
            canonical_root,
            mounts,
        }
    }

    fn map(&self, path: &Path) -> Option<String> {
        if let Some(mapped) = virtual_path(&self.canonical_root, path) {
            return Some(mapped);
        }
        for mount in &self.mounts {
            if let Ok(relative) = path.strip_prefix(&mount.base) {
                let relative = normalize(relative);
                if relative.as_os_str().is_empty() {
                    return Some(mount.virtual_prefix.clone());
                }
                return Some(format!(
                    "{}/{}",
                    mount.virtual_prefix,
                    relative.to_string_lossy().replace('\\', "/")
                ));
            }
        }
        None
    }
}

fn is_covered(canonical_root: &Path, bases: &[PathBuf], path: &Path) -> bool {
    path.starts_with(canonical_root) || bases.iter().any(|base| path.starts_with(base))
}

fn same_fs_root(left: &Path, right: &Path) -> bool {
    let mut left_components = left.components();
    let mut right_components = right.components();
    match (left_components.next(), right_components.next()) {
        (Some(Component::Prefix(a)), Some(Component::Prefix(b))) => a == b,
        (Some(Component::RootDir), Some(Component::RootDir)) => true,
        _ => false,
    }
}

fn common_path_prefix(left: &Path, right: &Path) -> PathBuf {
    left.components()
        .zip(right.components())
        .take_while(|(left, right)| left == right)
        .map(|(component, _)| component)
        .collect()
}

fn add_or_merge_mount(bases: &mut Vec<PathBuf>, candidate: PathBuf) -> bool {
    if bases.iter().any(|base| candidate.starts_with(base)) {
        return false;
    }
    bases.retain(|base| !base.starts_with(&candidate));
    bases.push(candidate);
    true
}

fn widen_mount(bases: &mut Vec<PathBuf>, idx: usize, include_dir: &Path) -> bool {
    if include_dir.starts_with(&bases[idx]) || !same_fs_root(&bases[idx], include_dir) {
        return false;
    }
    let widened = common_path_prefix(&bases[idx], include_dir);
    if widened.as_os_str().is_empty() {
        return false;
    }
    bases[idx] = widened;
    let mut compacted = Vec::with_capacity(bases.len());
    for base in bases.drain(..) {
        add_or_merge_mount(&mut compacted, base);
    }
    *bases = compacted;
    true
}

/// Orders external mounts deterministically by the shortest virtual referrer
/// path from `canonical_root`, so the assigned mount indices never depend on
/// host directory names outside the project.
fn order_external_mounts(
    canonical_root: &Path,
    bases: &[PathBuf],
    symlinks: &BTreeMap<PathBuf, PathBuf>,
) -> Vec<PathBuf> {
    if bases.is_empty() {
        return Vec::new();
    }
    let mut assigned = vec![false; bases.len()];
    let mut ordered = Vec::with_capacity(bases.len());

    let mut round: Vec<(String, usize)> = symlinks
        .iter()
        .filter_map(|(link, target)| {
            if target.starts_with(canonical_root) {
                return None;
            }
            let relative = link.strip_prefix(canonical_root).ok()?;
            let idx = bases.iter().position(|base| target.starts_with(base))?;
            Some((
                normalize(relative).to_string_lossy().replace('\\', "/"),
                idx,
            ))
        })
        .collect();
    round.sort_by(|left, right| left.0.cmp(&right.0));
    for (_, idx) in round {
        if !assigned[idx] {
            assigned[idx] = true;
            ordered.push(bases[idx].clone());
        }
    }

    loop {
        let before = ordered.len();
        let mut next: Vec<((usize, String), usize)> = Vec::new();
        for (link, target) in symlinks {
            if link.starts_with(canonical_root) || target.starts_with(canonical_root) {
                continue;
            }
            let Some(target_idx) = bases.iter().position(|base| target.starts_with(base)) else {
                continue;
            };
            if assigned[target_idx] {
                continue;
            }
            let Some((order_idx, rel)) =
                ordered.iter().enumerate().find_map(|(order_idx, base)| {
                    link.strip_prefix(base).ok().map(|rel| {
                        (
                            order_idx,
                            normalize(rel).to_string_lossy().replace('\\', "/"),
                        )
                    })
                })
            else {
                continue;
            };
            next.push(((order_idx, rel), target_idx));
        }
        next.sort_by(|left, right| left.0.cmp(&right.0));
        for (_, idx) in next {
            if !assigned[idx] {
                assigned[idx] = true;
                ordered.push(bases[idx].clone());
            }
        }
        if ordered.len() == before {
            break;
        }
    }

    let mut remaining: Vec<PathBuf> = bases
        .iter()
        .enumerate()
        .filter(|(idx, _)| !assigned[*idx])
        .map(|(_, base)| base.clone())
        .collect();
    remaining.sort();
    ordered.extend(remaining);
    ordered
}

fn collect_virtual_ancestors(path: &str, dirs: &mut FxHashSet<String>) {
    let mut current = path;
    while let Some(slash) = current.rfind('/') {
        let parent = &current[..slash];
        if parent.len() < VIRTUAL_ROOT.len() {
            break;
        }
        if !dirs.insert(parent.to_owned()) {
            break;
        }
        if parent == VIRTUAL_ROOT {
            break;
        }
        current = parent;
    }
}

fn has_symlink_ancestor(path: &str, symlinks: &BTreeMap<String, String>) -> bool {
    let mut current = path;
    while let Some(slash) = current.rfind('/') {
        let parent = &current[..slash];
        if parent.len() <= VIRTUAL_ROOT.len() {
            break;
        }
        if symlinks.contains_key(parent) {
            return true;
        }
        current = parent;
    }
    false
}

impl Analysis {
    /// Select the files reachable inside the packed project. Modules take
    /// priority over raw data, then resolver manifests fill remaining paths.
    ///
    /// # Errors
    ///
    /// Returns an error if a required module is outside the project root.
    pub fn payload_files<'a>(
        &'a self,
        root: &Path,
        fs: &impl FileSystem,
        warn: impl FnMut(String),
    ) -> Result<Vec<PayloadFile<'a>>, Error> {
        self.payload_layout(root, fs, warn)
            .map(|layout| layout.files)
    }

    /// Optional analyzed modules that resolve outside the project root and are
    /// not reached through any in-root symbolic link.
    #[must_use]
    pub fn outside_root_optional_files(&self, root: &Path, fs: &impl FileSystem) -> Vec<PathBuf> {
        let path_map = VirtualPathMap::build(self, root, fs);
        self.files
            .iter()
            .filter(|path| !self.required.contains(*path) && path_map.map(path).is_none())
            .cloned()
            .collect()
    }

    /// Build the complete deduplicated virtual payload layout, including
    /// canonical files, traversed virtual symlinks, canonical entry path, and
    /// format overrides.
    ///
    /// # Errors
    ///
    /// Returns an error if a required module (or the entry) resolves outside
    /// the project root without crossing an in-root symbolic link.
    pub fn payload_layout<'a>(
        &'a self,
        root: &Path,
        fs: &impl FileSystem,
        mut warn: impl FnMut(String),
    ) -> Result<PayloadLayout<'a>, Error> {
        let path_map = VirtualPathMap::build(self, root, fs);
        // A direct non-symlink edge from inside the project root to outside it
        // cannot be traversed inside the packed VFS (which mounts `root` at
        // `/__thinpack__`), even if the target also lies under an external
        // symlink mount.
        for (from, to) in &self.direct_edges {
            if from.starts_with(&path_map.canonical_root)
                && !to.starts_with(&path_map.canonical_root)
                && self.required.contains(to)
            {
                return Err(Error::OutsideRoot {
                    path: to.clone(),
                    root: root.to_path_buf(),
                });
            }
        }
        let mut files = Vec::with_capacity(self.files.len());
        let mut seen = FxHashSet::default();

        for path in &self.files {
            let Some(project_path) = path_map.map(path) else {
                if self.required.contains(path) {
                    return Err(Error::OutsideRoot {
                        path: path.clone(),
                        root: root.to_path_buf(),
                    });
                }
                continue;
            };
            if !seen.insert(project_path.clone()) {
                continue;
            }
            let source = self.stripped.get(path).map_or_else(
                || self.original_source(Cow::Borrowed(path)),
                |source| PayloadSource::JavaScript(source),
            );
            files.push(PayloadFile {
                path: project_path,
                source,
            });
        }

        let root_manifest = path_map.canonical_root.join("package.json");
        let candidates = self
            .data_files
            .iter()
            .map(|path| (Cow::Borrowed(path.as_path()), true))
            .chain(
                self.manifests
                    .iter()
                    .map(|path| (Cow::Borrowed(path.as_path()), false)),
            )
            .chain(
                fs.is_file(&root_manifest)
                    .then_some((Cow::Owned(root_manifest), false)),
            );
        for (path, data) in candidates {
            let Some(project_path) = path_map.map(&path) else {
                if data {
                    warn(format!(
                        "data file {} is outside the project root {}; it is left out of the payload",
                        path.display(),
                        root.display()
                    ));
                }
                continue;
            };
            if seen.insert(project_path.clone()) {
                files.push(PayloadFile {
                    path: project_path,
                    source: self.original_source(path),
                });
            }
        }
        files.sort_by(|left, right| left.path.cmp(&right.path));

        let entry = path_map
            .map(&self.entry)
            .ok_or_else(|| Error::OutsideRoot {
                path: self.entry.clone(),
                root: root.to_path_buf(),
            })?;

        let formats = self
            .formats
            .iter()
            .filter_map(|(path, format)| path_map.map(path).map(|vpath| (vpath, *format)))
            .collect();

        let symlinks = build_payload_symlinks(&self.symlinks, &path_map, &files);

        Ok(PayloadLayout {
            entry,
            files,
            symlinks,
            formats,
        })
    }

    fn original_source<'a>(&'a self, path: Cow<'a, Path>) -> PayloadSource<'a> {
        self.contents
            .get(path.as_ref())
            .map_or(PayloadSource::Host(path), |bytes| {
                PayloadSource::Bytes(bytes)
            })
    }
}

fn build_payload_symlinks(
    symlinks: &BTreeMap<PathBuf, PathBuf>,
    path_map: &VirtualPathMap,
    files: &[PayloadFile<'_>],
) -> Vec<PayloadSymlink> {
    if symlinks.is_empty() {
        return Vec::new();
    }
    let packed_files: FxHashSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let mut packed_dirs = FxHashSet::default();
    for file in files {
        collect_virtual_ancestors(&file.path, &mut packed_dirs);
    }

    let mut kept: BTreeMap<String, String> = BTreeMap::new();
    for (link, target) in symlinks {
        let (Some(path), Some(target)) = (path_map.map(link), path_map.map(target)) else {
            continue;
        };
        if path == target
            || path == VIRTUAL_ROOT
            || packed_files.contains(path.as_str())
            || packed_dirs.contains(&path)
        {
            continue;
        }
        kept.insert(path, target);
    }

    loop {
        let before = kept.len();
        let mut all_dirs = packed_dirs.clone();
        for path in kept.keys() {
            collect_virtual_ancestors(path, &mut all_dirs);
        }
        let snapshot = kept.clone();
        kept.retain(|path, target| {
            !all_dirs.contains(path)
                && !has_symlink_ancestor(path, &snapshot)
                && (packed_files.contains(target.as_str())
                    || all_dirs.contains(target)
                    || snapshot.contains_key(target))
        });
        if kept.len() == before {
            break;
        }
    }

    kept.into_iter()
        .map(|(path, target)| PayloadSymlink { path, target })
        .collect()
}

/// The virtual root a packed payload is mounted at at run time.
pub(crate) const VIRTUAL_ROOT: &str = thinpack_resolve::VIRTUAL_ROOT;

/// Map a reachable project path into the runtime's normalized app tree.
#[must_use]
pub fn virtual_path(root: &Path, path: &Path) -> Option<String> {
    let relative = normalize(path.strip_prefix(root).ok()?);
    if relative.as_os_str().is_empty() {
        return Some(VIRTUAL_ROOT.to_owned());
    }
    Some(format!(
        "{VIRTUAL_ROOT}/{}",
        relative.to_string_lossy().replace('\\', "/")
    ))
}

/// If `path` lies strictly beneath the virtual payload root, return its
/// normalized relative path (for example `/__thinpack__/data.txt` -> `data.txt`).
pub(crate) fn strip_virtual_root(path: &Path) -> Option<PathBuf> {
    let normalized = normalize(path);
    let relative = normalized.strip_prefix(VIRTUAL_ROOT).ok()?;
    (!relative.as_os_str().is_empty()).then(|| relative.to_path_buf())
}
