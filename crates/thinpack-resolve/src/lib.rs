mod package;

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use package::{ExportValue, Live, ManifestCache, PackageJson, Pass, SubpathResolution};
use rustc_hash::FxHashMap;

pub use package::{is_optional_dependency, package_name};

/// The virtual root a packed payload is mounted at at run time.
///
/// Uses a collision-resistant namespace rather than `/app` so packed binaries
/// running inside container working directories (such as `WORKDIR /app`) do not
/// shadow host files.
pub const VIRTUAL_ROOT: &str = "/__thinpack__";

/// The single path segment naming [`VIRTUAL_ROOT`] without its leading `/`.
pub const VIRTUAL_ROOT_SEGMENT: &str = "__thinpack__";

/// The directory segment under [`VIRTUAL_ROOT`] that mounts canonical targets
/// reached through symbolic links pointing outside the project root.
pub const EXTERNAL_MOUNT_SEGMENT: &str = ".thinpack-external";

const _: () = {
    let root = VIRTUAL_ROOT.as_bytes();
    let seg = VIRTUAL_ROOT_SEGMENT.as_bytes();
    assert!(root.len() == seg.len() + 1);
    assert!(root[0] == b'/');
    let mut i = 0;
    while i < seg.len() {
        assert!(root[i + 1] == seg[i]);
        i += 1;
    }
};

/// Classification of a file-system path returned by a single metadata probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Missing,
}

pub trait FileSystem: Sync {
    fn is_file(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;

    /// Whether `path` is a symbolic link rather than a regular entry. Analysis
    /// walks that inspect files skip links so a link loop or a linked host tree
    /// never enters the payload.
    fn is_symlink(&self, _path: &Path) -> bool {
        false
    }

    /// Reads the target stored inside a symbolic link without following further
    /// links.
    ///
    /// # Errors
    ///
    /// Returns [`io::ErrorKind::Unsupported`] when this file system does not
    /// support symbolic links, or the underlying OS error when `path` is not a
    /// link.
    fn read_link(&self, _path: &Path) -> io::Result<PathBuf> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symbolic links are not supported by this file system",
        ))
    }

    /// Resolves all symbolic links in `path` and returns its canonical path,
    /// matching Node.js's default module resolution (without
    /// `--preserve-symlinks`).
    ///
    /// File systems without symbolic links inherit this default implementation,
    /// which returns `Ok(normalize(path))`.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when `path` does not exist or a
    /// symbolic link cannot be resolved.
    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        Ok(normalize(path))
    }

    /// Classifies `path` as a file, directory, or neither. Implementors backed
    /// by OS metadata or an in-memory index can answer in one lookup.
    fn entry_kind(&self, path: &Path) -> EntryKind {
        if self.is_file(path) {
            EntryKind::File
        } else if self.is_dir(path) {
            EntryKind::Dir
        } else {
            EntryKind::Missing
        }
    }

    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the path cannot be read.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

    /// Reads `path`, borrowing from an in-memory backing store when supported
    /// so runtime callers avoid copying packed files.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the path cannot be read.
    fn read_cow(&self, path: &Path) -> io::Result<Cow<'_, [u8]>> {
        self.read(path).map(Cow::Owned)
    }

    /// The direct children of `path`, as paths rooted the same way as `path`.
    /// Order is unspecified.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the directory cannot be read.
    fn read_dir(&self, _path: &Path) -> io::Result<Vec<PathBuf>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "directory listing is not supported by this file system",
        ))
    }

    /// The module format recorded in the payload for this file, when packing
    /// detected one (a typeless `.js` written as an ES module).
    fn format_override(&self, _path: &Path) -> Option<Format> {
        None
    }

    /// Custom `exports`/`imports` conditions recorded in the payload.
    fn custom_conditions(&self) -> &[String] {
        &[]
    }
}

impl<T: FileSystem + ?Sized> FileSystem for &T {
    fn is_file(&self, path: &Path) -> bool {
        (*self).is_file(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        (*self).is_dir(path)
    }

    fn is_symlink(&self, path: &Path) -> bool {
        (*self).is_symlink(path)
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        (*self).read_link(path)
    }

    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        (*self).realpath(path)
    }

    fn entry_kind(&self, path: &Path) -> EntryKind {
        (*self).entry_kind(path)
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        (*self).read(path)
    }

    fn read_cow(&self, path: &Path) -> io::Result<Cow<'_, [u8]>> {
        (*self).read_cow(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        (*self).read_dir(path)
    }

    fn format_override(&self, path: &Path) -> Option<Format> {
        (*self).format_override(path)
    }

    fn custom_conditions(&self) -> &[String] {
        (*self).custom_conditions()
    }
}

/// Maximum number of symbolic link hops followed before reporting a loop.
const MAX_SYMLINK_HOPS: usize = 40;

#[derive(Debug)]
pub struct HostFs;

impl FileSystem for HostFs {
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn is_symlink(&self, path: &Path) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        #[cfg(windows)]
        {
            std::fs::read_link(path).map(strip_windows_verbatim_prefix)
        }
        #[cfg(not(windows))]
        {
            std::fs::read_link(path)
        }
    }

    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        #[cfg(windows)]
        {
            realpath_host_walk(path)
        }
        #[cfg(not(windows))]
        {
            std::fs::canonicalize(path)
        }
    }

    fn entry_kind(&self, path: &Path) -> EntryKind {
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => EntryKind::File,
            Ok(meta) if meta.is_dir() => EntryKind::Dir,
            _ => EntryKind::Missing,
        }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn read_dir(&self, path: &Path) -> io::Result<Vec<PathBuf>> {
        std::fs::read_dir(path)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect()
    }
}

/// A resolver bound to one file system for a single build pass.
///
/// [`Resolver::new`] keeps parsed package manifests for the lifetime of the
/// resolver and records every manifest whose bytes it read, so analysis carries
/// exactly those files in the payload. Runtime entry points resolve through an
/// internal pass that reads the live file system on every call and carries no
/// persistent cache.
pub struct Resolver<'a> {
    fs: &'a dyn FileSystem,
    manifests: ManifestCache,
    entries: RwLock<FxHashMap<PathBuf, EntryKind>>,
    realpaths: RwLock<FxHashMap<PathBuf, Option<PathBuf>>>,
    symlinks: RwLock<BTreeMap<PathBuf, PathBuf>>,
}

impl fmt::Debug for Resolver<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Resolver")
            .field("manifests", &self.manifests)
            .finish_non_exhaustive()
    }
}

impl<'a> Resolver<'a> {
    /// Creates the per-pass resolver used by analysis and packing.
    #[must_use]
    pub fn new(fs: &'a dyn FileSystem) -> Self {
        Self {
            fs,
            manifests: ManifestCache::default(),
            entries: RwLock::default(),
            realpaths: RwLock::default(),
            symlinks: RwLock::default(),
        }
    }

    /// The `package.json` paths this resolver read, in path order.
    #[must_use]
    pub fn manifests(&self) -> BTreeSet<PathBuf> {
        self.manifests.manifests()
    }

    /// Symbolic links traversed by this resolver, mapping each link path (with
    /// a canonical parent directory) to its canonical target path.
    #[must_use]
    pub fn symlinks(&self) -> BTreeMap<PathBuf, PathBuf> {
        self.symlinks
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The original bytes of every `package.json` this resolver read.
    #[must_use]
    pub fn into_manifest_contents(self) -> BTreeMap<PathBuf, Vec<u8>> {
        self.manifests.into_contents()
    }

    /// Reads the raw bytes of a package manifest through this pass's cache,
    /// sharing the cached byte slice without copying on repeated lookups.
    ///
    /// # Errors
    ///
    /// Returns the I/O error when an existing manifest cannot be read. A
    /// malformed manifest still yields its bytes; parsing it stays the caller's
    /// concern.
    pub fn manifest_bytes_arc(&self, manifest: &Path) -> Result<Option<Arc<[u8]>>, Error> {
        self.manifests.bytes_arc(manifest, self)
    }

    fn entry_kind(&self, path: &Path) -> EntryKind {
        if let Some(&kind) = self.entries.read().unwrap().get(path) {
            return kind;
        }
        let kind = self.fs.entry_kind(path);
        *self
            .entries
            .write()
            .unwrap()
            .entry(path.to_path_buf())
            .or_insert(kind)
    }

    /// Checks whether `path` is a file, reusing this pass's file-system probes.
    #[must_use]
    pub fn is_file(&self, path: &Path) -> bool {
        self.entry_kind(path) == EntryKind::File
    }

    /// Checks whether `path` is a directory, reusing this pass's file-system probes.
    #[must_use]
    pub fn is_dir(&self, path: &Path) -> bool {
        self.entry_kind(path) == EntryKind::Dir
    }

    /// Resolves symbolic links in `path`, caching the canonical result and
    /// recording each symbolic link component traversed along the way.
    ///
    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when `path` cannot be resolved.
    pub fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        let has_parent_dir = path
            .components()
            .any(|component| component == Component::ParentDir);
        let lookup = if has_parent_dir {
            Cow::Borrowed(path)
        } else {
            Cow::Owned(normalize(path))
        };
        if let Some(cached) = self
            .realpaths
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(lookup.as_ref())
        {
            return cached
                .clone()
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound));
        }
        match self.fs.realpath(lookup.as_ref()) {
            Ok(canonical) => {
                let canonical = normalize(&canonical);
                if has_parent_dir || canonical != lookup.as_ref() {
                    self.record_symlinks_along(lookup.as_ref());
                }
                let mut map = self
                    .realpaths
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                map.entry(lookup.into_owned())
                    .or_insert_with(|| Some(canonical.clone()));
                map.entry(canonical.clone())
                    .or_insert_with(|| Some(canonical.clone()));
                Ok(canonical)
            }
            Err(error) => {
                if error.kind() == io::ErrorKind::NotFound {
                    self.realpaths
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .entry(lookup.into_owned())
                        .or_insert(None);
                }
                Err(error)
            }
        }
    }

    fn record_symlinks_along(&self, path: &Path) {
        let mut current = PathBuf::new();
        let mut remaining: VecDeque<OsString> = VecDeque::new();
        for component in path.components() {
            match component {
                Component::Prefix(prefix) => current.push(prefix.as_os_str()),
                Component::RootDir => current.push(component.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir => remaining.push_back(OsString::from("..")),
                Component::Normal(part) => remaining.push_back(part.to_os_string()),
            }
        }

        let mut hops = 0usize;
        while let Some(part) = remaining.pop_front() {
            if part == ".." {
                current.pop();
                continue;
            }
            current.push(&part);
            if self.fs.is_symlink(&current) {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    break;
                }
                let Ok(target) = self.fs.realpath(&current) else {
                    break;
                };
                let target = normalize(&target);
                self.symlinks
                    .write()
                    .unwrap()
                    .insert(current.clone(), target.clone());
                current = target;
            }
        }
    }

    /// Resolves `specifier` from `parent` using `require` conditions and this
    /// pass's manifest and stat caches.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when the specifier cannot be resolved, and
    /// the parse, export-map and I/O errors reported by the walked
    /// `package.json` manifests.
    pub fn resolve_path(&self, specifier: &str, parent: &Path) -> Result<PathBuf, Error> {
        self.resolve_path_with_conditions(specifier, parent, Conditions::require())
    }

    /// Resolves `specifier` from `parent` with explicit package conditions
    /// through this pass's manifest and stat caches.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::resolve_path`].
    pub fn resolve_path_with_conditions(
        &self,
        specifier: &str,
        parent: &Path,
        conditions: Conditions<'_>,
    ) -> Result<PathBuf, Error> {
        self.resolve_path_traced(specifier, parent, conditions)
            .map(|(path, _)| path)
    }

    /// Resolves `specifier` from `parent` with explicit package conditions,
    /// returning both the canonical path and whether resolution traversed a
    /// symbolic link.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::resolve_path`].
    pub fn resolve_path_traced(
        &self,
        specifier: &str,
        parent: &Path,
        conditions: Conditions<'_>,
    ) -> Result<(PathBuf, bool), Error> {
        resolve_with(specifier, parent, None, self, conditions)
    }

    /// [`format_of`] through this pass's manifest reuse.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`format_of`].
    pub fn format_of(&self, path: &Path) -> Result<Format, Error> {
        format_of_in(path, self)
    }

    /// The `type` of the nearest package scope above `path`, reusing this
    /// pass's manifest cache.
    ///
    /// `Some(true)` is `module`, `Some(false)` is `commonjs`, and `None` means
    /// the field is absent or there is no `package.json`.
    ///
    /// # Errors
    ///
    /// Returns the manifest read and parse errors from the package scope walk.
    pub fn package_type(&self, path: &Path) -> Result<Option<bool>, Error> {
        let canonical = self.realpath(path).ok();
        let path = canonical.as_deref().unwrap_or(path);
        path.parent().map_or(Ok(None), |directory| {
            package::package_type_in(directory, self)
        })
    }

    /// The optional dependency names declared by the nearest package scope
    /// above `path`, reusing this pass's manifest cache.
    #[must_use]
    pub fn optional_dependencies(&self, path: &Path) -> Vec<String> {
        let canonical = self.realpath(path).ok();
        package::optional_dependencies_in(canonical.as_deref().unwrap_or(path), self)
    }

    /// Whether `specifier` is declared by the nearest package manifest above
    /// `path`, reusing this pass's manifest cache. `None` means no readable
    /// package scope was found.
    #[must_use]
    pub fn declared_dependency(&self, path: &Path, specifier: &str) -> Option<bool> {
        let canonical = self.realpath(path).ok();
        package::declared_dependency_in(canonical.as_deref().unwrap_or(path), specifier, self)
    }

    /// The executable target declared as `name` by the package manifest at
    /// `manifest`, reusing this pass's manifest cache.
    ///
    /// # Errors
    ///
    /// Returns the manifest read and parse errors.
    pub fn declared_bin(&self, manifest: &Path, name: &str) -> Result<Option<PathBuf>, Error> {
        package::declared_bin_in(manifest, name, self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    CommonJs,
    Json,
    Esm,
    /// A Node-API native addon (`.node`) loaded as a shared library.
    Native,
}

/// The conditions a package `exports`/`imports` object is resolved with: the
/// caller kind (`import` or `require`) plus any `--conditions` names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Conditions<'a> {
    pub import: bool,
    pub custom: &'a [String],
}

