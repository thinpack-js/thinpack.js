use std::borrow::Cow;
use std::hash::BuildHasher as _;
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rustc_hash::{FxBuildHasher, FxHashMap};
use thinpack_core::{VirtualEntry, VirtualFiles, VirtualStat};
use thinpack_resolve::{EntryKind, FileSystem, Format};

/// Open-addressed hash index mapping a `&str` path to a record index inside
/// `Pack.manifest`, avoiding duplicate `PathBuf`/`String` allocations.
#[derive(Debug)]
struct PathIndex {
    /// Stored as `index + 1`; `0` marks an empty slot.
    slots: Box<[u32]>,
    mask: usize,
}

impl PathIndex {
    fn build<'a>(len: usize, key_at: impl Fn(usize) -> &'a str) -> Self {
        if len == 0 {
            return Self {
                slots: Box::default(),
                mask: 0,
            };
        }
        let capacity = (len.saturating_mul(2)).next_power_of_two().max(4);
        let mask = capacity - 1;
        let mut slots = vec![0u32; capacity].into_boxed_slice();
        for index in 0..len {
            let key = key_at(index);
            let encoded = u32::try_from(index + 1).expect("manifest index fits in u32");
            let mut pos = usize::try_from(FxBuildHasher.hash_one(key) & (mask as u64))
                .expect("masked hash fits in usize");
            loop {
                let raw = slots[pos];
                if raw == 0 || key_at((raw - 1) as usize) == key {
                    slots[pos] = encoded;
                    break;
                }
                pos = (pos + 1) & mask;
            }
        }
        Self { slots, mask }
    }

    fn get<'a>(&self, key: &str, key_at: impl Fn(usize) -> &'a str) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mut pos = usize::try_from(FxBuildHasher.hash_one(key) & (self.mask as u64))
            .expect("masked hash fits in usize");
        loop {
            let raw = self.slots[pos];
            if raw == 0 {
                return None;
            }
            let index = (raw - 1) as usize;
            if key_at(index) == key {
                return Some(index);
            }
            pos = (pos + 1) & self.mask;
        }
    }
}

#[derive(Debug)]
pub struct Vfs {
    payload: Arc<thinpack_pack::Pack>,
    files: PathIndex,
    children: FxHashMap<Box<str>, Vec<VirtualEntry>>,
    formats: PathIndex,
}

/// The virtual root a payload is mounted at.
///
/// Paths under it belong to the payload; the rest of the path space is the host
/// file system, and both the `fs` module and the module loader split on it.
pub const ROOT: &str = thinpack_resolve::VIRTUAL_ROOT;

/// The single path segment naming [`ROOT`] without its leading `/`.
pub const ROOT_SEGMENT: &str = thinpack_resolve::VIRTUAL_ROOT_SEGMENT;

