use std::borrow::Cow;
use std::hash::BuildHasher as _;
use std::io;
use std::ops::Range;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
use thinpack_core::{VirtualEntry, VirtualFiles, VirtualStat};
pub use thinpack_pack::BytecodeKind;
use thinpack_resolve::{EntryKind, FileSystem, Format};

const MAX_SYMLINK_HOPS: usize = 40;
/// Disjoint virtual inode namespaces that fit cleanly in IEEE-754 f64 safe integers
/// (`< 2^53`) so both `Float64Array` and `BigInt64Array` stats preserve exact `ino`
/// values (Node's `fs.realpathSync` keys its symlink cache by `dev:ino`).
const SYMLINK_INO_BASE: u64 = 1 << 33;
const DIR_INO_BASE: u64 = 2 << 33;

fn dir_ino(key: &str) -> u64 {
    DIR_INO_BASE | (FxBuildHasher.hash_one(key) & 0xFFFF_FFFF)
}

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

/// Open-addressed hash index mapping a `(&str, BytecodeKind)` pair to a record
/// index inside `Pack.manifest.bytecode`.
#[derive(Debug)]
struct BytecodeIndex {
    /// Stored as `index + 1`; `0` marks an empty slot.
    slots: Box<[u32]>,
    mask: usize,
}

impl BytecodeIndex {
    fn build<'a>(
        len: usize,
        key_at: impl Fn(usize) -> (&'a str, BytecodeKind),
    ) -> Result<Self, usize> {
        if len == 0 {
            return Ok(Self {
                slots: Box::default(),
                mask: 0,
            });
        }
        let capacity = (len.saturating_mul(2)).next_power_of_two().max(4);
        let mask = capacity - 1;
        let mut slots = vec![0u32; capacity].into_boxed_slice();
        for index in 0..len {
            let key = key_at(index);
            let encoded = u32::try_from(index + 1).expect("manifest index fits in u32");
            let mut pos =
                usize::try_from(FxBuildHasher.hash_one((key.0, key.1 as u8)) & (mask as u64))
                    .expect("masked hash fits in usize");
            loop {
                let raw = slots[pos];
                if raw == 0 {
                    slots[pos] = encoded;
                    break;
                }
                if key_at((raw - 1) as usize) == key {
                    return Err(index);
                }
                pos = (pos + 1) & mask;
            }
        }
        Ok(Self { slots, mask })
    }