impl<'a> Conditions<'a> {
    #[must_use]
    pub const fn require() -> Self {
        Self {
            import: false,
            custom: &[],
        }
    }

    #[must_use]
    pub const fn import() -> Self {
        Self {
            import: true,
            custom: &[],
        }
    }

    #[must_use]
    pub const fn with_custom(import: bool, custom: &'a [String]) -> Self {
        Self { import, custom }
    }

    #[must_use]
    pub fn accepts(self, condition: &str) -> bool {
        match condition {
            "node" | "node-addons" | "default" | "module-sync" => true,
            "import" if self.import => true,
            "require" if !self.import => true,
            custom => self.custom.iter().any(|candidate| candidate == custom),
        }
    }
}

impl Format {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CommonJs => "commonjs",
            Self::Json => "json",
            Self::Esm => "esm",
            Self::Native => "native",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "commonjs" => Some(Self::CommonJs),
            "json" => Some(Self::Json),
            "esm" => Some(Self::Esm),
            "native" => Some(Self::Native),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Resolved {
    pub path: PathBuf,
    pub format: Format,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("module not found")]
    NotFound,
    #[error("package subpath '{subpath}' is not exported")]
    NotExported { subpath: String },
    #[error("invalid {}: {message}", path.display())]
    InvalidPackage { path: PathBuf, message: String },
    #[error("{}: {message}", path.display())]
    Io { path: PathBuf, message: String },
}

impl Error {
    /// Renders the error with paths formatted by `render`.
    ///
    /// Callers that hand paths to a layer with its own path space — the loader
    /// names packed payload paths POSIX on every platform — pass their own
    /// formatter; [`Display`](fmt::Display) renders host paths.
    pub fn message(&self, render: impl Fn(&Path) -> String) -> String {
        match self {
            Self::NotFound => "module not found".to_owned(),
            Self::NotExported { subpath } => format!("package subpath '{subpath}' is not exported"),
            Self::InvalidPackage { path, message } => {
                format!("invalid {}: {message}", render(path))
            }
            Self::Io { path, message } => format!("{}: {message}", render(path)),
        }
    }
}

/// Resolves `specifier` from `parent` with explicit package conditions.
///
/// # Errors
///
/// Returns [`Error::NotFound`] when the specifier cannot be resolved, and the
/// parse, export-map and I/O errors reported by the walked `package.json`
/// manifests.
pub fn resolve_with_conditions(
    specifier: &str,
    parent: &Path,
    fs: &impl FileSystem,
    conditions: Conditions<'_>,
) -> Result<Resolved, Error> {
    resolve_full(specifier, parent, None, &Live::new(fs), conditions)
}

/// [`resolve_with_conditions`] with the search list `require.resolve(request,
/// { paths })` takes.
///
/// A relative request resolves against each directory in order; a bare request
/// searches each directory's `node_modules` ancestors. Absolute requests,
/// package self-references and `#` imports keep the caller's scope, as they do
/// in Node.
///
/// # Errors
///
/// Returns the same errors as [`resolve_with_conditions`].
pub fn resolve_from_paths(
    specifier: &str,
    parent: &Path,
    paths: &[PathBuf],
    fs: &impl FileSystem,
    conditions: Conditions<'_>,
) -> Result<Resolved, Error> {
    resolve_full(specifier, parent, Some(paths), &Live::new(fs), conditions)
}

/// Returns whether `specifier` is a relative module path (`.`, `..`, `./...`,
/// `../...`, `.\...`, or `..\...`).
#[must_use]
pub fn is_relative_specifier(specifier: &str) -> bool {
    matches!(specifier, "." | "..")
        || specifier.starts_with("./")
        || specifier.starts_with("../")
        || specifier.starts_with(".\\")
        || specifier.starts_with("..\\")
}

/// Parsed components of an ESM relative or absolute path specifier
/// (`./...`, `../...`, `/...`) following WHATWG URL rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EsmPathSpecifier<'a> {
    /// Percent-decoded filesystem path (without `?query` or `#fragment`).
    pub path: Cow<'a, str>,
    /// Raw query substring without its leading `?`.
    pub query: Option<&'a str>,
    /// Raw fragment substring without its leading `#`.
    pub fragment: Option<&'a str>,
}

/// Returns whether `path` contains a percent-encoded `/` (`%2f`/`%2F`) or `\`
/// (`%5c`/`%5C`), which Node.js ESM forbids in module URLs
/// (`ERR_INVALID_MODULE_SPECIFIER`).
#[must_use]
pub const fn has_encoded_path_separator(path: &str) -> bool {
    let bytes = path.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%'
            && let Some(decoded) = decode_hex_byte(bytes[i + 1], bytes[i + 2])
            && matches!(decoded, b'/' | b'\\')
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Error returned by [`parse_esm_path_specifier`] for specifiers that violate
/// Node.js WHATWG ESM URL rules (encoded path separators or non-UTF-8 escapes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidEsmSpecifier;

impl fmt::Display for InvalidEsmSpecifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid ESM module specifier")
    }
}

impl std::error::Error for InvalidEsmSpecifier {}

/// Splits and percent-decodes an ESM URL path specifier (`./...`, `../...`, or
/// `/...`) into its filesystem path, optional query, and optional fragment.
///
/// Returns `Ok(None)` for bare specifiers, `#` package imports, and exact `.` /
/// `..`. Returns `Err(InvalidEsmSpecifier)` when the path portion contains an
/// encoded `/` or `\` (`%2f` / `%5c`) or invalid UTF-8 percent escapes.
///
/// # Errors
///
/// Returns [`InvalidEsmSpecifier`] for specifiers with encoded path separators
/// or non-UTF-8 percent-encoded byte sequences.
pub fn parse_esm_path_specifier(
    specifier: &str,
) -> Result<Option<EsmPathSpecifier<'_>>, InvalidEsmSpecifier> {
    if !(specifier.starts_with("./") || specifier.starts_with("../") || specifier.starts_with('/'))
    {
        return Ok(None);
    }
    let (raw_path, query, fragment) = split_query_and_fragment(specifier);
    if has_encoded_path_separator(raw_path) {
        return Err(InvalidEsmSpecifier);
    }
    let path = percent_decode_utf8(raw_path)?;
    Ok(Some(EsmPathSpecifier {
        path,
        query,
        fragment,
    }))
}

fn split_query_and_fragment(specifier: &str) -> (&str, Option<&str>, Option<&str>) {
    match specifier.find(['?', '#']) {
        None => (specifier, None, None),
        Some(pos) if specifier.as_bytes()[pos] == b'#' => {
            (&specifier[..pos], None, Some(&specifier[pos + 1..]))
        }
        Some(q_pos) => {
            let after_q = &specifier[q_pos + 1..];
            after_q.find('#').map_or_else(
                || (&specifier[..q_pos], Some(after_q), None),
                |h_rel| {
                    (
                        &specifier[..q_pos],
                        Some(&after_q[..h_rel]),
                        Some(&after_q[h_rel + 1..]),
                    )
                },
            )
        }
    }
}

const fn decode_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

const fn decode_hex_byte(hi: u8, lo: u8) -> Option<u8> {
    match (decode_hex_nibble(hi), decode_hex_nibble(lo)) {
        (Some(high), Some(low)) => Some((high << 4) | low),
        _ => None,
    }
}

fn percent_decode_utf8(input: &str) -> Result<Cow<'_, str>, InvalidEsmSpecifier> {
    if !input.contains('%') {
        return Ok(Cow::Borrowed(input));
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut changed = false;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(decoded) = decode_hex_byte(bytes[i + 1], bytes[i + 2])
        {
            out.push(decoded);
            i += 3;
            changed = true;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    if !changed {
        return Ok(Cow::Borrowed(input));
    }
    String::from_utf8(out)
        .map(Cow::Owned)
        .map_err(|_| InvalidEsmSpecifier)
}

fn file_url_path_part(specifier: &str) -> Option<&str> {
    let rest = specifier.strip_prefix("file://")?;
    if !rest.starts_with('/') {
        return None;
    }
    Some(rest)
}

fn normalize_file_url_path(decoded: &str) -> &str {
    let bytes = decoded.as_bytes();
    if cfg!(windows)
        && bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        &decoded[1..]
    } else {
        decoded
    }
}

/// Resolves `specifier` from one `Module._findPath` search-path entry.
///
/// The directory itself contains the target: relative requests join it, bare
/// requests name a package directly inside it (including its `exports` map),
/// and absolute requests ignore it. Unlike [`resolve_from_paths`], which walks
/// `node_modules` ancestors of each search directory, this matches Node's
/// internal `_findPath` semantics where the entries are already module roots.
///
/// # Errors
///
/// Returns the same errors as [`resolve_with_conditions`].
pub fn resolve_from_directory(
    specifier: &str,
    directory: &Path,
    fs: &impl FileSystem,
    conditions: Conditions<'_>,
) -> Result<Resolved, Error> {
    let pass = Live::new(fs);
    let (path, _) = if Path::new(specifier).is_absolute() || specifier.starts_with('/') {
        load_path(&normalize(Path::new(specifier)), &pass)?
    } else if is_relative_specifier(specifier) {
        load_path(&normalize(&directory.join(specifier)), &pass)?
    } else {
        load_package_at(directory, specifier, &pass, conditions)?
    };
    let format = format_of_canonical_in(&path, &pass)?;
    Ok(Resolved { path, format })
}

fn resolve_full<P: Pass + ?Sized>(
    specifier: &str,
    parent: &Path,
    search: Option<&[PathBuf]>,
    pass: &P,
    conditions: Conditions<'_>,
) -> Result<Resolved, Error> {
    let (path, _) = resolve_with(specifier, parent, search, pass, conditions)?;
    let format = format_of_canonical_in(&path, pass)?;
    Ok(Resolved { path, format })
}

fn canonicalize_existing<P: Pass + ?Sized>(
    path: &Path,
    pass: &P,
) -> Result<(PathBuf, bool), Error> {
    let canonical = pass.realpath(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            Error::NotFound
        } else {
            Error::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            }
        }
    })?;
    let crossed = canonical != path;
    Ok((canonical, crossed))
}

fn resolve_with<P: Pass + ?Sized>(
    specifier: &str,
    parent: &Path,
    search: Option<&[PathBuf]>,
    pass: &P,
    conditions: Conditions<'_>,
) -> Result<(PathBuf, bool), Error> {
    if specifier.starts_with('#') {
        return resolve_package_import(specifier, parent, pass, conditions);
    }
    if conditions.import {
        if let Some(url_path) = file_url_path_part(specifier) {
            let parsed = parse_esm_path_specifier(url_path)
                .map_err(|_| Error::NotFound)?
                .ok_or(Error::NotFound)?;
            let fs_path = normalize_file_url_path(parsed.path.as_ref());
            return load_path(&normalize(Path::new(fs_path)), pass);
        }
        if let Some(parsed) = parse_esm_path_specifier(specifier).map_err(|_| Error::NotFound)? {
            let decoded = parsed.path.as_ref();
            if Path::new(decoded).is_absolute() || decoded.starts_with('/') {
                return load_path(&normalize(Path::new(decoded)), pass);
            }
            if let Some(paths) = search {
                for path in paths {
                    match load_path(&normalize(&path.join(decoded)), pass) {
                        Ok(resolved) => return Ok(resolved),
                        Err(Error::NotFound) => {}
                        Err(error) => return Err(error),
                    }
                }
                return Err(Error::NotFound);
            }
            let base = parent.parent().unwrap_or_else(|| Path::new("/"));
            return load_path(&normalize(&base.join(decoded)), pass);
        }
    }
    // A leading `/` is rooted on Unix and virtual `/app` paths on Windows are
    // not host-absolute (they have no drive), but they are still absolute
    // specifiers, not package names.
    if Path::new(specifier).is_absolute() || specifier.starts_with('/') {
        return load_path(&normalize(Path::new(specifier)), pass);
    }
    if is_relative_specifier(specifier) {
        if let Some(paths) = search {
            for path in paths {
                match load_path(&normalize(&path.join(specifier)), pass) {
                    Ok(resolved) => return Ok(resolved),
                    Err(Error::NotFound) => {}
                    Err(error) => return Err(error),
                }
            }
            return Err(Error::NotFound);
        }
        let base = parent.parent().unwrap_or_else(|| Path::new("/"));
        return load_path(&normalize(&base.join(specifier)), pass);
    }
    load_package(specifier, parent, search, pass, conditions)
}