/// Whether a normalized POSIX path lies at or beneath [`ROOT`].
#[must_use]
pub fn is_virtual_path(path: &str) -> bool {
    path == ROOT
        || path
            .strip_prefix(ROOT)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Normalizes Windows spellings of virtual `/__thinpack__` paths (such as
/// `C:\__thinpack__\...`, `d:/__THINPACK__/...`, or `\__thinpack__\...`) to
/// the POSIX `/__thinpack__/...` namespace.
///
/// When `resolve_dot_segments` is `true`, `.` segments are dropped and `..`
/// segments are resolved within `/__thinpack__` (returning `None` if a `..`
/// escapes `/__thinpack__`). When `false`, `.` and `..` segments are preserved
/// verbatim so callers that require strictly normal components can reject them.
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
    if !root.eq_ignore_ascii_case(ROOT_SEGMENT) {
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
    /// outside `/__thinpack__` or is missing from the payload blob.
    pub fn from_shared(pack: Arc<thinpack_pack::Pack>) -> Result<Self, thinpack_pack::Error> {
        let mut children: FxHashMap<Box<str>, Vec<VirtualEntry>> =
            FxHashMap::with_capacity_and_hasher(
                (pack.manifest.files.len() / 4).max(8),
                FxBuildHasher,
            );
        let root = Path::new(ROOT);
        let blob_len = pack.blob_len();

        for record in &pack.manifest.files {
            let path = Path::new(&record.path);
            if !path.starts_with(root) {
                return Err(thinpack_pack::Error::Invalid(format!(
                    "{}: payload paths must live under {ROOT}",
                    record.path
                )));
            }
            if file_range(record, blob_len).is_none() {
                return Err(thinpack_pack::Error::Invalid(format!(
                    "{}: missing from the payload blob",
                    record.path
                )));
            }

            // Walk ancestors bottom-up, registering each file and newly seen
            // directory directly in its parent until we hit an existing directory.
            let mut child = path;
            let mut is_dir = false;
            while let Some((parent, name)) = child.parent().zip(child.file_name()) {
                let (Some(parent_key), Some(name)) = (parent.to_str(), name.to_str()) else {
                    break;
                };
                let entry = VirtualEntry {
                    name: name.to_owned(),
                    is_dir,
                };
                if let Some(entries) = children.get_mut(parent_key) {
                    entries.push(entry);
                    break;
                }
                children.insert(Box::from(parent_key), vec![entry]);
                child = parent;
                is_dir = true;
            }
        }

        for entries in children.values_mut() {
            let is_strictly_sorted = entries.windows(2).all(|pair| pair[0].name < pair[1].name);
            if !is_strictly_sorted {
                entries.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(b.is_dir.cmp(&a.is_dir)));
                entries.dedup_by(|later, earlier| later.name == earlier.name);
            }
        }

        let files = PathIndex::build(pack.manifest.files.len(), |index| {
            pack.manifest.files[index].path.as_str()
        });

        for record in &pack.manifest.formats {
            if !Path::new(&record.path).starts_with(root)
                || files
                    .get(&record.path, |index| {
                        pack.manifest.files[index].path.as_str()
                    })
                    .is_none()
            {
                return Err(thinpack_pack::Error::Invalid(format!(
                    "{}: format override does not name a packed file",
                    record.path
                )));
            }
        }
        let formats = PathIndex::build(pack.manifest.formats.len(), |index| {
            pack.manifest.formats[index].path.as_str()
        });

        Ok(Self {
            payload: pack,
            files,
            children,
            formats,
        })
    }

    /// Whether the packed manifest enables on-disk `.qbc` bytecode caching by default.
    #[must_use]
    pub fn bytecode_cache_enabled(&self) -> bool {
        self.payload.manifest.bytecode_cache
    }

    fn file_record(&self, key: &str) -> Option<&thinpack_pack::FileRecord> {
        let index = self
            .files
            .get(key, |i| self.payload.manifest.files[i].path.as_str())?;
        Some(&self.payload.manifest.files[index])
    }

    /// The payload key for a path handed to `fs`.
    ///
    /// Packed paths arrive exactly as the manifest recorded them, so a path with
    /// no parent segment is its own key, borrowed, and costs no allocation. A
    /// path with `..` is resolved the way a file system resolves it: while it
    /// walks. A parent segment only cancels the directory the walk entered, so
    /// `/__thinpack__/lib/../data.txt` names `/__thinpack__/data.txt`, while
    /// `/__thinpack__/missing/../data.txt` names nothing, because the payload
    /// holds no `missing` directory to enter. A path that leaves the mount is
    /// not resolved either; only the payload is walked.
    fn key<'a>(&self, path: &'a Path) -> Option<Cow<'a, str>> {
        let text = path.to_str()?;
        // Fast path: already-canonical POSIX paths need no allocation.
        let is_canonical = text == "/"
            || (!text.contains("..")
                && !text.contains("//")
                && !text.contains("/./")
                && !text.ends_with("/.")
                && !text.ends_with('/')
                && (!cfg!(windows) || !text.contains('\\')));
        if is_canonical {
            return Some(Cow::Borrowed(text));
        }

        if !path
            .components()
            .any(|segment| segment == Component::ParentDir)
        {
            let mut canonical = String::with_capacity(text.len());
            for component in path.components() {
                match component {
                    Component::RootDir => canonical.push('/'),
                    Component::CurDir => {}
                    Component::Normal(name) => {
                        let name = name.to_str()?;
                        if !canonical.is_empty() && !canonical.ends_with('/') {
                            canonical.push('/');
                        }
                        canonical.push_str(name);
                    }
                    Component::Prefix(_) | Component::ParentDir => return None,
                }
            }
            return (!canonical.is_empty()).then_some(Cow::Owned(canonical));
        }

        let mut resolved = String::from(ROOT);
        let mut segments = path.strip_prefix(ROOT).ok()?.components().peekable();
        while let Some(segment) = segments.next() {
            match segment {
                Component::ParentDir => {
                    if resolved.len() == ROOT.len() {
                        return None;
                    }
                    if let Some(slash) = resolved.rfind('/') {
                        resolved.truncate(slash);
                    }
                }
                Component::Normal(name) => {
                    let name = name.to_str()?;
                    resolved.push('/');
                    resolved.push_str(name);
                    // A segment with more path behind it must be a directory;
                    // nothing below a file or an unpacked directory exists.
                    if segments.peek().is_some() && !self.children.contains_key(resolved.as_str()) {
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
        let key = self.key(path)?;
        let record = self.file_record(&key)?;
        let range = file_range(record, self.payload.blob_len())?;
        self.payload.read_range(range)
    }
}

impl VirtualFiles for Vfs {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.contents(Path::new(path)).map(Cow::into_owned)
    }

    fn read_cow(&self, path: &str) -> Option<Cow<'_, [u8]>> {
        self.contents(Path::new(path))
    }

    fn stat(&self, path: &str) -> Option<VirtualStat> {
        let key = self.key(Path::new(path))?;
        if let Some(record) = self.file_record(&key) {
            return Some(VirtualStat {
                len: u64::from(record.length),
                is_file: true,
                is_dir: false,
            });
        }
        self.children
            .contains_key(key.as_ref())
            .then_some(VirtualStat {
                len: 0,
                is_file: false,
                is_dir: true,
            })
    }

    fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>> {
        self.entries_slice(path).map(<[VirtualEntry]>::to_vec)
    }

    fn entries_slice(&self, path: &str) -> Option<&[VirtualEntry]> {
        self.children
            .get(self.key(Path::new(path))?.as_ref())
            .map(Vec::as_slice)
    }
}

impl FileSystem for Vfs {
    fn is_file(&self, path: &Path) -> bool {
        self.key(path)
            .is_some_and(|key| self.file_record(&key).is_some())
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.key(path)
            .is_some_and(|key| self.children.contains_key(key.as_ref()))
    }

    fn entry_kind(&self, path: &Path) -> EntryKind {
        let Some(key) = self.key(path) else {
            return EntryKind::Missing;
        };
        if self.file_record(&key).is_some() {
            EntryKind::File
        } else if self.children.contains_key(key.as_ref()) {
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

    fn read_cow(&self, path: &Path) -> io::Result<Cow<'_, [u8]>> {
        self.contents(path)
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
        let dir = Path::new(key.as_ref());
        Ok(entries.iter().map(|entry| dir.join(&entry.name)).collect())
    }

    fn format_override(&self, path: &Path) -> Option<Format> {
        let key = self.key(path)?;
        let index = self
            .formats
            .get(&key, |i| self.payload.manifest.formats[i].path.as_str())?;
        Some(resolve_format(self.payload.manifest.formats[index].format))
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
        push_str(&mut manifest, "/__thinpack__/main.js");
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
        manifest.push(1u8); // flags: bytecode_cache = true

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
                ("/__thinpack__/src/z.js", b"z"),
                ("/__thinpack__/src/a.js", b"a"),
                ("/__thinpack__/src/a.js", b"a"),
                ("/__thinpack__/lib/nested/deep.js", b"d"),
                ("/__thinpack__/data.txt", b"hello"),
            ],
            &[("/__thinpack__/src/a.js", Format::Esm)],
        );
        let vfs = Vfs::from_shared(pack).unwrap();
        assert!(vfs.bytecode_cache_enabled());

        assert_eq!(
            entry_pairs(&vfs, "/"),
            vec![(ROOT_SEGMENT.to_owned(), true)]
        );
        assert_eq!(
            entry_pairs(&vfs, "/__thinpack__"),
            vec![
                ("data.txt".to_owned(), false),
                ("lib".to_owned(), true),
                ("src".to_owned(), true),
            ]
        );
        assert_eq!(
            entry_pairs(&vfs, "/__thinpack__/src"),
            vec![("a.js".to_owned(), false), ("z.js".to_owned(), false)]
        );
        assert_eq!(
            vfs.entry_kind(Path::new("/__thinpack__/src/a.js")),
            EntryKind::File
        );
        assert_eq!(
            vfs.entry_kind(Path::new("/__thinpack__/src")),
            EntryKind::Dir
        );
        assert_eq!(
            vfs.entry_kind(Path::new("/__thinpack__/missing")),
            EntryKind::Missing
        );
        assert_eq!(
            vfs.format_override(Path::new("/__thinpack__/src/a.js")),
            Some(Format::Esm)
        );
        assert_eq!(
            VirtualFiles::read(&vfs, "/__thinpack__/lib/../data.txt").as_deref(),
            Some(&b"hello"[..])
        );
        assert!(matches!(
            FileSystem::read_cow(&vfs, Path::new("/__thinpack__/data.txt")),
            Ok(Cow::Borrowed(b"hello"))
        ));
        assert_eq!(
            vfs.entries_slice("/__thinpack__/src")
                .map(|entries| entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>()),
            Some(vec!["a.js", "z.js"])
        );
        assert_eq!(vfs.entry_kind(Path::new("/__thinpack__/")), EntryKind::Dir);
        assert_eq!(
            vfs.entry_kind(Path::new("/__thinpack__/src/")),
            EntryKind::Dir
        );
        assert_eq!(vfs.entry_kind(Path::new("/__thinpack__/.")), EntryKind::Dir);
        assert_eq!(
            VirtualFiles::read(&vfs, "/__thinpack__//data.txt").as_deref(),
            Some(&b"hello"[..])
        );
        assert_eq!(
            VirtualFiles::read(&vfs, "/__thinpack__/./data.txt").as_deref(),
            Some(&b"hello"[..])
        );
        assert_eq!(
            vfs.entries_slice("/__thinpack__/src/")
                .map(|entries| entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>()),
            Some(vec!["a.js", "z.js"])
        );
        assert!(VirtualFiles::read(&vfs, "/__thinpack__/missing/../data.txt").is_none());
    }

    #[test]
    fn rejects_paths_outside_root() {
        let pack = build_pack(&[("/etc/passwd", b"nope")], &[]);
        assert!(Vfs::from_shared(pack).is_err());

        let legacy_app = build_pack(&[("/app/main.js", b"legacy")], &[]);
        let error = Vfs::from_shared(legacy_app)
            .expect_err("legacy /app paths must be rejected")
            .to_string();
        assert!(error.contains(ROOT), "{error}");
    }

    #[test]
    fn normalizes_windows_payload_paths() {
        assert_eq!(
            normalize_windows_payload_path(r"C:\__thinpack__\cmds\hello.js", true).as_deref(),
            Some("/__thinpack__/cmds/hello.js")
        );
        assert_eq!(
            normalize_windows_payload_path("d:/__THINPACK__/./lib/../main.js", true).as_deref(),
            Some("/__thinpack__/main.js")
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\__thinpack__\..\escape.js", true),
            None
        );
        assert_eq!(
            normalize_windows_payload_path(r"\__thinpack__\bin\..\jq.exe", false).as_deref(),
            Some("/__thinpack__/bin/../jq.exe")
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\__thinpack__\bin\.\jq.exe", false).as_deref(),
            Some("/__thinpack__/bin/./jq.exe")
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\__thinpack__extra\jq.exe", false),
            None
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\tmp\__thinpack__\x.js", true),
            None
        );
        assert_eq!(
            normalize_windows_payload_path("__thinpack__/bin/jq.exe", true),
            None
        );
        assert_eq!(
            normalize_windows_payload_path(r"C:\app\cmds\hello.js", true),
            None
        );
        assert_eq!(normalize_windows_payload_path("/app/main.js", true), None);
    }

    #[test]
    fn classifies_normalized_virtual_paths() {
        assert!(is_virtual_path("/__thinpack__"));
        assert!(is_virtual_path("/__thinpack__/main.js"));
        assert!(!is_virtual_path("/__thinpack__extra"));
        assert!(!is_virtual_path("/app"));
        assert!(!is_virtual_path("/app/main.js"));
    }
}
