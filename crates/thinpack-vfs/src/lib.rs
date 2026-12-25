use std::borrow::Cow;
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rustc_hash::{FxBuildHasher, FxHashMap};
use thinpack_core::{VirtualEntry, VirtualFiles, VirtualStat};
use thinpack_resolve::{EntryKind, FileSystem, Format};

#[derive(Debug)]
pub struct Vfs {
    payload: Arc<thinpack_pack::Pack>,
    files: FxHashMap<PathBuf, Range<usize>>,
    children: FxHashMap<PathBuf, Vec<VirtualEntry>>,
    formats: FxHashMap<PathBuf, Format>,
}

/// The virtual root a payload is mounted at.
///
/// Paths under it belong to the payload; the rest of the path space is the host
/// file system, and both the `fs` module and the module loader split on it.
pub const ROOT: &str = "/app";

/// Normalizes Windows spellings of virtual `/app` paths (such as `C:\app\...`,
/// `d:/APP/...`, or `\app\...`) to the POSIX `/app/...` namespace.
///
/// When `resolve_dot_segments` is `true`, `.` segments are dropped and `..`
/// segments are resolved within `/app` (returning `None` if a `..` escapes
/// `/app`). When `false`, `.` and `..` segments are preserved verbatim so
/// callers that require strictly normal components can reject them.
#[must_use]
pub fn normalize_windows_payload_path(path: &str, resolve_dot_segments: bool) -> Option<String> {
    let bytes = path.as_bytes();
    let without_drive = if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        &path[2..]
    } else {
        path
    };
    let rest = without_drive.strip_prefix(['/', '\\'])?;
    let mut segments = rest.split(['/', '\\']);
    let root = segments.next()?;
    if !root.eq_ignore_ascii_case(ROOT.trim_start_matches('/')) {
        return None;
    }
    let mut normalized = String::from(ROOT);
    for segment in segments {
        if segment.is_empty() {
            continue;
        }
        if resolve_dot_segments {
            match segment {
                "." => continue,
                ".." => {
                    if normalized.len() == ROOT.len() {
                        return None;
                    }
                    if let Some(slash) = normalized.rfind('/') {
                        normalized.truncate(slash);
                    }
                    continue;
                }
                _ => {}
            }
        }
        normalized.push('/');
        normalized.push_str(segment);
    }
    Some(normalized)
}