fn resolve_package_import<P: Pass + ?Sized>(
    specifier: &str,
    parent: &Path,
    pass: &P,
    conditions: Conditions<'_>,
) -> Result<(PathBuf, bool), Error> {
    let base = parent.parent().unwrap_or_else(|| Path::new("/"));
    package::with_package_scope(base, pass, |directory, manifest| {
        let target = manifest
            .imports()
            .and_then(|imports| package::resolve_import(imports, specifier, conditions))
            .ok_or(Error::NotFound)?;
        if target.starts_with("./") {
            return load_path(&normalize(&directory.join(target)), pass);
        }
        // Node resolves non-relative `imports` targets as package specifiers;
        // it never follows them back through the package's `imports` map.
        load_package(&target, &directory.join("index.js"), None, pass, conditions)
    })?
    .ok_or(Error::NotFound)?
}

fn load_package<P: Pass + ?Sized>(
    specifier: &str,
    parent: &Path,
    search: Option<&[PathBuf]>,
    pass: &P,
    conditions: Conditions<'_>,
) -> Result<(PathBuf, bool), Error> {
    let (name, subpath) = package::split_package(specifier);
    let base = parent.parent().unwrap_or_else(|| Path::new("/"));
    // A package can resolve its own name through the nearest scope's exports.
    let self_reference = package::with_package_scope(base, pass, |directory, manifest| {
        let exports = manifest
            .exports()
            .filter(|_| manifest.name() == Some(name))?;
        Some(resolve_export(
            directory, exports, subpath, conditions, pass,
        ))
    })?;
    if let Some(result) = self_reference.flatten() {
        return result;
    }
    for mut directory in search
        .into_iter()
        .flatten()
        .map(PathBuf::as_path)
        .chain(search.is_none().then_some(base))
        .flat_map(iter_node_module_paths)
    {
        directory.push(name);
        if !pass.is_dir(&directory) {
            continue;
        }
        let (canonical_dir, dir_crossed) = match canonicalize_existing(&directory, pass) {
            Ok(resolved) => resolved,
            Err(Error::NotFound) => continue,
            Err(error) => return Err(error),
        };
        let (has_exports, result) = resolve_package_dir(&canonical_dir, subpath, conditions, pass)?;
        // A legacy miss in this directory falls through to the next
        // `node_modules` entry, as Node's loader does. A package with
        // `exports` owns its resolution result instead of probing ancestors.
        if !has_exports && matches!(result, Err(Error::NotFound)) {
            continue;
        }
        return result.map(|(path, file_crossed)| (path, dir_crossed || file_crossed));
    }
    Err(Error::NotFound)
}

type TracedResolution = Result<(PathBuf, bool), Error>;

fn resolve_package_dir<P: Pass + ?Sized>(
    directory: &Path,
    subpath: &str,
    conditions: Conditions<'_>,
    pass: &P,
) -> Result<(bool, TracedResolution), Error> {
    pass.with_package(&directory.join("package.json"), |manifest| {
        manifest.and_then(PackageJson::exports).map_or_else(
            || {
                let main = manifest.and_then(PackageJson::main);
                (
                    false,
                    resolve_legacy_package(directory, main, subpath, pass),
                )
            },
            |exports| {
                (
                    true,
                    resolve_export(directory, exports, subpath, conditions, pass),
                )
            },
        )
    })
}

fn load_package_at<P: Pass + ?Sized>(
    directory: &Path,
    specifier: &str,
    pass: &P,
    conditions: Conditions<'_>,
) -> Result<(PathBuf, bool), Error> {
    let (name, subpath) = package::split_package(specifier);
    let package = normalize(&directory.join(name));
    if !pass.is_dir(&package) {
        return Err(Error::NotFound);
    }
    let (canonical_dir, dir_crossed) = canonicalize_existing(&package, pass)?;
    resolve_package_dir(&canonical_dir, subpath, conditions, pass)?
        .1
        .map(|(path, file_crossed)| (path, dir_crossed || file_crossed))
}

fn resolve_export<P: Pass + ?Sized>(
    directory: &Path,
    exports: &ExportValue,
    subpath: &str,
    conditions: Conditions<'_>,
    pass: &P,
) -> Result<(PathBuf, bool), Error> {
    let target = match package::resolve_subpath(exports, subpath, conditions) {
        SubpathResolution::Resolved(target) => target,
        SubpathResolution::NotExported => {
            return Err(Error::NotExported {
                subpath: subpath.to_owned(),
            });
        }
        SubpathResolution::InvalidExports(message) => {
            return Err(Error::InvalidPackage {
                path: directory.join("package.json"),
                message: message.to_owned(),
            });
        }
    };
    // Export targets may carry `.` segments, and the payload's virtual file
    // system only knows normalized paths.
    let path = normalize(&directory.join(target));
    let resolved = load_file(&path, pass).ok_or(Error::NotFound)?;
    canonicalize_existing(&resolved, pass)
}

fn resolve_legacy_package<P: Pass + ?Sized>(
    directory: &Path,
    main: Option<&str>,
    subpath: &str,
    pass: &P,
) -> Result<(PathBuf, bool), Error> {
    if subpath.is_empty() {
        let resolved = load_package_entry(directory, main, pass).ok_or(Error::NotFound)?;
        return canonicalize_existing(&resolved, pass);
    }

    load_path(&normalize(&directory.join(subpath)), pass)
}

fn load_path<P: Pass + ?Sized>(path: &Path, pass: &P) -> Result<(PathBuf, bool), Error> {
    let (resolved, dir_crossed) = load_file_or_directory(path, pass)?.ok_or(Error::NotFound)?;
    let (canonical, file_crossed) = canonicalize_existing(&resolved, pass)?;
    Ok((canonical, dir_crossed || file_crossed))
}

/// Loads an already-normalized path as a file (with optional extension) or a
/// directory.
fn load_file_or_directory<P: Pass + ?Sized>(
    path: &Path,
    pass: &P,
) -> Result<Option<(PathBuf, bool)>, Error> {
    match pass.entry_kind(path) {
        EntryKind::File => Ok(Some((path.to_path_buf(), false))),
        EntryKind::Dir => {
            if let Some(file) = load_file_extensions(path, pass) {
                return Ok(Some((file, false)));
            }
            load_directory(path, pass)
        }
        EntryKind::Missing => Ok(load_file_extensions(path, pass).map(|file| (file, false))),
    }
}

fn load_file<P: Pass + ?Sized>(path: &Path, pass: &P) -> Option<PathBuf> {
    if pass.is_file(path) {
        return Some(path.to_path_buf());
    }
    load_file_extensions(path, pass)
}

fn load_file_extensions<P: Pass + ?Sized>(path: &Path, pass: &P) -> Option<PathBuf> {
    if let Some(base) = path.to_str() {
        let mut candidate = String::with_capacity(base.len() + 5);
        candidate.push_str(base);
        candidate.push('.');
        let dot_len = candidate.len();
        for extension in ["js", "json", "node", "cjs", "mjs"] {
            candidate.truncate(dot_len);
            candidate.push_str(extension);
            if pass.is_file(Path::new(&candidate)) {
                return Some(PathBuf::from(candidate));
            }
        }
        return None;
    }
    for extension in ["js", "json", "node", "cjs", "mjs"] {
        let candidate = append_extension(path, extension);
        if pass.is_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn load_directory<P: Pass + ?Sized>(
    directory: &Path,
    pass: &P,
) -> Result<Option<(PathBuf, bool)>, Error> {
    let (canonical_dir, dir_crossed) = canonicalize_existing(directory, pass)?;
    pass.with_package(&canonical_dir.join("package.json"), |manifest| {
        load_package_entry(&canonical_dir, manifest.and_then(PackageJson::main), pass)
            .map(|file| (file, dir_crossed))
    })
}

fn load_package_entry<P: Pass + ?Sized>(
    directory: &Path,
    main: Option<&str>,
    pass: &P,
) -> Option<PathBuf> {
    // Node's legacy main resolution does not consult nested `package.json`
    // manifests: it tries `main` as a file (with extensions) and then as an
    // index directory before falling back to the package's own index.
    if let Some(main) = main {
        let target = normalize(&directory.join(main));
        // Node treats `"main": "."` or `"./"` as the package directory itself;
        // skipping the main candidate keeps the index lookup below.
        if target != directory
            && let Some(path) = load_file(&target, pass).or_else(|| load_index(&target, pass))
        {
            return Some(path);
        }
    }
    load_index(directory, pass)
}

fn load_index<P: Pass + ?Sized>(directory: &Path, pass: &P) -> Option<PathBuf> {
    let mut candidate = PathBuf::with_capacity(directory.as_os_str().len() + 11);
    candidate.push(directory);
    for name in ["index.js", "index.json", "index.node"] {
        candidate.push(name);
        if pass.is_file(&candidate) {
            return Some(candidate);
        }
        candidate.pop();
    }
    None
}

/// Whether the loader executes this file as JavaScript.
///
/// TypeScript counts: packing strips its types, and the loader never sees a type
/// annotation. `.tsx` counts only so an explicit include reaches the analyzer's
/// unsupported-syntax error instead of being packed as an asset that cannot run.
/// Declaration files are data, not modules, so they stay out; JSON and native
/// addons are separate formats.
#[must_use]
pub fn is_javascript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("js" | "cjs" | "mjs" | "ts" | "cts" | "mts" | "tsx")
    ) && !is_declaration(path)
}

/// `.d.ts`, `.d.mts` and `.d.cts` describe types for a caller; they are not
/// executable modules even though their last extension says TypeScript.
#[must_use]
pub fn is_declaration(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    name.ends_with(".d.ts") || name.ends_with(".d.mts") || name.ends_with(".d.cts")
}

/// Whether the path names TypeScript, which a packed artifact carries only after
/// packing stripped its types into JavaScript.
#[must_use]
pub fn is_typescript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("ts" | "cts" | "mts" | "tsx")
    )
}

/// Whether any component of the path is a `node_modules` directory. Node keeps
/// type stripping out of installed packages, and packing follows that rule.
#[must_use]
pub fn is_under_node_modules(path: &Path) -> bool {
    path.components()
        .any(|component| is_node_modules(component.as_os_str()))
}

fn is_node_modules(component: &OsStr) -> bool {
    component == "node_modules"
}

fn is_external_mount(component: &OsStr) -> bool {
    component == EXTERNAL_MOUNT_SEGMENT
}

pub(crate) fn is_scope_boundary(component: &OsStr) -> bool {
    is_node_modules(component) || is_external_mount(component)
}

pub(crate) fn is_virtual_root(path: &Path) -> bool {
    path == Path::new(VIRTUAL_ROOT)
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkEntry {
    File,
    Dir,
    Symlink,
}

#[cfg(any(windows, test))]
enum WalkStep {
    Prefix(OsString),
    RootDir,
    ParentDir,
    Normal(OsString),
}

#[cfg(any(windows, test))]
fn push_steps_front(remaining: &mut VecDeque<WalkStep>, path: &Path) {
    for step in path
        .components()
        .rev()
        .filter_map(|component| match component {
            Component::Prefix(prefix) => Some(WalkStep::Prefix(prefix.as_os_str().to_os_string())),
            Component::RootDir => Some(WalkStep::RootDir),
            Component::CurDir => None,
            Component::ParentDir => Some(WalkStep::ParentDir),
            Component::Normal(part) => Some(WalkStep::Normal(part.to_os_string())),
        })
    {
        remaining.push_front(step);
    }
}

#[cfg(any(windows, test))]
fn is_windows_volume_guid(path: &Path) -> bool {
    path.to_str().is_some_and(|text| {
        text.strip_prefix(r"\\?\")
            .or_else(|| text.strip_prefix(r"\??\"))
            .is_some_and(|rest| {
                rest.get(..7)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("volume{"))
            })
    })
}

#[cfg(any(windows, test))]
fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    if let Some(text) = path.to_str()
        && let Some(rest) = text.strip_prefix(r"\\?\")
    {
        let bytes = rest.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            return PathBuf::from(rest);
        }
    }
    path
}

/// Resolves symbolic links (and NTFS directory junctions on Windows) by walking
/// path components without calling `GetFinalPathNameByHandleW`.
///
/// Keeping non-symlink components intact preserves Windows 8.3 short paths such
/// as `C:\Users\RUNNER~1\...` when no symlink is traversed, matching Node.js's
/// `fs.realpathSync` and keeping CJS/ESM module cache keys consistent.
#[cfg(any(windows, test))]
fn realpath_walk(
    path: &Path,
    mut lstat: impl FnMut(&Path) -> io::Result<LinkEntry>,
    mut read_link: impl FnMut(&Path) -> io::Result<PathBuf>,
) -> io::Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    }
    let mut current = PathBuf::new();
    let mut remaining = VecDeque::new();
    push_steps_front(&mut remaining, path);

    let mut hops = 0usize;
    let mut verified_end = false;
    while let Some(step) = remaining.pop_front() {
        match step {
            WalkStep::Prefix(prefix) => {
                current.push(prefix);
                verified_end = false;
            }
            WalkStep::RootDir => {
                current.push(Component::RootDir.as_os_str());
                verified_end = false;
            }
            WalkStep::ParentDir => {
                current.pop();
                verified_end = false;
            }
            WalkStep::Normal(part) => {
                current.push(&part);
                match lstat(&current)? {
                    LinkEntry::Symlink => {
                        hops += 1;
                        if hops > MAX_SYMLINK_HOPS {
                            return Err(io::Error::other("too many levels of symbolic links"));
                        }
                        let target = read_link(&current)?;
                        if is_windows_volume_guid(&target) {
                            verified_end = true;
                            continue;
                        }
                        let target = strip_windows_verbatim_prefix(target);
                        match target.components().next() {
                            Some(Component::Prefix(_)) => {
                                current.clear();
                            }
                            Some(Component::RootDir) => {
                                let prefix = current
                                    .components()
                                    .next()
                                    .filter(|component| matches!(component, Component::Prefix(_)))
                                    .map(|component| component.as_os_str().to_os_string());
                                current.clear();
                                if let Some(prefix) = prefix {
                                    current.push(prefix);
                                }
                            }
                            _ => {
                                current.pop();
                            }
                        }
                        push_steps_front(&mut remaining, &target);
                        verified_end = false;
                    }
                    LinkEntry::File => {
                        if !remaining.is_empty() {
                            return Err(io::Error::from(io::ErrorKind::NotADirectory));
                        }
                        verified_end = true;
                    }
                    LinkEntry::Dir => {
                        verified_end = true;
                    }
                }
            }
        }
    }
    if !verified_end {
        let _ = lstat(&current)?;
    }
    Ok(current)
}

