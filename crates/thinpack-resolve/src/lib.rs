mod json;

mod package;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLock;

use json::Json;
use package::{Live, ManifestCache, PackageJson, Pass};

pub use package::{
    declared_bin, declares_optional, is_optional_dependency, optional_dependencies, package_name,
    package_type,
};

pub trait FileSystem: Sync {
    fn is_file(&self, path: &Path) -> bool;
    fn is_dir(&self, path: &Path) -> bool;

    /// # Errors
    ///
    /// Returns the underlying [`io::Error`] when the path cannot be read.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;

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

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        (*self).read(path)
    }

    fn format_override(&self, path: &Path) -> Option<Format> {
        (*self).format_override(path)
    }

    fn custom_conditions(&self) -> &[String] {
        (*self).custom_conditions()
    }
}

#[derive(Debug)]
pub struct HostFs;

impl FileSystem for HostFs {
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }
}

/// A resolver bound to one file system for a single build pass.
///
/// [`Resolver::new`] keeps parsed package manifests for the lifetime of the
/// resolver and records every manifest whose bytes it read, so analysis carries
/// exactly those files in the payload. Runtime entry points resolve through an
/// internal pass that reads the live file system on every call and carries no
/// cache.
pub struct Resolver<'a> {
    fs: &'a dyn FileSystem,
    manifests: ManifestCache,
    files: RwLock<BTreeMap<PathBuf, bool>>,
    directories: RwLock<BTreeMap<PathBuf, bool>>,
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
            files: RwLock::default(),
            directories: RwLock::default(),
        }
    }

    /// The `package.json` paths this resolver read, in path order.
    #[must_use]
    pub fn manifests(&self) -> BTreeSet<PathBuf> {
        self.manifests.manifests()
    }

    /// The original bytes of every `package.json` this resolver read.
    #[must_use]
    pub fn into_manifest_contents(self) -> BTreeMap<PathBuf, Vec<u8>> {
        self.manifests.into_contents()
    }

    /// Checks whether `path` is a file, reusing this pass's file-system probes.
    #[must_use]
    pub fn is_file(&self, path: &Path) -> bool {
        cached_probe(&self.files, path, || self.fs.is_file(path))
    }

    /// Checks whether `path` is a directory, reusing this pass's file-system probes.
    #[must_use]
    pub fn is_dir(&self, path: &Path) -> bool {
        cached_probe(&self.directories, path, || self.fs.is_dir(path))
    }

    /// [`resolve_path`] through this pass's manifest reuse.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`resolve_path`].
    pub fn resolve_path(&self, specifier: &str, parent: &Path) -> Result<PathBuf, Error> {
        self.resolve_path_with_conditions(specifier, parent, &Conditions::require())
    }

    /// [`resolve_path_with_conditions`] through this pass's manifest reuse.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`resolve_path_with_conditions`].
    pub fn resolve_path_with_conditions(
        &self,
        specifier: &str,
        parent: &Path,
        conditions: &Conditions,
    ) -> Result<PathBuf, Error> {
        resolve_with(specifier, parent, None, self, conditions)
    }

    /// [`resolve_with_conditions`] through this pass's manifest and stat caches.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`resolve_with_conditions`].
    pub fn resolve_with_conditions_full(
        &self,
        specifier: &str,
        parent: &Path,
        conditions: &Conditions,
    ) -> Result<Resolved, Error> {
        resolve_full(specifier, parent, None, self, conditions)
    }

    /// [`format_of`] through this pass's manifest reuse.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`format_of`].
    pub fn format_of(&self, path: &Path) -> Result<Format, Error> {
        format_of_in(path, self)
    }

    /// [`package_type`] through this pass's manifest reuse.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`package_type`].
    pub fn package_type(&self, path: &Path) -> Result<Option<bool>, Error> {
        path.parent().map_or(Ok(None), |directory| {
            package::package_type_in(directory, self)
        })
    }

    /// [`optional_dependencies`] through this pass's manifest reuse.
    #[must_use]
    pub fn optional_dependencies(&self, path: &Path) -> Vec<String> {
        package::optional_dependencies_in(path, self)
    }

    /// Whether `specifier` is declared by the nearest package manifest above
    /// `path`, reusing this pass's manifest cache. `None` means no readable
    /// package scope was found.
    #[must_use]
    pub fn declared_dependency(&self, path: &Path, specifier: &str) -> Option<bool> {
        package::declared_dependency_in(path, specifier, self)
    }

    /// [`declared_bin`] through this pass's manifest reuse.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`declared_bin`].
    pub fn declared_bin(&self, manifest: &Path, name: &str) -> Result<Option<PathBuf>, Error> {
        package::declared_bin_in(manifest, name, self)
    }
}