/// Converts a payload [`thinpack_pack::Format`] into [`Format`].
const fn resolve_format(format: thinpack_pack::Format) -> Format {
    match format {
        thinpack_pack::Format::CommonJs => Format::CommonJs,
        thinpack_pack::Format::Esm => Format::Esm,
        thinpack_pack::Format::Json => Format::Json,
        thinpack_pack::Format::Native => Format::Native,
    }
}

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
        let mut files =
            FxHashMap::with_capacity_and_hasher(pack.manifest.files.len(), FxBuildHasher);
        let mut children: FxHashMap<PathBuf, Vec<VirtualEntry>> = FxHashMap::default();
        let root = Path::new(ROOT);

        for record in &pack.manifest.files {
            let path = PathBuf::from(&record.path);
            if !path.starts_with(root) {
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

            // Walk ancestors bottom-up, registering each file and newly seen
            // directory directly in its parent until we hit an existing directory.
            let mut child: &Path = &path;
            let mut is_dir = false;
            while let Some((parent, name)) = child.parent().zip(child.file_name()) {
                let entry = VirtualEntry {
                    name: name.to_string_lossy().into_owned(),
                    is_dir,
                };
                if let Some(entries) = children.get_mut(parent) {
                    entries.push(entry);
                    break;
                }
                children.insert(parent.to_path_buf(), vec![entry]);
                child = parent;
                is_dir = true;
            }

            files.insert(path, range);
        }

        for entries in children.values_mut() {
            entries.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(b.is_dir.cmp(&a.is_dir)));
            entries.dedup_by(|later, earlier| later.name == earlier.name);
        }

        let mut formats =
            FxHashMap::with_capacity_and_hasher(pack.manifest.formats.len(), FxBuildHasher);
        for record in &pack.manifest.formats {
            let path = PathBuf::from(&record.path);
            if !path.starts_with(root) || !files.contains_key(&path) {
                return Err(thinpack_pack::Error::Invalid(format!(
                    "{}: format override does not name a packed file",
                    record.path
                )));
            }
            formats.insert(path, resolve_format(record.format));
        }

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
        // Only `..` can change which payload path a caller means; scan raw
        // bytes first and fall through to `components()` only when `..` occurs.
        if !path
            .as_os_str()
            .as_encoded_bytes()
            .windows(2)
            .any(|pair| pair == b"..")
            || !path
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

    fn entry_kind(&self, path: &Path) -> EntryKind {
        let Some(path) = self.key(path) else {
            return EntryKind::Missing;
        };
        let path = path.as_ref();
        if self.files.contains_key(path) {
            EntryKind::File
        } else if self.children.contains_key(path) {
            EntryKind::Dir
        } else {
            EntryKind::Missing
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.contents(path)
            .map(Cow::into_owned)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        let key = self
            .key(path)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let entries = self
            .children
            .get(key.as_ref())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        Ok(entries.iter().map(|entry| key.join(&entry.name)).collect())
    }

    fn format_override(&self, path: &Path) -> Option<Format> {
        self.formats.get(self.key(path)?.as_ref()).copied()
    }

    fn custom_conditions(&self) -> &[String] {
        &self.payload.manifest.conditions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_str(out: &mut Vec<u8>, value: &str) {
        let len = u16::try_from(value.len()).unwrap();
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(value.as_bytes());
    }

    fn build_pack(files: &[(&str, &[u8])], formats: &[(&str, Format)]) -> Arc<thinpack_pack::Pack> {
        let mut blob = Vec::new();
        let mut manifest = Vec::new();
        manifest.extend_from_slice(&u32::try_from(files.len()).unwrap().to_le_bytes());
        manifest.extend_from_slice(&0u32.to_le_bytes()); // capabilities
        push_str(&mut manifest, "/app/main.js");
        push_str(&mut manifest, "0.6.0");
        push_str(&mut manifest, "quickjs");
        manifest.extend_from_slice(&0u64.to_le_bytes()); // capabilities_hash
        manifest.extend_from_slice(&0u32.to_le_bytes()); // conditions
        for (path, contents) in files {
            let offset = blob.len() as u64;
            let len = u32::try_from(contents.len()).unwrap();
            blob.extend_from_slice(contents);
            push_str(&mut manifest, path);
            manifest.extend_from_slice(&offset.to_le_bytes());
            manifest.extend_from_slice(&len.to_le_bytes());
        }
        manifest.extend_from_slice(&u32::try_from(formats.len()).unwrap().to_le_bytes());
        for (path, format) in formats {
            push_str(&mut manifest, path);
            push_str(&mut manifest, format.name());
        }
        manifest.extend_from_slice(&0u32.to_le_bytes()); // assets

        let mut payload = Vec::new();
        payload.push(thinpack_pack::Compression::None as u8);
        payload.extend_from_slice(&u32::try_from(manifest.len()).unwrap().to_le_bytes());
        payload.extend_from_slice(&manifest);
        payload.extend_from_slice(&u32::try_from(blob.len()).unwrap().to_le_bytes());
        payload.extend_from_slice(&blob);

        Arc::new(thinpack_pack::Pack::read(&payload).unwrap())
    }

    fn entry_pairs(vfs: &Vfs, dir: &str) -> Vec<(String, bool)> {
        vfs.entries(dir)
            .unwrap()
            .into_iter()
            .map(|entry| (entry.name, entry.is_dir))
            .collect()
    }

    #[test]
    fn indexes_sorted_deduplicated_directory_entries_and_formats() {
        let pack = build_pack(
            &[
                ("/app/src/z.js", b"z"),
                ("/app/src/a.js", b"a"),
                ("/app/src/a.js", b"a"),
                ("/app/lib/nested/deep.js", b"d"),
                ("/app/data.txt", b"hello"),
            ],
            &[("/app/src/a.js", Format::Esm)],
        );
        let vfs = Vfs::from_shared(pack).unwrap();

        assert_eq!(entry_pairs(&vfs, "/"), vec![("app".to_owned(), true)]);
        assert_eq!(
            entry_pairs(&vfs, "/app"),
            vec![
                ("data.txt".to_owned(), false),
                ("lib".to_owned(), true),
                ("src".to_owned(), true),
            ]
        );
        assert_eq!(
            entry_pairs(&vfs, "/app/src"),
            vec![("a.js".to_owned(), false), ("z.js".to_owned(), false)]
        );
        assert_eq!(vfs.entry_kind(Path::new("/app/src/a.js")), EntryKind::File);
        assert_eq!(vfs.entry_kind(Path::new("/app/src")), EntryKind::Dir);
        assert_eq!(
            vfs.entry_kind(Path::new("/app/missing")),
            EntryKind::Missing
        );
        assert_eq!(
            vfs.format_override(Path::new("/app/src/a.js")),
            Some(Format::Esm)
        );
        assert_eq!(
            VirtualFiles::read(&vfs, "/app/lib/../data.txt").as_deref(),
            Some(&b"hello"[..])
        );
        assert!(VirtualFiles::read(&vfs, "/app/missing/../data.txt").is_none());
    }

    #[test]
    fn rejects_paths_outside_root() {
        let pack = build_pack(&[("/etc/passwd", b"nope")], &[]);
        assert!(Vfs::from_shared(pack).is_err());
    }

    #[test]
    fn normalizes_windows_payload_paths() {
        assert_eq!(
            normalize_windows_payload_path(r"C:\app\cmds\hello.js", true).as_deref(),
            Some("/app/cmds/hello.js")
        );
        assert_eq!(
            normalize_windows_payload_path("d:/APP/./lib/../main.js", true).as_deref(),
            Some("/app/main.js")
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\app\..\escape.js", true),
            None
        );
        assert_eq!(
            normalize_windows_payload_path(r"\app\bin\..\jq.exe", false).as_deref(),
            Some("/app/bin/../jq.exe")
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\app\bin\.\jq.exe", false).as_deref(),
            Some("/app/bin/./jq.exe")
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\application\jq.exe", false),
            None
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\tmp\app\x.js", true),
            None
        );
        assert_eq!(normalize_windows_payload_path("app/bin/jq.exe", true), None);
    }
}