#[cfg(any(windows, test))]
fn realpath_host_walk(path: &Path) -> io::Result<PathBuf> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    }
    let absolute = strip_windows_verbatim_prefix(std::path::absolute(path)?);
    realpath_walk(
        &absolute,
        |candidate| {
            let meta = std::fs::symlink_metadata(candidate)?;
            Ok(if meta.file_type().is_symlink() {
                LinkEntry::Symlink
            } else if meta.is_dir() {
                LinkEntry::Dir
            } else {
                LinkEntry::File
            })
        },
        |candidate| std::fs::read_link(candidate),
    )
}

/// # Errors
///
/// Returns the manifest errors raised while looking for the nearest
/// `package.json`.
pub fn format_of(path: &Path, fs: &impl FileSystem) -> Result<Format, Error> {
    format_of_in(path, &Live::new(fs))
}

/// Returns the `type` field (`Some(true)` = `"module"`, `Some(false)` = `"commonjs"`,
/// `None` = no `package.json` or no `"type"` field) governing `path`.
///
/// # Errors
///
/// Returns the manifest errors raised while looking for the nearest
/// `package.json`.
pub fn package_type_of(path: &Path, fs: &impl FileSystem) -> Result<Option<bool>, Error> {
    let live = Live::new(fs);
    let canonical = live.realpath(path).ok();
    let effective = canonical.as_deref().unwrap_or(path);
    let directory = effective.parent().unwrap_or_else(|| Path::new("/"));
    package::package_type_in(directory, &live)
}

fn format_of_in<P: Pass + ?Sized>(path: &Path, pass: &P) -> Result<Format, Error> {
    let canonical = pass.realpath(path).ok();
    format_of_canonical_in(canonical.as_deref().unwrap_or(path), pass)
}

fn format_of_canonical_in<P: Pass + ?Sized>(path: &Path, pass: &P) -> Result<Format, Error> {
    if let Some(format) = pass.fs().format_override(path) {
        return Ok(format);
    }
    // TypeScript follows Node's extension rules: `.mts` and `.cts` fix the
    // format, and `.ts` reads the package scope like `.js`.
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("json") => Ok(Format::Json),
        Some("mjs" | "mts") => Ok(Format::Esm),
        Some("cjs" | "cts") => Ok(Format::CommonJs),
        Some("node") => Ok(Format::Native),
        _ => {
            let directory = path.parent().unwrap_or_else(|| Path::new("/"));
            Ok(
                if package::package_type_in(directory, pass)? == Some(true) {
                    Format::Esm
                } else {
                    Format::CommonJs
                },
            )
        }
    }
}

fn append_extension(path: &Path, extension: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(extension);
    PathBuf::from(name)
}

fn iter_node_module_paths(from: &Path) -> impl Iterator<Item = PathBuf> {
    let mut current = normalize(from);
    let mut done = false;
    std::iter::from_fn(move || {
        while !done {
            if current.as_os_str().is_empty() {
                done = true;
                return None;
            }
            if current.file_name().is_some_and(is_external_mount) {
                done = true;
                return None;
            }
            let skip = current.file_name().is_some_and(is_node_modules);
            let candidate = (!skip).then(|| current.join("node_modules"));
            if is_virtual_root(&current) || !current.pop() {
                done = true;
            }
            if candidate.is_some() {
                return candidate;
            }
        }
        None
    })
}

/// Returns the `node_modules` lookup directories, nearest first.
///
/// A directory already named `node_modules` does not gain a nested entry,
/// matching Node's `Module._nodeModulePaths`.
#[must_use]
pub fn node_module_paths(from: &Path) -> Vec<PathBuf> {
    iter_node_module_paths(from).collect()
}