    fn get<'a>(
        &self,
        path: &str,
        kind: BytecodeKind,
        key_at: impl Fn(usize) -> (&'a str, BytecodeKind),
    ) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mut pos =
            usize::try_from(FxBuildHasher.hash_one((path, kind as u8)) & (self.mask as u64))
                .expect("masked hash fits in usize");
        loop {
            let raw = self.slots[pos];
            if raw == 0 {
                return None;
            }
            let index = (raw - 1) as usize;
            if key_at(index) == (path, kind) {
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
    symlinks: PathIndex,
    children: FxHashMap<Box<str>, Vec<VirtualEntry>>,
    formats: PathIndex,
    bytecode: BytecodeIndex,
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
    blob_range(record.offset, record.length, blob_len)
}

/// Whether the leading bytes of a payload file identify an executable script
/// (`#!`) or native executable binary (ELF or Mach-O).
///
/// The pack manifest stores no POSIX mode bits, so ordinary payload files report
/// `0o644` while scripts and native executables keep `0o755` so platform
/// launchers that check `(stat.mode & 0o111) === 0` before `chmod` do not fail
/// with `EROFS` on the read-only virtual mount.
fn is_executable_header(head: &[u8]) -> bool {
    if head.starts_with(b"#!") || head.starts_with(b"\x7fELF") {
        return true;
    }
    let Some(magic) = head.get(..4) else {
        return false;
    };
    match magic {
        // Mach-O 32/64-bit (native and byte-swapped) and universal fat 64-bit / swapped 32-bit.
        [0xfe, 0xed, 0xfa, 0xce | 0xcf]
        | [0xce | 0xcf, 0xfa, 0xed, 0xfe]
        | [0xbe | 0xbf, 0xba, 0xfe, 0xca]
        | [0xca, 0xfe, 0xba, 0xbf] => true,
        // Mach-O universal 32-bit shares `0xCAFEBABE` with Java `.class` files;
        // Mach-O encodes the slice count (`nfat_arch`, small integer >= 1) in
        // bytes 4..8, whereas Java `.class` puts minor/major class version >= 45.
        [0xca, 0xfe, 0xba, 0xbe] => head.get(4..8).is_some_and(|arch_count| {
            let nfat =
                u32::from_be_bytes([arch_count[0], arch_count[1], arch_count[2], arch_count[3]]);
            (1..=20).contains(&nfat)
        }),
        _ => false,
    }
}

fn bytecode_range(record: &thinpack_pack::BytecodeRecord, blob_len: usize) -> Option<Range<usize>> {
    blob_range(record.offset, record.length, blob_len)
}

fn blob_range(offset: u64, length: u32, blob_len: usize) -> Option<Range<usize>> {
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(length as usize)?;
    (end <= blob_len).then_some(start..end)
}

/// Whether `path` is a strictly canonical POSIX path at or beneath [`ROOT`]
/// (no `.`, `..`, `//`, `\`, or trailing `/`).
fn is_canonical_virtual_path(path: &str) -> bool {
    if path == ROOT {
        return true;
    }
    let Some(rest) = path
        .strip_prefix(ROOT)
        .and_then(|suffix| suffix.strip_prefix('/'))
    else {
        return false;
    };
    !rest.is_empty()
        && !rest.contains('\\')
        && rest
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..")
}

fn register_parent_dirs(children: &mut FxHashMap<Box<str>, Vec<VirtualEntry>>, parent: &Path) {
    let Some(parent_key) = parent.to_str() else {
        return;
    };
    if children.contains_key(parent_key) {
        return;
    }
    children.insert(Box::from(parent_key), Vec::new());
    let mut child = parent;
    while let Some((grandparent, name)) = child.parent().zip(child.file_name()) {
        let (Some(grandparent_key), Some(name)) = (grandparent.to_str(), name.to_str()) else {
            break;
        };
        let entry = VirtualEntry {
            name: name.to_owned(),
            is_dir: true,
            is_symlink: false,
        };
        if let Some(entries) = children.get_mut(grandparent_key) {
            entries.push(entry);
            break;
        }
        children.insert(Box::from(grandparent_key), vec![entry]);
        child = grandparent;
    }
}

fn build_symlink_index(
    pack: &thinpack_pack::Pack,
    files: &PathIndex,
    children: &FxHashMap<Box<str>, Vec<VirtualEntry>>,
) -> Result<PathIndex, thinpack_pack::Error> {
    let mut seen_symlinks = FxHashSet::default();
    for record in &pack.manifest.symlinks {
        if record.path == ROOT || !is_canonical_virtual_path(&record.path) {
            return Err(thinpack_pack::Error::Invalid(format!(
                "{}: symlink paths must be canonical paths strictly under {ROOT}",
                record.path
            )));
        }
        if !is_canonical_virtual_path(&record.target) {
            return Err(thinpack_pack::Error::Invalid(format!(
                "{}: symlink target {} must be a canonical path under {ROOT}",
                record.path, record.target
            )));
        }
        if !seen_symlinks.insert(record.path.as_str()) {
            return Err(thinpack_pack::Error::Invalid(format!(
                "{}: duplicate symlink path",
                record.path
            )));
        }
        if files
            .get(&record.path, |index| {
                pack.manifest.files[index].path.as_str()
            })
            .is_some()
            || children.contains_key(record.path.as_str())
        {
            return Err(thinpack_pack::Error::Invalid(format!(
                "{}: symlink collides with a packed file or directory",
                record.path
            )));
        }
    }
    Ok(PathIndex::build(pack.manifest.symlinks.len(), |index| {
        pack.manifest.symlinks[index].path.as_str()
    }))
}

fn validate_and_index_symlinks(
    pack: &thinpack_pack::Pack,
    files: &PathIndex,
    children: &mut FxHashMap<Box<str>, Vec<VirtualEntry>>,
) -> Result<PathIndex, thinpack_pack::Error> {
    let symlinks = build_symlink_index(pack, files, children)?;

    for record in &pack.manifest.symlinks {
        let path = Path::new(&record.path);
        let Some(parent) = path.parent() else {
            continue;
        };
        for ancestor in parent.ancestors() {
            let Some(ancestor_str) = ancestor.to_str() else {
                break;
            };
            if !is_virtual_path(ancestor_str) {
                break;
            }
            if files
                .get(ancestor_str, |index| {
                    pack.manifest.files[index].path.as_str()
                })
                .is_some()
                || symlinks
                    .get(ancestor_str, |index| {
                        pack.manifest.symlinks[index].path.as_str()
                    })
                    .is_some()
            {
                return Err(thinpack_pack::Error::Invalid(format!(
                    "{}: symlink ancestor {ancestor_str} collides with a packed file or symlink",
                    record.path
                )));
            }
        }
        register_parent_dirs(children, parent);
    }

    for record in &pack.manifest.symlinks {
        let mut target = record.target.as_str();
        let mut hops = 0usize;
        while let Some(index) = symlinks.get(target, |i| pack.manifest.symlinks[i].path.as_str()) {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return Err(thinpack_pack::Error::Invalid(format!(
                    "{}: symlink target forms a loop",
                    record.path
                )));
            }
            target = pack.manifest.symlinks[index].target.as_str();
        }
        let is_dir = if files
            .get(target, |index| pack.manifest.files[index].path.as_str())
            .is_some()
        {
            false
        } else if children.contains_key(target) {
            true
        } else {
            return Err(thinpack_pack::Error::Invalid(format!(
                "{}: symlink target {target} does not exist in the payload",
                record.path
            )));
        };
        let path = Path::new(&record.path);
        if let Some((parent, name)) = path.parent().zip(path.file_name())
            && let (Some(parent_key), Some(name)) = (parent.to_str(), name.to_str())
            && let Some(entries) = children.get_mut(parent_key)
        {
            entries.push(VirtualEntry {
                name: name.to_owned(),
                is_dir,
                is_symlink: true,
            });
        }
    }

    Ok(symlinks)
}

fn validate_and_index_bytecode(
    pack: &thinpack_pack::Pack,
    files: &PathIndex,
    root: &Path,
    blob_len: usize,
) -> Result<BytecodeIndex, thinpack_pack::Error> {
    for record in &pack.manifest.bytecode {
        if !Path::new(&record.path).starts_with(root)
            || files
                .get(&record.path, |index| {
                    pack.manifest.files[index].path.as_str()
                })
                .is_none()
        {
            return Err(thinpack_pack::Error::Invalid(format!(
                "{}: bytecode record does not name a packed file",
                record.path
            )));
        }
        if bytecode_range(record, blob_len).is_none() {
            return Err(thinpack_pack::Error::Invalid(format!(
                "{}: bytecode missing from the payload blob",
                record.path
            )));
        }
    }
    BytecodeIndex::build(pack.manifest.bytecode.len(), |index| {
        let record = &pack.manifest.bytecode[index];
        (record.path.as_str(), record.kind)
    })
    .map_err(|duplicate| {
        thinpack_pack::Error::Invalid(format!(
            "{}: duplicate bytecode record",
            pack.manifest.bytecode[duplicate].path
        ))
    })
}

impl Vfs {
    /// Builds a virtual file system that indexes the shared payload in place.
    ///
    /// File records become ranges into the payload blob, so the runtime, its
    /// workers and its hook isolate share the underlying bytes.
    ///
    /// # Errors
    ///
    /// Returns [`thinpack_pack::Error::Invalid`] when a file, symlink, or format
    /// record in the manifest lives outside `/__thinpack__`, collides, loops, or
    /// is missing from the payload blob.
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
                    is_symlink: false,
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

