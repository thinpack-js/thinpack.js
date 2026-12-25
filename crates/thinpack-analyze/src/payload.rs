use std::borrow::Cow;
use std::path::{Path, PathBuf};

use rustc_hash::FxHashSet;
use thinpack_resolve::{FileSystem, normalize};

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
        mut warn: impl FnMut(String),
    ) -> Result<Vec<PayloadFile<'a>>, Error> {
        let mut files = Vec::with_capacity(self.files.len());
        let mut seen = FxHashSet::default();
        for path in &self.files {
            let Some(project_path) = virtual_path(root, path) else {
                if self.required.contains(path) {
                    return Err(Error::OutsideRoot {
                        path: path.clone(),
                        root: root.to_path_buf(),
                    });
                }
                continue;
            };
            seen.insert(project_path.clone());
            let source = self.stripped.get(path).map_or_else(
                || self.original_source(Cow::Borrowed(path)),
                |source| PayloadSource::JavaScript(source),
            );
            files.push(PayloadFile {
                path: project_path,
                source,
            });
        }

        let root_manifest = root.join("package.json");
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
            let Some(project_path) = virtual_path(root, &path) else {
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
        Ok(files)
    }

    fn original_source<'a>(&'a self, path: Cow<'a, Path>) -> PayloadSource<'a> {
        self.contents
            .get(path.as_ref())
            .map_or(PayloadSource::Host(path), |bytes| {
                PayloadSource::Bytes(bytes)
            })
    }
}

/// The virtual root a packed payload is mounted at at run time.
pub(crate) const VIRTUAL_ROOT: &str = thinpack_resolve::VIRTUAL_ROOT;

/// Map a reachable project path into the runtime's normalized app tree.
#[must_use]
pub fn virtual_path(root: &Path, path: &Path) -> Option<String> {
    let relative = normalize(path.strip_prefix(root).ok()?);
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