/// Lexically removes `.` components and resolves `..`, the same semantics the
/// runtime's virtual-path lookup applies when it resolves a specifier.
#[must_use]
pub fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct MemoryFs {
        files: BTreeMap<PathBuf, String>,
        directories: BTreeSet<PathBuf>,
    }

    impl MemoryFs {
        fn new(files: &[(&str, &str)]) -> Self {
            let mut fs = Self {
                files: BTreeMap::new(),
                directories: BTreeSet::new(),
            };
            for (path, contents) in files {
                let path = PathBuf::from(path);
                let mut ancestor = path.parent();
                while let Some(directory) = ancestor {
                    if !fs.directories.insert(directory.to_path_buf()) {
                        break;
                    }
                    ancestor = directory.parent();
                }
                fs.files.insert(path, (*contents).to_owned());
            }
            fs
        }
    }

    impl FileSystem for MemoryFs {
        fn is_file(&self, path: &Path) -> bool {
            self.files.contains_key(path)
        }

        fn is_dir(&self, path: &Path) -> bool {
            self.directories.contains(path)
        }

        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.files
                .get(path)
                .map(|contents| contents.clone().into_bytes())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }
    }

    fn resolve_from(fs: &MemoryFs, specifier: &str, parent: &str) -> Result<Resolved, Error> {
        resolve_with_conditions(specifier, Path::new(parent), fs, Conditions::require())
    }

    #[test]
    fn resolves_relative_files_and_directories() {
        let fs = MemoryFs::new(&[
            ("/app/src/main.js", ""),
            ("/app/src/util.js", ""),
            ("/app/src/lib/index.js", ""),
        ]);
        let util = resolve_from(&fs, "./util", "/app/src/main.js").unwrap();
        assert_eq!(util.path, PathBuf::from("/app/src/util.js"));
        let lib = resolve_from(&fs, "./lib", "/app/src/main.js").unwrap();
        assert_eq!(lib.path, PathBuf::from("/app/src/lib/index.js"));
    }

    #[test]
    fn resolves_from_an_explicit_search_list() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            ("/app/node_modules/pkg/index.js", ""),
            ("/app/search/node_modules/pkg/index.js", ""),
            ("/app/search/node_modules/legacy/index.js", ""),
            ("/app/node_modules/legacy/feature.js", ""),
            (
                "/app/search/node_modules/exports-only/package.json",
                r#"{"exports":"./index.js"}"#,
            ),
            ("/app/node_modules/exports-only/feature.js", ""),
            ("/app/search/local.js", ""),
            ("/other/empty/.keep", ""),
            (
                "/app/self/package.json",
                r##"{"name":"self","exports":"./index.js","imports":{"#dep":"./dep.js"}}"##,
            ),
            ("/app/self/index.js", ""),
            ("/app/self/dep.js", ""),
            ("/app/self/main.js", ""),
        ]);
        let search = |specifier: &str, parent: &str, path: &str| {
            resolve_from_paths(
                specifier,
                Path::new(parent),
                &[PathBuf::from(path)],
                &fs,
                Conditions::require(),
            )
        };

        // The supplied directory wins over the caller-relative package.
        assert_eq!(
            search("pkg", "/app/main.js", "/app/search").unwrap().path,
            PathBuf::from("/app/search/node_modules/pkg/index.js")
        );
        assert_eq!(
            search("legacy/feature", "/app/main.js", "/app/search")
                .unwrap()
                .path,
            PathBuf::from("/app/node_modules/legacy/feature.js")
        );
        assert!(matches!(
            search("exports-only/feature", "/app/main.js", "/app/search"),
            Err(Error::NotExported { .. })
        ));
        // A directory without the package does not fall back to the caller.
        assert!(matches!(
            search("pkg", "/app/main.js", "/other/empty"),
            Err(Error::NotFound)
        ));
        // An explicit empty list searches nothing.
        assert!(matches!(
            resolve_from_paths(
                "pkg",
                Path::new("/app/main.js"),
                &[],
                &fs,
                Conditions::require()
            ),
            Err(Error::NotFound)
        ));
        // Relative requests resolve against the supplied directory.
        assert_eq!(
            search("./local.js", "/app/main.js", "/app/search")
                .unwrap()
                .path,
            PathBuf::from("/app/search/local.js")
        );
        // Self-references and # imports keep the caller's package scope.
        assert_eq!(
            search("self", "/app/self/main.js", "/other/empty")
                .unwrap()
                .path,
            PathBuf::from("/app/self/index.js")
        );
        assert_eq!(
            search("#dep", "/app/self/main.js", "/other/empty")
                .unwrap()
                .path,
            PathBuf::from("/app/self/dep.js")
        );
    }

    #[test]
    fn resolves_from_a_direct_module_root() {
        let fs = MemoryFs::new(&[
            ("/modules/pkg/package.json", r#"{"exports":"./index.js"}"#),
            ("/modules/pkg/index.js", ""),
            ("/modules/pkg/extra.js", ""),
            ("/modules/plain/index.js", ""),
            ("/modules/local.js", ""),
        ]);
        let directory = Path::new("/modules");
        let resolve = |specifier: &str| {
            resolve_from_directory(specifier, directory, &fs, Conditions::require())
        };
        assert_eq!(
            resolve("pkg").unwrap().path,
            PathBuf::from("/modules/pkg/index.js")
        );
        assert_eq!(
            resolve("plain").unwrap().path,
            PathBuf::from("/modules/plain/index.js")
        );
        assert_eq!(
            resolve("./local.js").unwrap().path,
            PathBuf::from("/modules/local.js")
        );
        assert_eq!(
            resolve("/modules/pkg/extra.js").unwrap().path,
            PathBuf::from("/modules/pkg/extra.js")
        );
        assert!(matches!(
            resolve("pkg/missing"),
            Err(Error::NotExported { .. })
        ));
        assert!(matches!(resolve("missing"), Err(Error::NotFound)));
    }

    #[test]
    fn resolves_an_exports_target_with_dot_segments() {
        let fs = MemoryFs::new(&[
            (
                "/app/node_modules/pkg/package.json",
                r#"{"exports": "././index.js"}"#,
            ),
            ("/app/node_modules/pkg/index.js", ""),
        ]);
        assert_eq!(
            resolve_from(&fs, "pkg", "/app/main.js").unwrap().path,
            PathBuf::from("/app/node_modules/pkg/index.js")
        );
    }

    #[test]
    fn a_package_main_that_names_its_own_directory_uses_the_index() {
        let fs = MemoryFs::new(&[
            ("/app/node_modules/dot/package.json", r#"{"main":"."}"#),
            ("/app/node_modules/dot/index.js", ""),
            ("/app/node_modules/slash/package.json", r#"{"main":"./"}"#),
            ("/app/node_modules/slash/index.js", ""),
        ]);
        for package in ["dot", "slash"] {
            assert_eq!(
                resolve_from(&fs, package, "/app/main.js").unwrap().path,
                PathBuf::from(format!("/app/node_modules/{package}/index.js"))
            );
        }
    }

    #[test]
    fn resolves_a_directory_main_outside_the_directory() {
        let fs = MemoryFs::new(&[
            ("/app/lib/package.json", r#"{"main": "../shared/entry.js"}"#),
            ("/app/shared/entry.js", ""),
        ]);
        assert_eq!(
            resolve_from(&fs, "./lib", "/app/main.js").unwrap().path,
            PathBuf::from("/app/shared/entry.js")
        );
    }

    #[test]
    fn cyclic_package_main_directories_terminate_as_not_found() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            ("/app/node_modules/pkg/package.json", r#"{"main":"sub"}"#),
            ("/app/node_modules/pkg/sub/package.json", r#"{"main":".."}"#),
        ]);
        assert_eq!(
            resolve_from(&fs, "pkg", "/app/main.js"),
            Err(Error::NotFound)
        );
    }

    #[test]
    fn package_main_directory_uses_its_index_without_following_its_manifest() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            ("/app/node_modules/pkg/package.json", r#"{"main":"sub"}"#),
            (
                "/app/node_modules/pkg/sub/package.json",
                r#"{"main":"other.js"}"#,
            ),
            ("/app/node_modules/pkg/sub/index.js", ""),
            ("/app/node_modules/pkg/sub/other.js", ""),
        ]);
        assert_eq!(
            resolve_from(&fs, "pkg", "/app/main.js").unwrap().path,
            PathBuf::from("/app/node_modules/pkg/sub/index.js")
        );
    }

    struct CountingFs {
        inner: MemoryFs,
        package_reads: AtomicUsize,
    }

    impl CountingFs {
        fn new(files: &[(&str, &str)]) -> Self {
            Self {
                inner: MemoryFs::new(files),
                package_reads: AtomicUsize::new(0),
            }
        }
    }

    impl FileSystem for CountingFs {
        fn is_file(&self, path: &Path) -> bool {
            self.inner.is_file(path)
        }

        fn is_dir(&self, path: &Path) -> bool {
            self.inner.is_dir(path)
        }

        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            if path.file_name().is_some_and(|name| name == "package.json") {
                self.package_reads.fetch_add(1, Ordering::Relaxed);
            }
            self.inner.read(path)
        }
    }

    #[test]
    fn live_resolve_does_not_reparse_resolved_package_manifest_for_format() {
        let fs = CountingFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/node_modules/pkg/package.json",
                r#"{"name":"pkg","type":"module","exports":"./dist/index.js"}"#,
            ),
            ("/app/node_modules/pkg/dist/index.js", ""),
        ]);
        let resolved =
            resolve_with_conditions("pkg", Path::new("/app/main.js"), &fs, Conditions::require())
                .unwrap();
        assert_eq!(
            resolved,
            Resolved {
                path: PathBuf::from("/app/node_modules/pkg/dist/index.js"),
                format: Format::Esm,
            }
        );
        assert_eq!(fs.package_reads.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn live_resolve_respects_nested_subpackage_type_override() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/node_modules/pkg/package.json",
                r#"{"name":"pkg","type":"module","exports":"./cjs/index.js"}"#,
            ),
            (
                "/app/node_modules/pkg/cjs/package.json",
                r#"{"type":"commonjs"}"#,
            ),
            ("/app/node_modules/pkg/cjs/index.js", ""),
        ]);
        let resolved = resolve_from(&fs, "pkg", "/app/main.js").unwrap();
        assert_eq!(resolved.format, Format::CommonJs);
    }

    #[test]
    fn a_resolver_reads_each_manifest_once_for_the_pass() {
        let fs = CountingFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/node_modules/pkg/package.json",
                r#"{"name":"pkg","type":"module","exports":"./index.js","bin":{"tool":"bin/tool.js"},"optionalDependencies":{"native-helper":"1"}}"#,
            ),
            ("/app/node_modules/pkg/index.js", ""),
        ]);
        let resolver = Resolver::new(&fs);
        let manifest = Path::new("/app/node_modules/pkg/package.json");

        assert_eq!(
            resolver
                .resolve_path_with_conditions(
                    "pkg",
                    Path::new("/app/main.js"),
                    Conditions::require()
                )
                .unwrap(),
            PathBuf::from("/app/node_modules/pkg/index.js")
        );
        assert_eq!(
            resolver.format_of(Path::new("/app/node_modules/pkg/index.js")),
            Ok(Format::Esm)
        );
        assert_eq!(
            resolver.package_type(Path::new("/app/node_modules/pkg/index.js")),
            Ok(Some(true))
        );
        assert_eq!(
            resolver.optional_dependencies(Path::new("/app/node_modules/pkg/index.js")),
            vec!["native-helper".to_owned()]
        );
        assert_eq!(
            resolver.declared_bin(manifest, "tool").unwrap(),
            Some(PathBuf::from("/app/node_modules/pkg/bin/tool.js"))
        );
        assert_eq!(
            resolver.manifests(),
            BTreeSet::from([manifest.to_path_buf()])
        );
        assert_eq!(fs.package_reads.load(Ordering::Relaxed), 1);

        // A new pass reads the file system again instead of sharing a cache.
        let next = Resolver::new(&fs);
        assert_eq!(
            next.package_type(Path::new("/app/node_modules/pkg/index.js")),
            Ok(Some(true))
        );
        assert_eq!(fs.package_reads.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_resolver_records_a_malformed_manifest_it_read() {
        let invalid_manifest = r#"{"type":"modules"}"#;
        let fs = CountingFs::new(&[
            ("/app/package.json", invalid_manifest),
            ("/app/main.js", ""),
        ]);
        let resolver = Resolver::new(&fs);
        let manifest = Path::new("/app/package.json");

        let error = resolver
            .package_type(Path::new("/app/main.js"))
            .unwrap_err();
        assert!(
            matches!(error, Error::InvalidPackage { .. }),
            "unexpected error: {error}"
        );
        assert_eq!(
            resolver.manifests(),
            BTreeSet::from([manifest.to_path_buf()])
        );
        assert_eq!(fs.package_reads.load(Ordering::Relaxed), 1);

        assert_eq!(resolver.package_type(Path::new("/app/main.js")), Err(error));
        assert_eq!(fs.package_reads.load(Ordering::Relaxed), 1);
        assert_eq!(
            resolver.into_manifest_contents(),
            BTreeMap::from([(manifest.to_path_buf(), invalid_manifest.as_bytes().to_vec())])
        );
    }

    struct OverrideFs(MemoryFs);

    impl FileSystem for OverrideFs {
        fn is_file(&self, path: &Path) -> bool {
            self.0.is_file(path)
        }
        fn is_dir(&self, path: &Path) -> bool {
            self.0.is_dir(path)
        }
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.0.read(path)
        }
        fn format_override(&self, _path: &Path) -> Option<Format> {
            Some(Format::Esm)
        }
    }

    #[test]
    fn a_format_override_wins_over_the_extension() {
        let fs = OverrideFs(MemoryFs::new(&[("/app/main.js", "")]));
        assert_eq!(format_of(Path::new("/app/main.js"), &fs), Ok(Format::Esm));
    }

    #[test]
    fn rejects_an_invalid_package_type() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type":"modules"}"#),
            ("/app/main.js", ""),
        ]);
        let error = resolve_from(&fs, "./main.js", "/app/other.js").unwrap_err();
        assert!(
            matches!(error, Error::InvalidPackage { .. }),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn resolves_custom_export_conditions() {
        let fs = MemoryFs::new(&[
            (
                "/app/node_modules/pkg/package.json",
                r#"{"exports":{".":{"custom":"./custom.js","default":"./default.js"}}}"#,
            ),
            ("/app/node_modules/pkg/custom.js", ""),
            ("/app/node_modules/pkg/default.js", ""),
        ]);
        let custom = ["custom".to_owned()];
        let conditions = Conditions::with_custom(false, &custom);
        assert_eq!(
            resolve_with_conditions("pkg", Path::new("/app/main.js"), &fs, conditions)
                .unwrap()
                .path,
            PathBuf::from("/app/node_modules/pkg/custom.js")
        );
        assert_eq!(
            resolve_from(&fs, "pkg", "/app/main.js").unwrap().path,
            PathBuf::from("/app/node_modules/pkg/default.js")
        );
    }

    #[test]
    fn package_imports_honour_the_caller_kind() {
        let fs = MemoryFs::new(&[
            (
                "/app/package.json",
                r##"{"imports":{"#x":{"import":"./esm.js","require":"./cjs.js"}}}"##,
            ),
            ("/app/esm.js", ""),
            ("/app/cjs.js", ""),
        ]);
        assert_eq!(
            resolve_with_conditions("#x", Path::new("/app/main.mjs"), &fs, Conditions::import())
                .unwrap()
                .path,
            PathBuf::from("/app/esm.js")
        );
        assert_eq!(
            resolve_with_conditions("#x", Path::new("/app/main.cjs"), &fs, Conditions::require())
                .unwrap()
                .path,
            PathBuf::from("/app/cjs.js")
        );
    }

    #[test]
    fn resolves_package_self_references_imports_main_and_exports() {
        let fs = MemoryFs::new(&[
            (
                "/app/package.json",
                r##"{"name":"self-ref-demo","type":"module","exports":{".":"./index.mjs","./x":"./x.mjs"},"imports":{"#x":"./x.js"}}"##,
            ),
            ("/app/index.mjs", ""),
            ("/app/x.mjs", ""),
            ("/app/x.js", ""),
            ("/app/bin/cli.mjs", ""),
            ("/app/main.js", ""),
            (
                "/app/node_modules/with-main/package.json",
                r#"{"main": "lib/entry.js"}"#,
            ),
            ("/app/node_modules/with-main/lib/entry.js", ""),
            (
                "/app/node_modules/with-exports/package.json",
                r#"{"exports": {"import": "./esm.js", "node": "./node.js"}}"#,
            ),
            ("/app/node_modules/with-exports/node.js", ""),
            (
                "/app/node_modules/pkg/package.json",
                r#"{"exports": {".": "./index.js"}}"#,
            ),
            ("/app/node_modules/pkg/index.js", ""),
        ]);
        for (specifier, from, expected) in [
            ("self-ref-demo", "/app/bin/cli.mjs", Ok("/app/index.mjs")),
            ("self-ref-demo/x", "/app/bin/cli.mjs", Ok("/app/x.mjs")),
            ("#x", "/app/bin/cli.mjs", Ok("/app/x.js")),
            (
                "with-main",
                "/app/main.js",
                Ok("/app/node_modules/with-main/lib/entry.js"),
            ),
            (
                "with-exports",
                "/app/main.js",
                Ok("/app/node_modules/with-exports/node.js"),
            ),
            (
                "pkg/private",
                "/app/main.js",
                Err(Error::NotExported {
                    subpath: "private".to_owned(),
                }),
            ),
        ] {
            assert_eq!(
                resolve_from(&fs, specifier, from).map(|resolved| resolved.path),
                expected.map(PathBuf::from),
                "{specifier} from {from}"
            );
        }
    }

    #[test]
    fn cyclic_package_imports_terminate_as_not_found() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/package.json",
                r##"{"imports":{"#a":"#b","#b":"#a","#self":"#self"}}"##,
            ),
        ]);
        for specifier in ["#a", "#b", "#self"] {
            assert_eq!(
                resolve_from(&fs, specifier, "/app/main.js"),
                Err(Error::NotFound),
                "{specifier}"
            );
        }
    }

    #[test]
    fn rejects_package_import_targets_outside_the_package() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            ("/app/ok.js", ""),
            ("/app/src/x.js", ""),
            ("/app/outside.js", ""),
            ("/etc/hostname", ""),
            (
                "/app/node_modules/dep/package.json",
                r#"{"main":"index.js"}"#,
            ),
            ("/app/node_modules/dep/index.js", ""),
            (
                "/app/package.json",
                r##"{
                    "imports": {
                        "#abs": "/etc/hostname",
                        "#rel": "./../outside.js",
                        "#up": "../outside.js",
                        "#back": "..\\outside.js",
                        "#rel-back": "./sub\\..\\outside.js",
                        "#drive": "C:\\outside.js",
                        "#drive-slash": "C:/outside.js",
                        "#unc": "\\\\server\\share\\outside.js",
                        "#url": "file:///etc/hostname",
                        "#escape": ["./../outside.js", "./ok.js"],
                        "#ok": "./ok.js",
                        "#dep": "dep",
                        "#pattern/*": "./src/*.js"
                    }
                }"##,
            ),
        ]);
        for specifier in [
            "#abs",
            "#rel",
            "#up",
            "#back",
            "#rel-back",
            "#drive",
            "#drive-slash",
            "#unc",
            "#url",
        ] {
            assert_eq!(
                resolve_from(&fs, specifier, "/app/main.js"),
                Err(Error::NotFound),
                "{specifier}"
            );
        }
        assert_eq!(
            resolve_from(&fs, "#escape", "/app/main.js").unwrap().path,
            PathBuf::from("/app/ok.js")
        );
        assert_eq!(
            resolve_from(&fs, "#ok", "/app/main.js").unwrap().path,
            PathBuf::from("/app/ok.js")
        );
        assert_eq!(
            resolve_from(&fs, "#dep", "/app/main.js").unwrap().path,
            PathBuf::from("/app/node_modules/dep/index.js")
        );
        assert_eq!(
            resolve_from(&fs, "#pattern/x", "/app/main.js")
                .unwrap()
                .path,
            PathBuf::from("/app/src/x.js")
        );
        assert_eq!(
            resolve_from(&fs, "#pattern/../outside", "/app/main.js"),
            Err(Error::NotFound)
        );
    }

    #[test]
    fn incomplete_nested_package_directory_falls_back_to_ancestor_node_modules() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/node_modules/@theqrl/cli/package.json",
                r#"{"name":"@theqrl/cli","main":"index.js"}"#,
            ),
            ("/app/node_modules/@theqrl/cli/index.js", ""),
            (
                "/app/node_modules/@theqrl/cli/node_modules/eccrypto/build/Release/ecdh.node",
                "",
            ),
            (
                "/app/node_modules/eccrypto/package.json",
                r#"{"name":"eccrypto","main":"index.js"}"#,
            ),
            ("/app/node_modules/eccrypto/index.js", ""),
            (
                "/app/node_modules/@theqrl/cli/node_modules/bad-main/package.json",
                r#"{"name":"bad-main","main":"missing.js"}"#,
            ),
            (
                "/app/node_modules/bad-main/package.json",
                r#"{"name":"bad-main","main":"index.js"}"#,
            ),
            ("/app/node_modules/bad-main/index.js", ""),
        ]);
        let from = "/app/node_modules/@theqrl/cli/index.js";
        assert_eq!(
            resolve_from(&fs, "eccrypto", from).unwrap().path,
            PathBuf::from("/app/node_modules/eccrypto/index.js")
        );
        assert_eq!(
            resolve_from(&fs, "bad-main", from).unwrap().path,
            PathBuf::from("/app/node_modules/bad-main/index.js")
        );
    }

    #[test]
    fn package_exports_and_invalid_manifests_do_not_fall_back_to_ancestors() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            ("/app/node_modules/outer/index.js", ""),
            (
                "/app/node_modules/outer/node_modules/blocked/package.json",
                r#"{"name":"blocked","exports":{".":"./index.js"}}"#,
            ),
            ("/app/node_modules/outer/node_modules/blocked/index.js", ""),
            (
                "/app/node_modules/blocked/package.json",
                r#"{"name":"blocked","main":"private.js"}"#,
            ),
            ("/app/node_modules/blocked/private.js", ""),
            (
                "/app/node_modules/outer/node_modules/gone/package.json",
                r#"{"name":"gone","exports":{".":"./missing.js"}}"#,
            ),
            (
                "/app/node_modules/gone/package.json",
                r#"{"name":"gone","main":"index.js"}"#,
            ),
            ("/app/node_modules/gone/index.js", ""),
            (
                "/app/node_modules/outer/node_modules/broken/package.json",
                "{",
            ),
            (
                "/app/node_modules/broken/package.json",
                r#"{"name":"broken","main":"index.js"}"#,
            ),
            ("/app/node_modules/broken/index.js", ""),
        ]);
        let from = "/app/node_modules/outer/index.js";
        assert_eq!(
            resolve_from(&fs, "blocked/private", from),
            Err(Error::NotExported {
                subpath: "private".to_owned()
            })
        );
        assert_eq!(resolve_from(&fs, "gone", from), Err(Error::NotFound));
        assert!(matches!(
            resolve_from(&fs, "broken", from),
            Err(Error::InvalidPackage { .. })
        ));
    }

    #[test]
    fn walks_up_to_node_modules() {
        let fs = MemoryFs::new(&[
            ("/app/src/deep/main.js", ""),
            ("/app/node_modules/pkg/index.js", ""),
        ]);
        let resolved = resolve_from(&fs, "pkg", "/app/src/deep/main.js").unwrap();
        assert_eq!(
            resolved.path,
            PathBuf::from("/app/node_modules/pkg/index.js")
        );
    }

    #[test]
    fn resolves_bare_dot_and_dotdot_as_directories() {
        let fs = MemoryFs::new(&[
            (
                "/app/node_modules/pkg/package.json",
                r#"{"main": "main.js"}"#,
            ),
            ("/app/node_modules/pkg/main.js", ""),
            ("/app/node_modules/pkg/bin/tool.js", ""),
            ("/app/node_modules/pkg/bin/index.js", ""),
        ]);
        let parent = "/app/node_modules/pkg/bin/tool.js";
        assert_eq!(
            resolve_from(&fs, "..", parent).unwrap().path,
            PathBuf::from("/app/node_modules/pkg/main.js")
        );
        assert_eq!(
            resolve_from(&fs, ".", parent).unwrap().path,
            PathBuf::from("/app/node_modules/pkg/bin/index.js")
        );
    }

    #[test]
    fn reports_optional_dependencies_from_package_json() {
        let fs = MemoryFs::new(&[
            (
                "/app/node_modules/pkg/package.json",
                r#"{"optionalDependencies": {"native-helper": "1"}, "peerDependenciesMeta": {"jiti": {"optional": true}}}"#,
            ),
            ("/app/node_modules/pkg/lib/x.js", ""),
        ]);
        let resolver = Resolver::new(&fs);
        let optional = resolver.optional_dependencies(Path::new("/app/node_modules/pkg/lib/x.js"));
        assert!(is_optional_dependency("native-helper", &optional));
        assert!(is_optional_dependency("jiti/sub", &optional));
        assert!(!is_optional_dependency("lodash", &optional));
    }

    #[test]
    fn format_follows_package_scope_and_extension_rules() {
        let esm_app = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            ("/app/main.js", ""),
            ("/app/helper.js", ""),
            ("/app/sub/package.json", r#"{"name": "sub"}"#),
            ("/app/sub/helper.js", ""),
            ("/app/node_modules/pkg/helper.js", ""),
            ("/app/main.ts", ""),
            ("/app/main.mts", ""),
            ("/app/main.cts", ""),
            ("/app/legacy/package.json", r#"{"type": "commonjs"}"#),
            ("/app/legacy/main.ts", ""),
        ]);
        assert_eq!(
            resolve_from(&esm_app, "./helper.js", "/app/main.js")
                .unwrap()
                .format,
            Format::Esm
        );
        for (path, expected) in [
            ("/app/sub/helper.js", Format::CommonJs),
            ("/app/node_modules/pkg/helper.js", Format::CommonJs),
            ("/app/main.ts", Format::Esm),
            ("/app/main.mts", Format::Esm),
            ("/app/main.cts", Format::CommonJs),
            ("/app/legacy/main.ts", Format::CommonJs),
        ] {
            assert_eq!(format_of(Path::new(path), &esm_app), Ok(expected), "{path}");
        }

        let root_esm = MemoryFs::new(&[
            ("/package.json", r#"{"type": "module"}"#),
            ("/app/helper.js", ""),
        ]);
        assert_eq!(
            format_of(Path::new("/app/helper.js"), &root_esm),
            Ok(Format::Esm)
        );
    }

    #[test]
    fn typescript_modules_are_javascript_but_declarations_are_not() {
        assert!(is_javascript(Path::new("/app/main.ts")));
        assert!(is_javascript(Path::new("/app/main.mts")));
        assert!(is_javascript(Path::new("/app/main.cts")));
        assert!(is_javascript(Path::new("/app/main.tsx")));
        assert!(!is_javascript(Path::new("/app/types.d.ts")));
        assert!(!is_javascript(Path::new("/app/types.d.mts")));
        assert!(!is_javascript(Path::new("/app/types.d.cts")));
    }

    #[test]
    fn node_module_paths_follow_node_search_order() {
        assert_eq!(
            node_module_paths(Path::new("/app/src")),
            vec![
                PathBuf::from("/app/src/node_modules"),
                PathBuf::from("/app/node_modules"),
                PathBuf::from("/node_modules"),
            ]
        );
        assert_eq!(
            node_module_paths(Path::new("/app/node_modules/pkg")),
            vec![
                PathBuf::from("/app/node_modules/pkg/node_modules"),
                PathBuf::from("/app/node_modules"),
                PathBuf::from("/node_modules"),
            ]
        );
    }

    #[test]
    fn node_modules_is_detected_by_path_component() {
        assert!(is_under_node_modules(Path::new(
            "/app/node_modules/pkg/index.ts"
        )));
        assert!(!is_under_node_modules(Path::new(
            "/app/node_modules_cache/index.ts"
        )));
        assert!(!is_under_node_modules(Path::new(
            "/app/mynode_modules/index.ts"
        )));
    }

    #[test]
    fn resolves_native_addons() {
        let fs = MemoryFs::new(&[("/app/main.js", ""), ("/app/addon.node", "")]);
        let resolved = resolve_from(&fs, "./addon.node", "/app/main.js").unwrap();
        assert_eq!(resolved.path, PathBuf::from("/app/addon.node"));
        assert_eq!(resolved.format, Format::Native);
        let with_extension = MemoryFs::new(&[("/app/main.js", ""), ("/app/addon.node", "")]);
        assert_eq!(
            resolve_from(&with_extension, "./addon", "/app/main.js")
                .unwrap()
                .path,
            PathBuf::from("/app/addon.node")
        );
    }

    #[test]
    fn errors_render_paths_through_the_caller() {
        let invalid = Error::InvalidPackage {
            path: PathBuf::from("/app/package.json"),
            message: "bad json".to_owned(),
        };
        assert_eq!(invalid.to_string(), "invalid /app/package.json: bad json");
        assert_eq!(
            invalid.message(|path| path.display().to_string().replace('/', "\\")),
            "invalid \\app\\package.json: bad json"
        );
    }

    #[test]
    fn missing_modules_are_not_found() {
        let fs = MemoryFs::new(&[("/app/main.js", "")]);
        assert_eq!(
            resolve_from(&fs, "./nope", "/app/main.js"),
            Err(Error::NotFound)
        );
        assert_eq!(
            resolve_from(&fs, "nope", "/app/main.js"),
            Err(Error::NotFound)
        );
    }

    #[test]
    fn top_level_null_exports_falls_back_to_main_while_nested_null_blocks_subpath() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/node_modules/null-exports/package.json",
                r#"{"name": "null-exports", "main": "./entry.js", "exports": null}"#,
            ),
            ("/app/node_modules/null-exports/entry.js", ""),
            ("/app/node_modules/null-exports/sub.js", ""),
            (
                "/app/node_modules/blocked/package.json",
                r#"{"name": "blocked", "exports": {".": "./index.js", "./internal": null}}"#,
            ),
            ("/app/node_modules/blocked/index.js", ""),
            ("/app/node_modules/blocked/internal.js", ""),
        ]);
        assert_eq!(
            resolve_from(&fs, "null-exports", "/app/main.js")
                .unwrap()
                .path,
            PathBuf::from("/app/node_modules/null-exports/entry.js")
        );
        assert_eq!(
            resolve_from(&fs, "null-exports/sub", "/app/main.js")
                .unwrap()
                .path,
            PathBuf::from("/app/node_modules/null-exports/sub.js")
        );
        assert_eq!(
            resolve_from(&fs, "blocked", "/app/main.js").unwrap().path,
            PathBuf::from("/app/node_modules/blocked/index.js")
        );
        assert_eq!(
            resolve_from(&fs, "blocked/internal", "/app/main.js"),
            Err(Error::NotExported {
                subpath: "internal".to_owned()
            })
        );
    }

    #[test]
    fn default_conditions_include_node_addons_and_additive_custom_conditions() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/node_modules/addons/package.json",
                r#"{"exports":{".":{"node-addons":"./addon.js","node":"./node.js"}}}"#,
            ),
            ("/app/node_modules/addons/addon.js", ""),
            ("/app/node_modules/addons/node.js", ""),
            (
                "/app/node_modules/dual/package.json",
                r#"{"exports":{".":{"import":"./esm.js","require":"./cjs.js"}}}"#,
            ),
            ("/app/node_modules/dual/esm.js", ""),
            ("/app/node_modules/dual/cjs.js", ""),
        ]);

        // `node-addons` is active by default for both require and import.
        for conditions in [Conditions::require(), Conditions::import()] {
            assert_eq!(
                resolve_with_conditions("addons", Path::new("/app/main.js"), &fs, conditions)
                    .unwrap()
                    .path,
                PathBuf::from("/app/node_modules/addons/addon.js")
            );
        }

        // Custom `--conditions` are additive (they keep `node-addons` and can enable `import`/`require`).
        let custom = ["custom".to_owned()];
        assert_eq!(
            resolve_with_conditions(
                "addons",
                Path::new("/app/main.js"),
                &fs,
                Conditions::with_custom(false, &custom),
            )
            .unwrap()
            .path,
            PathBuf::from("/app/node_modules/addons/addon.js")
        );

        let import_custom = ["import".to_owned()];
        assert_eq!(
            resolve_with_conditions(
                "dual",
                Path::new("/app/main.js"),
                &fs,
                Conditions::with_custom(false, &import_custom),
            )
            .unwrap()
            .path,
            PathBuf::from("/app/node_modules/dual/esm.js")
        );

        let require_custom = ["require".to_owned()];
        assert!(Conditions::with_custom(true, &require_custom).accepts("require"));
        assert!(Conditions::require().accepts("node-addons"));
        assert!(Conditions::import().accepts("node-addons"));
        assert!(Conditions::require().accepts("module-sync"));
        assert!(Conditions::import().accepts("module-sync"));
    }

    #[test]
    fn matched_null_condition_blocks_resolution_in_exports_and_imports() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/package.json",
                r##"{
                    "imports": {
                        "#blocked": {"custom": null, "default": "./fallback.js"},
                        "#array-fb": [{"custom": null, "default": "./inner.js"}, "./fallback.js"]
                    }
                }"##,
            ),
            ("/app/fallback.js", ""),
            ("/app/inner.js", ""),
            (
                "/app/node_modules/pkg/package.json",
                r#"{
                    "exports": {
                        ".": {"custom": null, "default": "./fallback.js"},
                        "./array": [{"custom": null, "default": "./inner.js"}, "./fallback.js"]
                    }
                }"#,
            ),
            ("/app/node_modules/pkg/fallback.js", ""),
            ("/app/node_modules/pkg/inner.js", ""),
        ]);
        let custom = ["custom".to_owned()];
        let with_custom = Conditions::with_custom(false, &custom);

        assert_eq!(
            resolve_with_conditions("pkg", Path::new("/app/main.js"), &fs, with_custom),
            Err(Error::NotExported {
                subpath: String::new(),
            })
        );
        assert_eq!(
            resolve_from(&fs, "pkg", "/app/main.js").unwrap().path,
            PathBuf::from("/app/node_modules/pkg/fallback.js")
        );
        assert_eq!(
            resolve_with_conditions("pkg/array", Path::new("/app/main.js"), &fs, with_custom)
                .unwrap()
                .path,
            PathBuf::from("/app/node_modules/pkg/fallback.js")
        );
        assert_eq!(
            resolve_from(&fs, "pkg/array", "/app/main.js").unwrap().path,
            PathBuf::from("/app/node_modules/pkg/inner.js")
        );

        assert_eq!(
            resolve_with_conditions("#blocked", Path::new("/app/main.js"), &fs, with_custom),
            Err(Error::NotFound)
        );
        assert_eq!(
            resolve_from(&fs, "#blocked", "/app/main.js").unwrap().path,
            PathBuf::from("/app/fallback.js")
        );
        assert_eq!(
            resolve_with_conditions("#array-fb", Path::new("/app/main.js"), &fs, with_custom)
                .unwrap()
                .path,
            PathBuf::from("/app/fallback.js")
        );
        assert_eq!(
            resolve_from(&fs, "#array-fb", "/app/main.js").unwrap().path,
            PathBuf::from("/app/inner.js")
        );
    }

    #[test]
    fn mixed_exports_keys_and_primitive_top_level_exports_match_node() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/node_modules/mixed/package.json",
                r#"{"type":"module","exports":{".":"./a.js","default":"./b.js"}}"#,
            ),
            ("/app/node_modules/mixed/a.js", ""),
            ("/app/node_modules/mixed/b.js", ""),
            (
                "/app/node_modules/bool-exports/package.json",
                r#"{"main":"./a.js","exports":false}"#,
            ),
            ("/app/node_modules/bool-exports/a.js", ""),
            (
                "/app/node_modules/empty-array/package.json",
                r#"{"main":"./a.js","exports":[]}"#,
            ),
            ("/app/node_modules/empty-array/a.js", ""),
        ]);

        assert!(matches!(
            resolve_from(&fs, "mixed", "/app/main.js"),
            Err(Error::InvalidPackage { .. })
        ));
        // Direct file format lookup still succeeds on a package with mixed exports keys.
        assert_eq!(
            format_of(Path::new("/app/node_modules/mixed/a.js"), &fs),
            Ok(Format::Esm)
        );
        // Non-object/non-string/non-array top-level `exports` falls back to `main`.
        assert_eq!(
            resolve_from(&fs, "bool-exports", "/app/main.js")
                .unwrap()
                .path,
            PathBuf::from("/app/node_modules/bool-exports/a.js")
        );
        // Empty `exports: []` does NOT fall back to `main`.
        assert_eq!(
            resolve_from(&fs, "empty-array", "/app/main.js"),
            Err(Error::NotExported {
                subpath: String::new(),
            })
        );
    }

    #[test]
    fn external_mount_segment_isolates_package_scope_and_node_modules_walk() {
        let fs = MemoryFs::new(&[
            ("/__thinpack__/package.json", r#"{"type":"module"}"#),
            (
                "/__thinpack__/node_modules/app-only/package.json",
                r#"{"name":"app-only"}"#,
            ),
            ("/__thinpack__/node_modules/app-only/index.js", ""),
            (
                "/__thinpack__/.thinpack-external/0/packages/shared/index.js",
                "",
            ),
            (
                "/__thinpack__/.thinpack-external/0/node_modules/ext-dep/index.js",
                "",
            ),
        ]);
        let ext_file = Path::new("/__thinpack__/.thinpack-external/0/packages/shared/index.js");
        // Must not inherit `/__thinpack__/package.json`'s `"type": "module"`.
        assert_eq!(format_of(ext_file, &fs), Ok(Format::CommonJs));
        // Must find `ext-dep` inside mount 0 without walking past `.thinpack-external`.
        assert_eq!(
            resolve_from(&fs, "ext-dep", ext_file.to_str().unwrap())
                .unwrap()
                .path,
            PathBuf::from("/__thinpack__/.thinpack-external/0/node_modules/ext-dep/index.js")
        );
        assert_eq!(
            resolve_from(&fs, "app-only", ext_file.to_str().unwrap()),
            Err(Error::NotFound)
        );
        assert_eq!(
            node_module_paths(ext_file.parent().unwrap()),
            vec![
                PathBuf::from("/__thinpack__/.thinpack-external/0/packages/shared/node_modules"),
                PathBuf::from("/__thinpack__/.thinpack-external/0/packages/node_modules"),
                PathBuf::from("/__thinpack__/.thinpack-external/0/node_modules"),
            ]
        );
    }

    #[cfg(unix)]
    struct TempDirGuard(PathBuf);

    #[cfg(unix)]
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[cfg(unix)]
    fn make_temp_dir(label: &str) -> (TempDirGuard, PathBuf) {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "thinpack-resolve-{label}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = HostFs.realpath(&dir).unwrap();
        (TempDirGuard(dir), root)
    }

    #[cfg(unix)]
    fn write_fixture(root: &Path, rel: &str, text: &str) -> PathBuf {
        let full = root.join(rel);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(&full, text).unwrap();
        full
    }

    #[cfg(unix)]
    #[test]
    fn canonicalizes_pnpm_symlinks_and_peer_deps() {
        use std::os::unix::fs::symlink;

        let (_guard, root) = make_temp_dir("pnpm");
        let main = write_fixture(&root, "main.js", "");
        let shared_dir = root.join("node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg");
        write_fixture(
            &root,
            "node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg/package.json",
            r#"{"name":"shared-pkg","exports":{".":"./index.js"}}"#,
        );
        let shared_index = write_fixture(
            &root,
            "node_modules/.pnpm/shared-pkg@1.0.0/node_modules/shared-pkg/index.js",
            "",
        );
        let pkg_a_dir = root.join("node_modules/.pnpm/pkg-a@1.0.0/node_modules/pkg-a");
        write_fixture(
            &root,
            "node_modules/.pnpm/pkg-a@1.0.0/node_modules/pkg-a/package.json",
            r#"{"name":"pkg-a"}"#,
        );
        let pkg_a_index = write_fixture(
            &root,
            "node_modules/.pnpm/pkg-a@1.0.0/node_modules/pkg-a/index.js",
            "",
        );
        let peer_dir = root.join("node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only");
        write_fixture(
            &root,
            "node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only/package.json",
            r#"{"name":"peer-only"}"#,
        );
        let peer_index = write_fixture(
            &root,
            "node_modules/.pnpm/peer-only@1.0.0/node_modules/peer-only/index.js",
            "",
        );

        for (target, link) in [
            (
                ".pnpm/shared-pkg@1.0.0/node_modules/shared-pkg",
                "node_modules/shared-pkg",
            ),
            (".pnpm/pkg-a@1.0.0/node_modules/pkg-a", "node_modules/pkg-a"),
            (
                "../../shared-pkg@1.0.0/node_modules/shared-pkg",
                "node_modules/.pnpm/pkg-a@1.0.0/node_modules/shared-pkg",
            ),
            (
                "../../peer-only@1.0.0/node_modules/peer-only",
                "node_modules/.pnpm/pkg-a@1.0.0/node_modules/peer-only",
            ),
        ] {
            symlink(target, root.join(link)).unwrap();
        }

        let resolver = Resolver::new(&HostFs);
        let (from_main, crossed_main) = resolver
            .resolve_path_traced("shared-pkg", &main, Conditions::require())
            .unwrap();
        assert_eq!(from_main, shared_index);
        assert!(crossed_main);

        let (resolved_pkg_a, _) = resolver
            .resolve_path_traced("pkg-a", &main, Conditions::require())
            .unwrap();
        assert_eq!(resolved_pkg_a, pkg_a_index);

        let (from_pkg_a, crossed_pkg_a) = resolver
            .resolve_path_traced("shared-pkg", &resolved_pkg_a, Conditions::require())
            .unwrap();
        assert_eq!(from_pkg_a, shared_index);
        assert!(crossed_pkg_a);
        assert_eq!(
            resolver.resolve_path("peer-only", &resolved_pkg_a).unwrap(),
            peer_index
        );
        assert!(
            resolver
                .manifests()
                .contains(&shared_dir.join("package.json"))
        );
        assert!(
            !resolver
                .manifests()
                .contains(&root.join("node_modules/shared-pkg/package.json"))
        );

        let symlinks = resolver.symlinks();
        assert_eq!(
            symlinks.get(&root.join("node_modules/shared-pkg")),
            Some(&shared_dir)
        );
        assert_eq!(
            symlinks.get(&root.join("node_modules/pkg-a")),
            Some(&pkg_a_dir)
        );
        assert_eq!(
            symlinks.get(&root.join("node_modules/.pnpm/pkg-a@1.0.0/node_modules/shared-pkg")),
            Some(&shared_dir)
        );
        assert_eq!(
            symlinks.get(&root.join("node_modules/.pnpm/pkg-a@1.0.0/node_modules/peer-only")),
            Some(&peer_dir)
        );
    }

    #[cfg(unix)]
    #[test]
    fn canonicalizes_file_and_manifest_symlinks() {
        use std::os::unix::fs::symlink;

        let (_guard, root) = make_temp_dir("files");
        let main = write_fixture(&root, "main.js", "");

        write_fixture(&root, "cjs/package.json", r#"{"type":"commonjs"}"#);
        let cjs_caller = write_fixture(&root, "cjs/caller.js", "");
        write_fixture(&root, "esm/package.json", r#"{"type":"module"}"#);
        let esm_target = write_fixture(&root, "esm/mod.js", "");
        symlink("../esm/mod.js", root.join("cjs/link.js")).unwrap();

        write_fixture(&root, "pj-other/package.json", r#"{"main":"./m.js"}"#);
        write_fixture(&root, "pj-other/m.js", "");
        let pj_real_m = write_fixture(&root, "pj-real/m.js", "");
        symlink(
            "../pj-other/package.json",
            root.join("pj-real/package.json"),
        )
        .unwrap();

        let live_esm =
            resolve_with_conditions("./link.js", &cjs_caller, &HostFs, Conditions::import())
                .unwrap();
        assert_eq!(
            live_esm,
            Resolved {
                path: esm_target,
                format: Format::Esm,
            }
        );

        let resolver = Resolver::new(&HostFs);
        assert_eq!(
            resolver.resolve_path("./pj-real", &main).unwrap(),
            pj_real_m
        );
        assert!(
            resolver
                .manifests()
                .contains(&root.join("pj-other/package.json"))
        );
        assert!(
            !resolver
                .manifests()
                .contains(&root.join("pj-real/package.json"))
        );
    }

    #[test]
    fn strip_windows_verbatim_prefix_handles_drive_unc_and_volume_paths() {
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\RUNNER~1\app.js")),
            PathBuf::from(r"C:\Users\RUNNER~1\app.js")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\d:\pkg\index.js")),
            PathBuf::from(r"d:\pkg\index.js")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\file.js")),
            PathBuf::from(r"\\?\UNC\server\share\file.js")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\Volume{01234567}\app.js")),
            PathBuf::from(r"\\?\Volume{01234567}\app.js")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"C:\Users\RUNNER~1\app.js")),
            PathBuf::from(r"C:\Users\RUNNER~1\app.js")
        );
        assert!(is_windows_volume_guid(Path::new(
            r"\\?\Volume{01234567-89ab-cdef}\"
        )));
        assert!(is_windows_volume_guid(Path::new(
            r"\??\VOLUME{01234567-89ab-cdef}\"
        )));
        assert!(!is_windows_volume_guid(Path::new(r"\\?\C:\Users\RUNNER~1")));
    }

    #[test]
    fn realpath_walk_preserves_non_symlink_components_and_resolves_symlinks() {
        let mut entries: BTreeMap<PathBuf, LinkEntry> = [
            ("/", LinkEntry::Dir),
            ("/Users", LinkEntry::Dir),
            ("/Users/RUNNER~1", LinkEntry::Dir),
            ("/Users/RUNNER~1/app", LinkEntry::Dir),
            ("/Users/RUNNER~1/app/main.js", LinkEntry::File),
            ("/Users/RUNNER~1/app/node_modules", LinkEntry::Dir),
            ("/Users/RUNNER~1/app/node_modules/.pnpm", LinkEntry::Dir),
            ("/Users/RUNNER~1/app/node_modules/.pnpm/pkg", LinkEntry::Dir),
            (
                "/Users/RUNNER~1/app/node_modules/.pnpm/pkg/index.js",
                LinkEntry::File,
            ),
            ("/Users/RUNNER~1/app/node_modules/pkg", LinkEntry::Symlink),
            ("/Users/RUNNER~1/other", LinkEntry::Dir),
            ("/Users/RUNNER~1/other/sibling.js", LinkEntry::File),
            ("/Users/RUNNER~1/app/dir-link", LinkEntry::Symlink),
            ("/Users/RUNNER~1/other/sub", LinkEntry::Dir),
            ("/Users/RUNNER~1/app/chained", LinkEntry::Symlink),
            ("/Users/RUNNER~1/app/loop-a", LinkEntry::Symlink),
            ("/Users/RUNNER~1/app/loop-b", LinkEntry::Symlink),
            ("/Users/RUNNER~1/app/vol-mount", LinkEntry::Symlink),
            ("/Users/RUNNER~1/app/vol-mount/data.js", LinkEntry::File),
        ]
        .into_iter()
        .map(|(p, k)| (PathBuf::from(p), k))
        .collect();
        let links: BTreeMap<PathBuf, PathBuf> = [
            ("/Users/RUNNER~1/app/node_modules/pkg", ".pnpm/pkg"),
            ("/Users/RUNNER~1/app/dir-link", "../other/sub"),
            (
                "/Users/RUNNER~1/app/chained",
                "/Users/RUNNER~1/app/node_modules/pkg",
            ),
            ("/Users/RUNNER~1/app/loop-a", "./loop-b"),
            ("/Users/RUNNER~1/app/loop-b", "./loop-a"),
            ("/Users/RUNNER~1/app/vol-mount", r"\\?\Volume{01234567}\"),
        ]
        .into_iter()
        .map(|(l, t)| (PathBuf::from(l), PathBuf::from(t)))
        .collect();
        let walk = |entries: &BTreeMap<PathBuf, LinkEntry>, input: &str| {
            realpath_walk(
                Path::new(input),
                |c| {
                    entries
                        .get(c)
                        .copied()
                        .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
                },
                |c| {
                    links
                        .get(c)
                        .cloned()
                        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))
                },
            )
        };

        for (input, expected) in [
            ("/Users/RUNNER~1/app/main.js", "/Users/RUNNER~1/app/main.js"),
            (
                "/Users/RUNNER~1/app/node_modules/pkg/index.js",
                "/Users/RUNNER~1/app/node_modules/.pnpm/pkg/index.js",
            ),
            (
                "/Users/RUNNER~1/app/chained/index.js",
                "/Users/RUNNER~1/app/node_modules/.pnpm/pkg/index.js",
            ),
            (
                "/Users/RUNNER~1/app/dir-link/../sibling.js",
                "/Users/RUNNER~1/other/sibling.js",
            ),
            (
                "/Users/RUNNER~1/app/vol-mount/data.js",
                "/Users/RUNNER~1/app/vol-mount/data.js",
            ),
            ("/", "/"),
        ] {
            assert_eq!(walk(&entries, input).unwrap(), PathBuf::from(expected));
        }
        for (input, kind) in [
            ("/Users/RUNNER~1/app/missing.js", io::ErrorKind::NotFound),
            ("", io::ErrorKind::NotFound),
            (
                "/Users/RUNNER~1/app/main.js/../main.js",
                io::ErrorKind::NotADirectory,
            ),
        ] {
            assert_eq!(walk(&entries, input).unwrap_err().kind(), kind, "{input}");
        }
        assert!(walk(&entries, "/Users/RUNNER~1/app/loop-a").is_err());
        entries.remove(Path::new("/"));
        assert_eq!(
            walk(&entries, "/").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn memory_fs_virtual_paths_resolve_without_spurious_symlinks() {
        let fs = MemoryFs::new(&[
            ("/app/src/main.js", ""),
            ("/app/src/util.js", ""),
            ("/app/shared/helper.js", ""),
            (
                "/app/node_modules/@scope/pkg/package.json",
                r#"{"name":"@scope/pkg","main":"index.js"}"#,
            ),
            ("/app/node_modules/@scope/pkg/index.js", ""),
        ]);
        let resolver = Resolver::new(&fs);
        assert_eq!(
            resolver
                .resolve_path("./util", Path::new("/app/src/main.js"))
                .unwrap(),
            PathBuf::from("/app/src/util.js")
        );
        assert_eq!(
            resolver
                .resolve_path("../shared/helper", Path::new("/app/src/main.js"))
                .unwrap(),
            PathBuf::from("/app/shared/helper.js")
        );
        assert_eq!(
            resolver
                .resolve_path("@scope/pkg", Path::new("/app/src/main.js"))
                .unwrap(),
            PathBuf::from("/app/node_modules/@scope/pkg/index.js")
        );
        assert!(resolver.symlinks().is_empty());
        assert_eq!(
            resolver
                .realpath(Path::new("/app/src/../src/main.js"))
                .unwrap(),
            PathBuf::from("/app/src/main.js")
        );
    }

    #[cfg(unix)]
    #[test]
    fn realpath_host_walk_matches_host_symlinks_and_parent_traversal() {
        use std::os::unix::fs::symlink;

        let (_guard, root) = make_temp_dir("host-walk");
        let target = write_fixture(&root, "real/nested/file.js", "");
        let sibling = write_fixture(&root, "real/sibling.js", "");
        symlink("real/nested", root.join("link-dir")).unwrap();
        symlink("link-dir/file.js", root.join("link-file.js")).unwrap();

        assert_eq!(realpath_host_walk(&target).unwrap(), target);
        assert_eq!(
            realpath_host_walk(&root.join("link-file.js")).unwrap(),
            target
        );
        assert_eq!(
            realpath_host_walk(&root.join("link-dir/../sibling.js")).unwrap(),
            sibling
        );
        assert_eq!(
            realpath_host_walk(&root.join("does-not-exist.js"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn esm_resolution_applies_whatwg_url_decoding_and_query_stripping_without_affecting_cjs() {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", ""),
            ("/app/main.cjs", ""),
            ("/app/has space.mjs", ""),
            ("/app/a#b.mjs", ""),
            ("/app/a?b.mjs", ""),
            ("/app/café.mjs", ""),
            ("/app/rand.mjs", ""),
            ("/app/a%20b.cjs", ""),
            ("/app/a?b.cjs", ""),
            ("/app/node_modules/pkg/index.mjs", ""),
        ]);

        let esm = |spec: &str| {
            resolve_with_conditions(spec, Path::new("/app/main.mjs"), &fs, Conditions::import())
        };
        let cjs = |spec: &str| {
            resolve_with_conditions(spec, Path::new("/app/main.cjs"), &fs, Conditions::require())
        };

        // ESM decodes %XX and strips ?query / #fragment for filesystem lookup.
        assert_eq!(
            esm("./has%20space.mjs").unwrap().path,
            PathBuf::from("/app/has space.mjs")
        );
        assert_eq!(
            esm("./has space.mjs").unwrap().path,
            PathBuf::from("/app/has space.mjs")
        );
        assert_eq!(
            esm("./a%23b.mjs").unwrap().path,
            PathBuf::from("/app/a#b.mjs")
        );
        assert_eq!(
            esm("./a%3fb.mjs").unwrap().path,
            PathBuf::from("/app/a?b.mjs")
        );
        assert_eq!(
            esm("./caf%C3%A9.mjs").unwrap().path,
            PathBuf::from("/app/café.mjs")
        );
        assert_eq!(
            esm("./rand.mjs?a=1").unwrap().path,
            PathBuf::from("/app/rand.mjs")
        );
        assert_eq!(
            esm("./rand.mjs#frag").unwrap().path,
            PathBuf::from("/app/rand.mjs")
        );
        assert_eq!(
            esm("./rand.mjs?a=1#frag").unwrap().path,
            PathBuf::from("/app/rand.mjs")
        );
        assert_eq!(
            esm("./sub/%2e%2e/rand.mjs?x=1").unwrap().path,
            PathBuf::from("/app/rand.mjs")
        );
        assert_eq!(
            esm("file:///app/has%20space.mjs?a=1").unwrap().path,
            PathBuf::from("/app/has space.mjs")
        );

        // Encoded path separators are rejected in ESM.
        assert!(matches!(esm("./sub%2frand.mjs"), Err(Error::NotFound)));
        assert!(matches!(esm("./sub%5Crand.mjs"), Err(Error::NotFound)));
        assert!(matches!(
            esm("file:///app/sub%2frand.mjs"),
            Err(Error::NotFound)
        ));

        // Bare package specifiers do not strip query strings.
        assert!(matches!(esm("pkg?a=1"), Err(Error::NotFound)));

        // CJS require MUST treat %XX and ? literally without URL decoding or stripping.
        assert_eq!(
            cjs("./a%20b.cjs").unwrap().path,
            PathBuf::from("/app/a%20b.cjs")
        );
        assert_eq!(
            cjs("./a?b.cjs").unwrap().path,
            PathBuf::from("/app/a?b.cjs")
        );
        assert!(matches!(cjs("./has%20space.mjs"), Err(Error::NotFound)));
        assert!(matches!(cjs("./rand.mjs?a=1"), Err(Error::NotFound)));
    }

    #[test]
    fn package_type_of_distinguishes_explicit_and_omitted_types() {
        let fs = MemoryFs::new(&[
            ("/esm/package.json", r#"{"type":"module"}"#),
            ("/esm/index.js", ""),
            ("/cjs/package.json", r#"{"type":"commonjs"}"#),
            ("/cjs/index.js", ""),
            ("/typeless-pkg/package.json", r#"{"name":"demo"}"#),
            ("/typeless-pkg/index.js", ""),
            ("/esm/nested-typeless/package.json", r#"{"name":"nested"}"#),
            ("/esm/nested-typeless/index.js", ""),
            ("/bare/index.js", ""),
        ]);

        assert_eq!(
            package_type_of(Path::new("/esm/index.js"), &fs),
            Ok(Some(true))
        );
        assert_eq!(
            package_type_of(Path::new("/cjs/index.js"), &fs),
            Ok(Some(false))
        );
        assert_eq!(
            package_type_of(Path::new("/typeless-pkg/index.js"), &fs),
            Ok(None)
        );
        assert_eq!(
            package_type_of(Path::new("/esm/nested-typeless/index.js"), &fs),
            Ok(None)
        );
        assert_eq!(package_type_of(Path::new("/bare/index.js"), &fs), Ok(None));
    }

    #[test]
    fn virtual_root_never_probes_host_root_package_json_or_node_modules() {
        use std::sync::Mutex;

        struct RecordingFs {
            inner: MemoryFs,
            queried: Mutex<Vec<PathBuf>>,
        }

        impl RecordingFs {
            fn new(files: &[(&str, &str)]) -> Self {
                Self {
                    inner: MemoryFs::new(files),
                    queried: Mutex::new(Vec::new()),
                }
            }

            fn queried(&self) -> Vec<PathBuf> {
                self.queried.lock().expect("lock queried").clone()
            }
        }

        impl FileSystem for RecordingFs {
            fn is_file(&self, path: &Path) -> bool {
                self.queried
                    .lock()
                    .expect("lock queried")
                    .push(path.to_path_buf());
                self.inner.is_file(path)
            }

            fn is_dir(&self, path: &Path) -> bool {
                self.queried
                    .lock()
                    .expect("lock queried")
                    .push(path.to_path_buf());
                self.inner.is_dir(path)
            }

            fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
                self.queried
                    .lock()
                    .expect("lock queried")
                    .push(path.to_path_buf());
                self.inner.read(path)
            }
        }

        // Plant a poisoned host /package.json and /node_modules/missing to prove
        // resolution inside /__thinpack__ cannot observe them at all.
        let fs = RecordingFs::new(&[
            ("/package.json", r#"{"type":"module"}"#),
            (
                "/node_modules/missing-pkg/index.js",
                "module.exports = 'host';",
            ),
            ("/__thinpack__/src/index.js", ""),
            ("/__thinpack__/node_modules/bundled/index.js", ""),
        ]);

        // package_type_of must NOT observe host /package.json.
        assert_eq!(
            package_type_of(Path::new("/__thinpack__/src/index.js"), &fs),
            Ok(None)
        );
        // Bare module resolution must resolve bundled packages inside /__thinpack__...
        assert_eq!(
            resolve_with_conditions(
                "bundled",
                Path::new("/__thinpack__/src/index.js"),
                &fs,
                Conditions::require(),
            )
            .unwrap()
            .path,
            PathBuf::from("/__thinpack__/node_modules/bundled/index.js")
        );
        // ...and MUST NOT fall through to host /node_modules.
        assert!(matches!(
            resolve_with_conditions(
                "missing-pkg",
                Path::new("/__thinpack__/src/index.js"),
                &fs,
                Conditions::require(),
            ),
            Err(Error::NotFound)
        ));
        // #imports resolution must also stop at /__thinpack__.
        assert!(matches!(
            resolve_with_conditions(
                "#missing",
                Path::new("/__thinpack__/src/index.js"),
                &fs,
                Conditions::require(),
            ),
            Err(Error::NotFound)
        ));
        // node_module_paths must terminate at /__thinpack__/node_modules.
        assert_eq!(
            node_module_paths(Path::new("/__thinpack__/src")),
            vec![
                PathBuf::from("/__thinpack__/src/node_modules"),
                PathBuf::from("/__thinpack__/node_modules"),
            ]
        );

        let queried = fs.queried();
        assert!(
            !queried
                .iter()
                .any(|p| p == Path::new("/package.json") || p.starts_with("/node_modules")),
            "escaped virtual root and probed host paths: {queried:?}"
        );
    }
}