fn cached_probe(
    cache: &RwLock<BTreeMap<PathBuf, bool>>,
    path: &Path,
    probe: impl FnOnce() -> bool,
) -> bool {
    if let Some(&exists) = cache.read().unwrap().get(path) {
        return exists;
    }
    let exists = probe();
    *cache
        .write()
        .unwrap()
        .entry(path.to_path_buf())
        .or_insert(exists)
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Conditions {
    pub import: bool,
    pub custom: Vec<String>,
}

impl Conditions {
    #[must_use]
    pub fn require() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn import() -> Self {
        Self {
            import: true,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_custom(mut self, custom: impl IntoIterator<Item = String>) -> Self {
        self.custom = custom.into_iter().collect();
        self.custom.sort_unstable();
        self.custom.dedup();
        self
    }

    #[must_use]
    pub fn accepts(&self, condition: &str) -> bool {
        match condition {
            "node" | "default" => true,
            "import" => self.import,
            "require" => !self.import,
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    NotFound,
    NotExported { subpath: String },
    Unsupported { path: PathBuf },
    InvalidPackage { path: PathBuf, message: String },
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
            Self::Unsupported { path } => format!(
                "{}: Thinpack cannot load native Node.js addons. Run the app with Node.js if it requires this addon",
                render(path)
            ),
            Self::InvalidPackage { path, message } => {
                format!("invalid {}: {message}", render(path))
            }
            Self::Io { path, message } => format!("{}: {message}", render(path)),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message(|path| path.display().to_string()))
    }
}

impl std::error::Error for Error {}

/// # Errors
///
/// Returns [`Error::NotFound`] when the specifier cannot be resolved, and the
/// parse, export-map and I/O errors reported by the walked `package.json`
/// manifests.
pub fn resolve(specifier: &str, parent: &Path, fs: &impl FileSystem) -> Result<Resolved, Error> {
    resolve_with_conditions(specifier, parent, fs, &Conditions::require())
}

/// [`resolve`] with explicit package conditions.
///
/// # Errors
///
/// Returns the same errors as [`resolve`].
pub fn resolve_with_conditions(
    specifier: &str,
    parent: &Path,
    fs: &impl FileSystem,
    conditions: &Conditions,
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
    conditions: &Conditions,
) -> Result<Resolved, Error> {
    resolve_full(specifier, parent, Some(paths), &Live::new(fs), conditions)
}

fn resolve_full<P: Pass + ?Sized>(
    specifier: &str,
    parent: &Path,
    search: Option<&[PathBuf]>,
    pass: &P,
    conditions: &Conditions,
) -> Result<Resolved, Error> {
    let path = resolve_with(specifier, parent, search, pass, conditions)?;
    let format = format_of_in(&path, pass)?;
    Ok(Resolved { path, format })
}

/// # Errors
///
/// Returns the same errors as [`resolve`], resolved with `import` conditions
/// taking precedence over `require`.
pub fn resolve_import(
    specifier: &str,
    parent: &Path,
    fs: &impl FileSystem,
) -> Result<Resolved, Error> {
    resolve_with_conditions(specifier, parent, fs, &Conditions::import())
}

/// # Errors
///
/// Returns the same errors as [`resolve`] except the module format: the
/// `package.json` ancestor walk that classifies a generic `.js` file is
/// skipped, for callers that only need the location.
pub fn resolve_path(
    specifier: &str,
    parent: &Path,
    fs: &impl FileSystem,
) -> Result<PathBuf, Error> {
    resolve_path_with_conditions(specifier, parent, fs, &Conditions::require())
}

/// [`resolve_path`] with explicit package conditions.
///
/// # Errors
///
/// Returns the same errors as [`resolve_path`].
pub fn resolve_path_with_conditions(
    specifier: &str,
    parent: &Path,
    fs: &impl FileSystem,
    conditions: &Conditions,
) -> Result<PathBuf, Error> {
    let pass = Live::new(fs);
    resolve_with(specifier, parent, None, &pass, conditions)
}

/// # Errors
///
/// Returns the same errors as [`resolve_path`], resolved with `import`
/// conditions taking precedence over `require`.
pub fn resolve_import_path(
    specifier: &str,
    parent: &Path,
    fs: &impl FileSystem,
) -> Result<PathBuf, Error> {
    resolve_path_with_conditions(specifier, parent, fs, &Conditions::import())
}

fn resolve_with<P: Pass + ?Sized>(
    specifier: &str,
    parent: &Path,
    search: Option<&[PathBuf]>,
    pass: &P,
    conditions: &Conditions,
) -> Result<PathBuf, Error> {
    if specifier.starts_with('#') {
        return resolve_package_import(specifier, parent, pass, conditions);
    }
    // A leading `/` is rooted on Unix and virtual `/app` paths on Windows are
    // not host-absolute (they have no drive), but they are still absolute
    // specifiers, not package names.
    if Path::new(specifier).is_absolute() || specifier.starts_with('/') {
        return load_path(&normalize(Path::new(specifier)), pass);
    }
    if matches!(specifier, "." | "..")
        || specifier.starts_with("./")
        || specifier.starts_with("../")
    {
        if let Some(paths) = search {
            for path in paths {
                match load_path(&path.join(specifier), pass) {
                    Ok(path) => return Ok(path),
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
    conditions: &Conditions,
) -> Result<PathBuf, Error> {
    let base = parent.parent().unwrap_or_else(|| Path::new("/"));
    package::with_package_scope(base, pass, |directory, manifest| {
        let target = manifest
            .imports()
            .and_then(|imports| package::resolve_import(imports, specifier, conditions))
            .ok_or(Error::NotFound)?;
        if target.starts_with("./") {
            return load_path(&normalize(&directory.join(target)), pass);
        }
        if target.starts_with("../") {
            return Err(Error::NotFound);
        }
        resolve_with(&target, &directory.join("index.js"), None, pass, conditions)
    })?
    .ok_or(Error::NotFound)?
}

fn load_package<P: Pass + ?Sized>(
    specifier: &str,
    parent: &Path,
    search: Option<&[PathBuf]>,
    pass: &P,
    conditions: &Conditions,
) -> Result<PathBuf, Error> {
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
    let directories: Vec<PathBuf> = search.map_or_else(
        || node_module_paths(base),
        |paths| {
            paths
                .iter()
                .flat_map(|path| node_module_paths(path))
                .collect()
        },
    );
    for directory in directories {
        let directory = directory.join(name);
        if !pass.is_dir(&directory) {
            continue;
        }
        let (has_exports, result) =
            pass.with_package(&directory.join("package.json"), |manifest| {
                manifest.and_then(PackageJson::exports).map_or_else(
                    || {
                        let main = manifest.and_then(PackageJson::main);
                        (
                            false,
                            resolve_legacy_package(&directory, main, subpath, pass),
                        )
                    },
                    |exports| {
                        (
                            true,
                            resolve_export(&directory, exports, subpath, conditions, pass),
                        )
                    },
                )
            })?;
        // A legacy miss may fall through to the next explicit directory.
        if search.is_some() && !has_exports && matches!(result, Err(Error::NotFound)) {
            continue;
        }
        return result;
    }
    Err(Error::NotFound)
}

fn resolve_export<P: Pass + ?Sized>(
    directory: &Path,
    exports: &Json,
    subpath: &str,
    conditions: &Conditions,
    pass: &P,
) -> Result<PathBuf, Error> {
    let target = package::resolve_subpath(exports, subpath, conditions).ok_or_else(|| {
        Error::NotExported {
            subpath: subpath.to_owned(),
        }
    })?;
    let path = directory.join(target);
    load_file(&path, pass).ok_or(Error::NotFound)
}

fn resolve_legacy_package<P: Pass + ?Sized>(
    directory: &Path,
    main: Option<&str>,
    subpath: &str,
    pass: &P,
) -> Result<PathBuf, Error> {
    if subpath.is_empty() {
        return load_package_entry(directory, main, pass)?.ok_or(Error::NotFound);
    }

    load_path(&directory.join(subpath), pass)
}

fn load_path<P: Pass + ?Sized>(path: &Path, pass: &P) -> Result<PathBuf, Error> {
    load_file_or_directory(path, pass)?.ok_or(Error::NotFound)
}

fn load_file_or_directory<P: Pass + ?Sized>(
    path: &Path,
    pass: &P,
) -> Result<Option<PathBuf>, Error> {
    // `main` may point outside its directory; the runtime's virtual file system only
    // knows normalized paths, so normalize before looking the joined path up.
    let path = normalize(path);
    if let Some(path) = load_file(&path, pass) {
        return Ok(Some(path));
    }
    if pass.is_dir(&path) {
        return load_directory(&path, pass);
    }
    Ok(None)
}

fn load_file<P: Pass + ?Sized>(path: &Path, pass: &P) -> Option<PathBuf> {
    // Export targets and `main` may carry `.` segments, and the payload's virtual
    // file system only knows normalized paths.
    let path = normalize(path);
    if pass.is_file(&path) {
        return Some(path);
    }

    for extension in ["js", "json", "node", "cjs", "mjs"] {
        let candidate = append_extension(&path, extension);
        if pass.is_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn load_directory<P: Pass + ?Sized>(directory: &Path, pass: &P) -> Result<Option<PathBuf>, Error> {
    pass.with_package(&directory.join("package.json"), |manifest| {
        load_package_entry(directory, manifest.and_then(PackageJson::main), pass)
    })?
}

fn load_package_entry<P: Pass + ?Sized>(
    directory: &Path,
    main: Option<&str>,
    pass: &P,
) -> Result<Option<PathBuf>, Error> {
    if let Some(main) = main
        && let Some(path) = load_file_or_directory(&directory.join(main), pass)?
    {
        return Ok(Some(path));
    }
    Ok(load_index(directory, pass))
}

fn load_index<P: Pass + ?Sized>(directory: &Path, pass: &P) -> Option<PathBuf> {
    for name in ["index.js", "index.json", "index.node"] {
        let path = directory.join(name);
        if pass.is_file(&path) {
            return Some(normalize(&path));
        }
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

/// # Errors
///
/// Returns the manifest errors raised while looking for the nearest
/// `package.json`.
pub fn format_of(path: &Path, fs: &impl FileSystem) -> Result<Format, Error> {
    format_of_in(path, &Live::new(fs))
}

fn format_of_in<P: Pass + ?Sized>(path: &Path, pass: &P) -> Result<Format, Error> {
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

/// Returns the `node_modules` lookup directories, nearest first.
///
/// A directory already named `node_modules` does not gain a nested entry,
/// matching Node's `Module._nodeModulePaths`.
#[must_use]
pub fn node_module_paths(from: &Path) -> Vec<PathBuf> {
    let from = normalize(from);
    from.ancestors()
        .filter(|directory| !directory.as_os_str().is_empty())
        .filter(|directory| !directory.file_name().is_some_and(is_node_modules))
        .map(|directory| directory.join("node_modules"))
        .collect()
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
        resolve(specifier, Path::new(parent), fs)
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
                &Conditions::require(),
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
                &Conditions::require()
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
                    &Conditions::require()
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
        let conditions = Conditions::require().with_custom(["custom".to_owned()]);
        assert_eq!(
            resolve_with_conditions("pkg", Path::new("/app/main.js"), &fs, &conditions)
                .unwrap()
                .path,
            PathBuf::from("/app/node_modules/pkg/custom.js")
        );
        assert_eq!(
            resolve("pkg", Path::new("/app/main.js"), &fs).unwrap().path,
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
            resolve_with_conditions("#x", Path::new("/app/main.mjs"), &fs, &Conditions::import())
                .unwrap()
                .path,
            PathBuf::from("/app/esm.js")
        );
        assert_eq!(
            resolve_with_conditions(
                "#x",
                Path::new("/app/main.cjs"),
                &fs,
                &Conditions::require()
            )
            .unwrap()
            .path,
            PathBuf::from("/app/cjs.js")
        );
    }

    #[test]
    fn resolves_a_package_self_reference() {
        let fs = MemoryFs::new(&[
            (
                "/app/package.json",
                r#"{"name":"self-ref-demo","type":"module","exports":{".":"./index.mjs","./x":"./x.mjs"}}"#,
            ),
            ("/app/index.mjs", ""),
            ("/app/x.mjs", ""),
            ("/app/bin/cli.mjs", ""),
        ]);
        assert_eq!(
            resolve_from(&fs, "self-ref-demo", "/app/bin/cli.mjs")
                .unwrap()
                .path,
            PathBuf::from("/app/index.mjs")
        );
        assert_eq!(
            resolve_from(&fs, "self-ref-demo/x", "/app/bin/cli.mjs")
                .unwrap()
                .path,
            PathBuf::from("/app/x.mjs")
        );
    }

    #[test]
    fn resolves_package_imports() {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", ""),
            ("/app/package.json", r##"{"imports":{"#x":"./x.js"}}"##),
            ("/app/x.js", ""),
        ]);
        let resolved = resolve_from(&fs, "#x", "/app/main.mjs").unwrap();
        assert_eq!(resolved.path, PathBuf::from("/app/x.js"));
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
        let path = Path::new("/app/node_modules/pkg/lib/x.js");
        assert!(declares_optional("native-helper", path, &fs));
        assert!(declares_optional("jiti/sub", path, &fs));
        assert!(!declares_optional("lodash", path, &fs));
    }

    #[test]
    fn honours_package_main_and_exports() {
        let fs = MemoryFs::new(&[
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
        ]);
        let main = resolve_from(&fs, "with-main", "/app/main.js").unwrap();
        assert_eq!(
            main.path,
            PathBuf::from("/app/node_modules/with-main/lib/entry.js")
        );

        let export = resolve_from(&fs, "with-exports", "/app/main.js").unwrap();
        assert_eq!(
            export.path,
            PathBuf::from("/app/node_modules/with-exports/node.js")
        );
    }

    #[test]
    fn reports_unexported_subpaths() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", ""),
            (
                "/app/node_modules/pkg/package.json",
                r#"{"exports": {".": "./index.js"}}"#,
            ),
            ("/app/node_modules/pkg/index.js", ""),
        ]);
        assert_eq!(
            resolve_from(&fs, "pkg/private", "/app/main.js"),
            Err(Error::NotExported {
                subpath: "private".to_owned()
            })
        );
    }

    #[test]
    fn marks_esm_packages() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            ("/app/main.js", ""),
            ("/app/helper.js", ""),
        ]);
        let resolved = resolve_from(&fs, "./helper.js", "/app/main.js").unwrap();
        assert_eq!(resolved.format, Format::Esm);
    }

    #[test]
    fn the_nearest_manifest_decides_the_format() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            ("/app/sub/package.json", r#"{"name": "sub"}"#),
            ("/app/sub/helper.js", ""),
        ]);
        assert_eq!(
            format_of(Path::new("/app/sub/helper.js"), &fs),
            Ok(Format::CommonJs)
        );
    }

    #[test]
    fn node_modules_ends_the_package_scope() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            ("/app/node_modules/pkg/helper.js", ""),
        ]);
        assert_eq!(
            format_of(Path::new("/app/node_modules/pkg/helper.js"), &fs),
            Ok(Format::CommonJs)
        );
    }

    #[test]
    fn the_filesystem_root_can_be_the_package_scope() {
        let fs = MemoryFs::new(&[
            ("/package.json", r#"{"type": "module"}"#),
            ("/app/helper.js", ""),
        ]);
        assert_eq!(format_of(Path::new("/app/helper.js"), &fs), Ok(Format::Esm));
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
    fn typescript_extensions_follow_node_format_rules() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            ("/app/main.ts", ""),
            ("/app/main.mts", ""),
            ("/app/main.cts", ""),
            ("/app/legacy/package.json", r#"{"type": "commonjs"}"#),
            ("/app/legacy/main.ts", ""),
        ]);
        assert_eq!(format_of(Path::new("/app/main.ts"), &fs), Ok(Format::Esm));
        assert_eq!(format_of(Path::new("/app/main.mts"), &fs), Ok(Format::Esm));
        assert_eq!(
            format_of(Path::new("/app/main.cts"), &fs),
            Ok(Format::CommonJs)
        );
        assert_eq!(
            format_of(Path::new("/app/legacy/main.ts"), &fs),
            Ok(Format::CommonJs)
        );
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
        let unsupported = Error::Unsupported {
            path: PathBuf::from("/app/addon.node"),
        };
        assert_eq!(
            unsupported.to_string(),
            "/app/addon.node: Thinpack cannot load native Node.js addons. Run the app with Node.js if it requires this addon"
        );
        assert_eq!(
            unsupported.message(|path| path.display().to_string().replace('/', "\\")),
            "\\app\\addon.node: Thinpack cannot load native Node.js addons. Run the app with Node.js if it requires this addon"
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
}
