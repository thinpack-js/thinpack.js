use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use thinpack_core::{VirtualEntry, VirtualFiles, VirtualStat};
use thinpack_resolve::{FileSystem, Format};

#[derive(Debug)]
pub struct Vfs {
    payload: Arc<thinpack_pack::Pack>,
    files: BTreeMap<PathBuf, Range<usize>>,
    children: BTreeMap<PathBuf, Vec<VirtualEntry>>,
    formats: BTreeMap<PathBuf, Format>,
}

/// The virtual root a payload is mounted at.
///
/// Paths under it belong to the payload; the rest of the path space is the host
/// file system, and both the `fs` module and the module loader split on it.
pub const ROOT: &str = "/app";

/// The blob range a file record names, when it fits the blob.
fn file_range(record: &thinpack_pack::FileRecord, blob_len: usize) -> Option<Range<usize>> {
    let start = usize::try_from(record.offset).ok()?;
    let end = start.checked_add(record.length as usize)?;
    (end <= blob_len).then_some(start..end)
}

impl Vfs {
    /// Builds a virtual file system that indexes the shared payload in place.
    ///
    /// File records become ranges into the payload blob, so the runtime, its
    /// workers and its hook isolate share the underlying bytes.
    ///
    /// # Errors
    ///
    /// Returns [`thinpack_pack::Error::Invalid`] when a file in the manifest lives
    /// outside `/app` or is missing from the payload blob.
    pub fn from_shared(pack: Arc<thinpack_pack::Pack>) -> Result<Self, thinpack_pack::Error> {
        let mut files = BTreeMap::new();
        let mut directories = BTreeSet::new();

        for record in &pack.manifest.files {
            let path = PathBuf::from(&record.path);
            if !path.starts_with(ROOT) {
                return Err(thinpack_pack::Error::Invalid(format!(
                    "{}: payload paths must live under {ROOT}",
                    record.path
                )));
            }
            let range = file_range(record, pack.blob_len()).ok_or_else(|| {
                thinpack_pack::Error::Invalid(format!(
                    "{}: missing from the payload blob",
                    record.path
                ))
            })?;
            let mut parent = path.parent();
            while let Some(directory) = parent {
                if !directories.insert(directory.to_path_buf()) {
                    break;
                }
                parent = directory.parent();
            }
            files.insert(path, range);
        }

        let mut formats = BTreeMap::new();
        for record in &pack.manifest.formats {
            let path = PathBuf::from(&record.path);
            if !path.starts_with(ROOT) || !files.contains_key(&path) {
                return Err(thinpack_pack::Error::Invalid(format!(
                    "{}: format override does not name a packed file",
                    record.path
                )));
            }
            formats.insert(path, record.format);
        }

        let mut children: BTreeMap<_, BTreeMap<_, _>> = directories
            .iter()
            .map(|directory| (directory.clone(), BTreeMap::new()))
            .collect();
        for (path, is_dir) in files.keys().map(|path| (path, false)).chain(
            directories
                .iter()
                .filter(|path| path.starts_with(ROOT))
                .map(|path| (path, true)),
        ) {
            if let Some((parent, name)) = path.parent().zip(path.file_name())
                && let Some(entries) = children.get_mut(parent)
            {
                entries.insert(name.to_string_lossy().into_owned(), is_dir);
            }
        }
        let children = children
            .into_iter()
            .map(|(path, entries)| {
                (
                    path,
                    entries
                        .into_iter()
                        .map(|(name, is_dir)| VirtualEntry { name, is_dir })
                        .collect(),
                )
            })
            .collect();

        Ok(Self {
            payload: pack,
            files,
            children,
            formats,
        })
    }

    /// The payload key for a path handed to `fs`.
    ///
    /// Packed paths arrive exactly as the manifest recorded them, so a path with
    /// no parent segment is its own key, borrowed, and costs no allocation. A
    /// path with `..` is resolved the way a file system resolves it: while it
    /// walks. A parent segment only cancels the directory the walk entered, so
    /// `/app/lib/../data.txt` names `/app/data.txt`, while
    /// `/app/missing/../data.txt` names nothing, because the payload holds no
    /// `missing` directory to enter. A path that leaves the mount is not
    /// resolved either; only the payload is walked.
    fn key<'a>(&self, path: &'a Path) -> Option<Cow<'a, Path>> {
        // Only `..` can change which payload path a caller means.
        if !path
            .components()
            .any(|segment| segment == Component::ParentDir)
        {
            return Some(Cow::Borrowed(path));
        }

        let mut resolved = PathBuf::from(ROOT);
        let mut segments = path.strip_prefix(ROOT).ok()?.components().peekable();
        while let Some(segment) = segments.next() {
            match segment {
                Component::ParentDir => {
                    if resolved == Path::new(ROOT) {
                        return None;
                    }
                    resolved.pop();
                }
                Component::Normal(name) => {
                    resolved.push(name);
                    // A segment with more path behind it must be a directory;
                    // nothing below a file or an unpacked directory exists.
                    if segments.peek().is_some() && !self.children.contains_key(&resolved) {
                        return None;
                    }
                }
                // Only `Normal` and `ParentDir` appear: `Components` drops
                // `.`, and `strip_prefix` already removed the root.
                _ => return None,
            }
        }
        Some(Cow::Owned(resolved))
    }

    fn contents(&self, path: &Path) -> Option<Cow<'_, [u8]>> {
        let range = self.files.get(self.key(path)?.as_ref())?;
        self.payload.read_range(range.clone())
    }
}

impl VirtualFiles for Vfs {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.read_cow(path).map(Cow::into_owned)
    }

    fn read_cow(&self, path: &str) -> Option<Cow<'_, [u8]>> {
        self.contents(Path::new(path))
    }

    fn stat(&self, path: &str) -> Option<VirtualStat> {
        let path = self.key(Path::new(path))?;
        let path = path.as_ref();
        if let Some(range) = self.files.get(path) {
            return Some(VirtualStat {
                len: range.len() as u64,
                is_file: true,
                is_dir: false,
            });
        }
        self.children.contains_key(path).then_some(VirtualStat {
            len: 0,
            is_file: false,
            is_dir: true,
        })
    }

    fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>> {
        self.children
            .get(self.key(Path::new(path))?.as_ref())
            .cloned()
    }
}

impl FileSystem for Vfs {
    fn is_file(&self, path: &Path) -> bool {
        self.key(path)
            .is_some_and(|path| self.files.contains_key(path.as_ref()))
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.key(path)
            .is_some_and(|path| self.children.contains_key(path.as_ref()))
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.contents(path)
            .map(Cow::into_owned)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn format_override(&self, path: &Path) -> Option<Format> {
        self.formats.get(self.key(path)?.as_ref()).copied()
    }

    fn custom_conditions(&self) -> &[String] {
        &self.payload.manifest.conditions
    }
}