        let files = PathIndex::build(pack.manifest.files.len(), |index| {
            pack.manifest.files[index].path.as_str()
        });
        let symlinks = validate_and_index_symlinks(&pack, &files, &mut children)?;

        for entries in children.values_mut() {
            let is_strictly_sorted = entries.windows(2).all(|pair| pair[0].name < pair[1].name);
            if !is_strictly_sorted {
                entries.sort_unstable_by(|a, b| a.name.cmp(&b.name).then(b.is_dir.cmp(&a.is_dir)));
                entries.dedup_by(|later, earlier| later.name == earlier.name);
            }
        }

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
        let bytecode = validate_and_index_bytecode(&pack, &files, root, blob_len)?;

        Ok(Self {
            payload: pack,
            files,
            symlinks,
            children,
            formats,
            bytecode,
        })
    }

    /// Whether the packed manifest enables on-disk `.qbc` bytecode caching by default.
    #[must_use]
    pub fn bytecode_cache_enabled(&self) -> bool {
        self.payload.manifest.bytecode_cache
    }

    /// Returns precompiled `QuickJS` bytecode embedded in the payload for `path`,
    /// matching canonical path and kind exactly so baked bytecode filenames never
    /// alias across symbolic links.
    #[must_use]
    pub fn read_bytecode(&self, path: &str, kind: BytecodeKind) -> Option<Cow<'_, [u8]>> {
        let index = self.bytecode.get(path, kind, |i| {
            let record = &self.payload.manifest.bytecode[i];
            (record.path.as_str(), record.kind)
        })?;
        let record = &self.payload.manifest.bytecode[index];
        let range = bytecode_range(record, self.payload.blob_len())?;
        self.payload.read_range(range)
    }

    /// Resolves symbolic links in `path` within the virtual file system.
    #[must_use]
    pub fn realpath(&self, path: &str) -> Option<String> {
        let key = self.key(Path::new(path))?;
        (self.file_record(&key).is_some() || self.children.contains_key(key.as_ref()))
            .then(|| key.into_owned())
    }

    /// Returns the target of the symbolic link at `path`, without following the
    /// final link itself.
    #[must_use]
    pub fn readlink(&self, path: &str) -> Option<&str> {
        self.lookup_symlink_nofollow(path).map(|(_, target)| target)
    }

    fn file_entry(&self, key: &str) -> Option<(usize, &thinpack_pack::FileRecord)> {
        let index = self
            .files
            .get(key, |i| self.payload.manifest.files[i].path.as_str())?;
        Some((index, &self.payload.manifest.files[index]))
    }

    fn file_record(&self, key: &str) -> Option<&thinpack_pack::FileRecord> {
        self.file_entry(key).map(|(_, record)| record)
    }

    fn symlink_entry(&self, key: &str) -> Option<(usize, &str)> {
        let index = self
            .symlinks
            .get(key, |i| self.payload.manifest.symlinks[i].path.as_str())?;
        Some((index, self.payload.manifest.symlinks[index].target.as_str()))
    }

    fn symlink_target(&self, key: &str) -> Option<&str> {
        self.symlink_entry(key).map(|(_, target)| target)
    }

    fn lookup_symlink_nofollow(&self, path: &str) -> Option<(usize, &str)> {
        if self.payload.manifest.symlinks.is_empty()
            || path.ends_with('/')
            || path.ends_with("/.")
            || (cfg!(windows) && (path.ends_with('\\') || path.ends_with("\\.")))
        {
            return None;
        }
        let is_canonical = !path.contains("..")
            && !path.contains("//")
            && !path.contains("/./")
            && (!cfg!(windows) || !path.contains('\\'));
        if is_canonical && let Some(entry) = self.symlink_entry(path) {
            return Some(entry);
        }
        let key = self.walk_virtual_path(Path::new(path), false)?;
        self.symlink_entry(key.as_ref())
    }

    fn follow_symlink_chain<'a>(&'a self, path: &str) -> Option<&'a str> {
        let mut target = self.symlink_target(path)?;
        let mut hops = 1usize;
        while let Some(next) = self.symlink_target(target) {
            hops += 1;
            if hops > MAX_SYMLINK_HOPS {
                return None;
            }
            target = next;
        }
        Some(target)
    }

    fn walk_virtual_path(&self, path: &Path, follow_final: bool) -> Option<Cow<'_, str>> {
        if path == Path::new("/") {
            return Some(Cow::Borrowed("/"));
        }
        let mut resolved = String::from(ROOT);
        let mut segments = path.strip_prefix(ROOT).ok()?.components().peekable();
        let mut hops = 0usize;
        while let Some(segment) = segments.next() {
            let has_more = segments.peek().is_some();
            match segment {
                Component::CurDir => {}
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
                    if has_more || follow_final {
                        while let Some(target) = self.symlink_target(&resolved) {
                            hops += 1;
                            if hops > MAX_SYMLINK_HOPS {
                                return None;
                            }
                            resolved.clear();
                            resolved.push_str(target);
                        }
                    }
                    // A segment with more path behind it must be a directory;
                    // nothing below a file or an unpacked directory exists.
                    if has_more && !self.children.contains_key(resolved.as_str()) {
                        return None;
                    }
                }
                Component::Prefix(_) | Component::RootDir => return None,
            }
        }
        Some(Cow::Owned(resolved))
    }

    /// The payload key for a path handed to `fs`.
    ///
    /// Packed paths arrive exactly as the manifest recorded them, so a canonical
    /// path without symlinks is its own key, borrowed, and costs no allocation.
    /// Paths with `..` or virtual symbolic links are resolved the way a POSIX
    /// file system resolves them: left-to-right while walking. A parent segment
    /// only cancels the directory the walk entered, so `/__thinpack__/lib/../data.txt`
    /// names `/__thinpack__/data.txt`, while `/__thinpack__/missing/../data.txt`
    /// names nothing, because the payload holds no `missing` directory to enter.
    /// A path that leaves the mount is not resolved either; only the payload is walked.
    fn key<'a>(&'a self, path: &'a Path) -> Option<Cow<'a, str>> {
        let text = path.to_str()?;
        let has_symlinks = !self.payload.manifest.symlinks.is_empty();
        // Fast path: already-canonical POSIX paths need no allocation.
        let is_canonical = text == "/"
            || (!text.contains("..")
                && !text.contains("//")
                && !text.contains("/./")
                && !text.ends_with("/.")
                && !text.ends_with('/')
                && (!cfg!(windows) || !text.contains('\\')));
        if is_canonical {
            if !has_symlinks
                || text == "/"
                || self.file_record(text).is_some()
                || self.children.contains_key(text)
            {
                return Some(Cow::Borrowed(text));
            }
            if let Some(target) = self.follow_symlink_chain(text) {
                return Some(Cow::Borrowed(target));
            }
        }

        if !has_symlinks
            && !path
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

        self.walk_virtual_path(path, true)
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

    fn read_bytecode(&self, path: &str, kind: BytecodeKind) -> Option<Cow<'_, [u8]>> {
        Self::read_bytecode(self, path, kind)
    }

    fn stat(&self, path: &str) -> Option<VirtualStat> {
        let key = self.key(Path::new(path))?;
        if let Some((index, record)) = self.file_entry(&key) {
            return Some(VirtualStat {
                len: u64::from(record.length),
                is_file: true,
                is_dir: false,
                is_symlink: false,
                ino: 1 + index as u64,
            });
        }
        self.children
            .contains_key(key.as_ref())
            .then(|| VirtualStat {
                len: 0,
                is_file: false,
                is_dir: true,
                is_symlink: false,
                ino: dir_ino(key.as_ref()),
            })
    }

    fn is_executable(&self, path: &str) -> bool {
        let Some(key) = self.key(Path::new(path)) else {
            return false;
        };
        let Some(record) = self.file_record(&key) else {
            return false;
        };
        let Some(range) = file_range(record, self.payload.blob_len()) else {
            return false;
        };
        let head_end = range.start + (range.end - range.start).min(8);
        self.payload
            .read_range(range.start..head_end)
            .is_some_and(|head| is_executable_header(&head))
    }

    fn lstat(&self, path: &str) -> Option<VirtualStat> {
        if let Some((index, target)) = self.lookup_symlink_nofollow(path) {
            return Some(VirtualStat {
                len: u64::try_from(target.len()).unwrap_or(u64::MAX),
                is_file: false,
                is_dir: false,
                is_symlink: true,
                ino: SYMLINK_INO_BASE + 1 + index as u64,
            });
        }
        self.stat(path)
    }

    fn readlink(&self, path: &str) -> Option<&str> {
        Self::readlink(self, path)
    }

    fn realpath(&self, path: &str) -> Option<String> {
        Self::realpath(self, path)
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

    fn is_symlink(&self, path: &Path) -> bool {
        path.to_str()
            .is_some_and(|text| self.readlink(text).is_some())
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        let Some(text) = path.to_str() else {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        };
        if let Some(target) = self.readlink(text) {
            return Ok(PathBuf::from(target));
        }
        if self.entry_kind(path) == EntryKind::Missing {
            Err(io::Error::from(io::ErrorKind::NotFound))
        } else {
            Err(io::Error::from(io::ErrorKind::InvalidInput))
        }
    }

    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        let Some(key) = self.key(path) else {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        };
        if self.file_record(&key).is_some() || self.children.contains_key(key.as_ref()) {
            Ok(PathBuf::from(key.as_ref()))
        } else {
            Err(io::Error::from(io::ErrorKind::NotFound))
        }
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
        build_pack_with_symlinks(files, formats, &[])
    }

    fn build_pack_with_symlinks(
        files: &[(&str, &[u8])],
        formats: &[(&str, Format)],
        symlinks: &[(&str, &str)],
    ) -> Arc<thinpack_pack::Pack> {
        build_pack_full(files, formats, symlinks, &[])
    }

    fn build_pack_full(
        files: &[(&str, &[u8])],
        formats: &[(&str, Format)],
        symlinks: &[(&str, &str)],
        bytecode: &[(&str, BytecodeKind, &[u8])],
    ) -> Arc<thinpack_pack::Pack> {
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
        let mut flags = 1u8;
        if !symlinks.is_empty() {
            flags |= 1 << 1;
        }
        if !bytecode.is_empty() {
            flags |= 1 << 2;
        }
        manifest.push(flags);
        if !symlinks.is_empty() {
            manifest.extend_from_slice(&u32::try_from(symlinks.len()).unwrap().to_le_bytes());
            for (path, target) in symlinks {
                push_str(&mut manifest, path);
                push_str(&mut manifest, target);
            }
        }
        if !bytecode.is_empty() {
            manifest.extend_from_slice(&u32::try_from(bytecode.len()).unwrap().to_le_bytes());
            for (path, kind, bytes) in bytecode {
                let offset = blob.len() as u64;
                let len = u32::try_from(bytes.len()).unwrap();
                blob.extend_from_slice(bytes);
                push_str(&mut manifest, path);
                manifest.push(*kind as u8);
                manifest.extend_from_slice(&offset.to_le_bytes());
                manifest.extend_from_slice(&len.to_le_bytes());
            }
        }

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

    #[test]
    fn resolves_virtual_symlinks_posix_parent_segments_and_metadata() {
        let pack = build_pack_with_symlinks(
            &[
                ("/__thinpack__/main.js", b"main"),
                (
                    "/__thinpack__/node_modules/.pnpm/shared@1.0.0/node_modules/shared/index.js",
                    b"shared-body",
                ),
                (
                    "/__thinpack__/node_modules/.pnpm/shared@1.0.0/node_modules/sibling.txt",
                    b"sibling",
                ),
                ("/__thinpack__/real/target.js", b"export const x = 1;"),
            ],
            &[("/__thinpack__/real/target.js", Format::Esm)],
            &[
                (
                    "/__thinpack__/node_modules/shared",
                    "/__thinpack__/node_modules/.pnpm/shared@1.0.0/node_modules/shared",
                ),
                ("/__thinpack__/link.js", "/__thinpack__/real/target.js"),
                ("/__thinpack__/chain.js", "/__thinpack__/link.js"),
            ],
        );
        let vfs = Vfs::from_shared(pack).unwrap();

        let canonical_shared =
            "/__thinpack__/node_modules/.pnpm/shared@1.0.0/node_modules/shared/index.js";
        assert_eq!(
            vfs.realpath("/__thinpack__/node_modules/shared/index.js")
                .as_deref(),
            Some(canonical_shared)
        );
        assert_eq!(
            FileSystem::realpath(&vfs, Path::new("/__thinpack__/chain.js")).unwrap(),
            PathBuf::from("/__thinpack__/real/target.js")
        );
        // `..` after a symlink cancels the symlink target's last segment (POSIX semantics).
        assert_eq!(
            VirtualFiles::read(&vfs, "/__thinpack__/node_modules/shared/../sibling.txt").as_deref(),
            Some(&b"sibling"[..])
        );
        assert!(matches!(
            FileSystem::read_cow(
                &vfs,
                Path::new("/__thinpack__/node_modules/shared/index.js")
            ),
            Ok(Cow::Borrowed(b"shared-body"))
        ));
        assert_eq!(
            vfs.format_override(Path::new("/__thinpack__/link.js")),
            Some(Format::Esm)
        );
        assert!(vfs.is_symlink(Path::new("/__thinpack__/node_modules/shared")));
        assert!(!vfs.is_symlink(Path::new("/__thinpack__/node_modules/shared/")));
        assert!(!vfs.is_symlink(Path::new("/__thinpack__/real/target.js")));
        assert_eq!(
            vfs.readlink("/__thinpack__/chain.js"),
            Some("/__thinpack__/link.js")
        );
        assert_eq!(vfs.readlink("/__thinpack__/link.js/."), None);
        assert_eq!(
            entry_pairs(&vfs, "/__thinpack__/node_modules"),
            vec![(".pnpm".to_owned(), true), ("shared".to_owned(), true)]
        );
        let nm_entries = vfs.entries("/__thinpack__/node_modules").unwrap();
        assert!(!nm_entries[0].is_symlink);
        assert!(nm_entries[1].is_symlink);

        // VirtualFiles lstat/stat/readlink/realpath and distinct virtual inodes.
        let chain_lstat = VirtualFiles::lstat(&vfs, "/__thinpack__/chain.js").unwrap();
        let link_lstat = VirtualFiles::lstat(&vfs, "/__thinpack__/link.js").unwrap();
        let chain_followed = VirtualFiles::stat(&vfs, "/__thinpack__/chain.js").unwrap();
        let target_stat = VirtualFiles::stat(&vfs, "/__thinpack__/real/target.js").unwrap();
        assert!(chain_lstat.is_symlink && !chain_lstat.is_file && !chain_lstat.is_dir);
        assert_eq!(chain_lstat.len, "/__thinpack__/link.js".len() as u64);
        assert!(link_lstat.is_symlink);
        assert_ne!(chain_lstat.ino, link_lstat.ino);
        assert_ne!(chain_lstat.ino, 0);
        assert_ne!(link_lstat.ino, 0);
        assert!(chain_followed.is_file && !chain_followed.is_symlink);
        assert_eq!(chain_followed.ino, target_stat.ino);
        assert_eq!(chain_followed.len, target_stat.len);

        let dir_link_lstat =
            VirtualFiles::lstat(&vfs, "/__thinpack__/node_modules/shared").unwrap();
        assert!(dir_link_lstat.is_symlink && !dir_link_lstat.is_dir);
        let dir_link_slash =
            VirtualFiles::lstat(&vfs, "/__thinpack__/node_modules/shared/").unwrap();
        assert!(dir_link_slash.is_dir && !dir_link_slash.is_symlink);

        assert_eq!(
            VirtualFiles::readlink(&vfs, "/__thinpack__/chain.js"),
            Some("/__thinpack__/link.js")
        );
        assert_eq!(
            VirtualFiles::realpath(&vfs, "/__thinpack__/chain.js").as_deref(),
            Some("/__thinpack__/real/target.js")
        );
    }

    #[test]
    fn rejects_invalid_colliding_dangling_and_cyclic_symlinks() {
        let base_files: &[(&str, &[u8])] = &[
            ("/__thinpack__/main.js", b"main"),
            ("/__thinpack__/dir/a.js", b"a"),
        ];
        for (label, symlinks) in [
            (
                "escaping link path",
                &[("/etc/link", "/__thinpack__/main.js")][..],
            ),
            (
                "escaping target",
                &[("/__thinpack__/link", "/etc/passwd")][..],
            ),
            (
                "non-canonical parent segment",
                &[("/__thinpack__/dir/../link", "/__thinpack__/main.js")][..],
            ),
            (
                "root as link path",
                &[("/__thinpack__", "/__thinpack__/dir")][..],
            ),
            (
                "duplicate link path",
                &[
                    ("/__thinpack__/dup", "/__thinpack__/main.js"),
                    ("/__thinpack__/dup", "/__thinpack__/dir"),
                ][..],
            ),
            (
                "collides with packed file",
                &[("/__thinpack__/main.js", "/__thinpack__/dir/a.js")][..],
            ),
            (
                "collides with packed dir",
                &[("/__thinpack__/dir", "/__thinpack__/main.js")][..],
            ),
            (
                "ancestor collides with symlink",
                &[
                    ("/__thinpack__/s", "/__thinpack__/dir"),
                    ("/__thinpack__/s/child", "/__thinpack__/main.js"),
                ][..],
            ),
            (
                "dangling target",
                &[("/__thinpack__/link", "/__thinpack__/missing.js")][..],
            ),
            (
                "cyclic symlink loop",
                &[
                    ("/__thinpack__/a", "/__thinpack__/b"),
                    ("/__thinpack__/b", "/__thinpack__/a"),
                ][..],
            ),
        ] {
            let pack = build_pack_with_symlinks(base_files, &[], symlinks);
            assert!(
                Vfs::from_shared(pack).is_err(),
                "{label} must be rejected by Vfs::from_shared"
            );
        }
    }

    #[test]
    fn indexes_and_validates_embedded_bytecode_records() {
        let pack = build_pack_full(
            &[
                ("/__thinpack__/main.cjs", b"module.exports = 1;"),
                ("/__thinpack__/mod.mjs", b"export const x = 2;"),
            ],
            &[],
            &[("/__thinpack__/link.cjs", "/__thinpack__/main.cjs")],
            &[
                ("/__thinpack__/main.cjs", BytecodeKind::Script, b"cjs-qbc"),
                ("/__thinpack__/mod.mjs", BytecodeKind::Module, b"esm-qbc"),
            ],
        );
        let vfs = Vfs::from_shared(pack).unwrap();
        assert_eq!(
            vfs.read_bytecode("/__thinpack__/main.cjs", BytecodeKind::Script)
                .as_deref(),
            Some(&b"cjs-qbc"[..])
        );
        assert_eq!(
            VirtualFiles::read_bytecode(&vfs, "/__thinpack__/mod.mjs", BytecodeKind::Module)
                .as_deref(),
            Some(&b"esm-qbc"[..])
        );
        // Kind mismatch, missing file, and symlink alias must all return None.
        assert!(
            vfs.read_bytecode("/__thinpack__/main.cjs", BytecodeKind::Module)
                .is_none()
        );
        assert!(
            vfs.read_bytecode("/__thinpack__/missing.cjs", BytecodeKind::Script)
                .is_none()
        );
        assert!(
            vfs.read_bytecode("/__thinpack__/link.cjs", BytecodeKind::Script)
                .is_none()
        );

        // Non-existent file path and duplicate (path, kind) must be rejected.
        let missing_file = build_pack_full(
            &[("/__thinpack__/main.cjs", b"1")],
            &[],
            &[],
            &[("/__thinpack__/ghost.cjs", BytecodeKind::Script, b"bc")],
        );
        assert!(Vfs::from_shared(missing_file).is_err());

        let duplicate = build_pack_full(
            &[("/__thinpack__/main.cjs", b"1")],
            &[],
            &[],
            &[
                ("/__thinpack__/main.cjs", BytecodeKind::Script, b"a"),
                ("/__thinpack__/main.cjs", BytecodeKind::Script, b"b"),
            ],
        );
        assert!(Vfs::from_shared(duplicate).is_err());
    }

    #[test]
    fn classifies_executable_and_regular_virtual_files() {
        let pack = build_pack_with_symlinks(
            &[
                ("/__thinpack__/main.js", b"console.log('hi');\n"),
                ("/__thinpack__/empty.txt", b""),
                ("/__thinpack__/bin/sh-tool", b"#!/bin/sh\necho ok\n"),
                ("/__thinpack__/bin/elf-tool", b"\x7fELF\x02\x01\x01\x00"),
                (
                    "/__thinpack__/bin/macho-tool",
                    b"\xcf\xfa\xed\xfe\x0c\x00\x00\x01",
                ),
                (
                    "/__thinpack__/bin/fat-tool",
                    b"\xca\xfe\xba\xbe\x00\x00\x00\x02",
                ),
                // Java `.class` has magic 0xCAFEBABE + minor=0, major=52 (0x00000034).
                (
                    "/__thinpack__/Foo.class",
                    b"\xca\xfe\xba\xbe\x00\x00\x00\x34",
                ),
            ],
            &[],
            &[
                ("/__thinpack__/link-tool", "/__thinpack__/bin/sh-tool"),
                ("/__thinpack__/link-js", "/__thinpack__/main.js"),
            ],
        );
        let vfs = Vfs::from_shared(pack).unwrap();
        assert!(!VirtualFiles::is_executable(&vfs, "/__thinpack__/main.js"));
        assert!(!VirtualFiles::is_executable(
            &vfs,
            "/__thinpack__/empty.txt"
        ));
        assert!(!VirtualFiles::is_executable(
            &vfs,
            "/__thinpack__/Foo.class"
        ));
        assert!(!VirtualFiles::is_executable(&vfs, "/__thinpack__/bin"));
        assert!(!VirtualFiles::is_executable(&vfs, "/__thinpack__/missing"));
        assert!(VirtualFiles::is_executable(
            &vfs,
            "/__thinpack__/bin/sh-tool"
        ));
        assert!(VirtualFiles::is_executable(
            &vfs,
            "/__thinpack__/bin/elf-tool"
        ));
        assert!(VirtualFiles::is_executable(
            &vfs,
            "/__thinpack__/bin/macho-tool"
        ));
        assert!(VirtualFiles::is_executable(
            &vfs,
            "/__thinpack__/bin/fat-tool"
        ));
        assert!(VirtualFiles::is_executable(&vfs, "/__thinpack__/link-tool"));
        assert!(!VirtualFiles::is_executable(&vfs, "/__thinpack__/link-js"));
    }
}
