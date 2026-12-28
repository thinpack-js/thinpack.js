mod adapters;
mod ast_util;
mod cache;
mod eval;
mod extract;
mod native_addon;
mod payload;
mod pkg_util;
mod session;
mod typescript;

#[cfg(test)]
mod tests;

use std::any::TypeId;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

pub use payload::{PayloadFile, PayloadLayout, PayloadSource, PayloadSymlink, virtual_path};

use session::{AnalysisSession, NoStaticDirs};
use thinpack_resolve::{FileSystem, Format, HostFs};

/// The Node platform identity used when selecting target-specific native assets.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TargetPlatform {
    /// Node's `process.platform` name (`linux`, `darwin`, `win32`).
    pub os: &'static str,
    /// Node's `process.arch` name (`x64`, `arm64`, ...).
    pub arch: &'static str,
    /// `node-gyp-build`'s libc tag (`glibc`, `musl`), when applicable.
    pub libc: Option<&'static str>,
}

impl TargetPlatform {
    #[must_use]
    pub const fn new(os: &'static str, arch: &'static str, libc: Option<&'static str>) -> Self {
        Self { os, arch, libc }
    }

    #[must_use]
    pub const fn host() -> Self {
        let os = if cfg!(target_os = "macos") {
            "darwin"
        } else if cfg!(target_os = "windows") {
            "win32"
        } else if cfg!(target_os = "linux") {
            "linux"
        } else if cfg!(target_os = "freebsd") {
            "freebsd"
        } else {
            "unknown"
        };
        let arch = if cfg!(target_arch = "x86_64") {
            "x64"
        } else if cfg!(target_arch = "aarch64") {
            "arm64"
        } else if cfg!(target_arch = "x86") {
            "ia32"
        } else if cfg!(target_arch = "arm") {
            "arm"
        } else {
            "unknown"
        };
        let libc = if cfg!(target_os = "linux") {
            if cfg!(target_env = "musl") {
                Some("musl")
            } else {
                Some("glibc")
            }
        } else {
            None
        };
        Self { os, arch, libc }
    }

    /// Maps a Rust target triple (such as `x86_64-unknown-linux-gnu` or
    /// `aarch64-apple-darwin`) to npm's `process.platform` / `process.arch` /
    /// `libc` identity.
    #[must_use]
    pub fn from_triple(triple: &str) -> Option<Self> {
        let mut parts = triple.split('-');
        let arch = match parts.next()? {
            "x86_64" | "amd64" => "x64",
            "aarch64" | "arm64" => "arm64",
            "i686" | "i586" | "i386" | "x86" => "ia32",
            "arm" | "armv7" | "armv7l" => "arm",
            _ => return None,
        };
        let rest: Vec<&str> = parts.collect();
        let os = if rest.contains(&"android") {
            "android"
        } else if rest.contains(&"linux") {
            "linux"
        } else if rest.contains(&"darwin") {
            "darwin"
        } else if rest.contains(&"windows") {
            "win32"
        } else if rest.contains(&"freebsd") {
            "freebsd"
        } else {
            return None;
        };
        let libc = if os == "linux" {
            if rest.iter().any(|part| part.starts_with("musl")) {
                Some("musl")
            } else if rest.iter().any(|part| part.starts_with("gnu")) {
                Some("glibc")
            } else {
                None
            }
        } else {
            None
        };
        Some(Self { os, arch, libc })
    }

    /// Whether npm `package.json` `os`, `cpu`, and `libc` arrays accept this target.
    #[must_use]
    pub fn matches_constraints(&self, os: &[String], cpu: &[String], libc: &[String]) -> bool {
        matches_platform_constraint(Some(self.os), os)
            && matches_platform_constraint(Some(self.arch), cpu)
            && matches_platform_constraint(self.libc, libc)
    }
}

fn matches_platform_constraint(actual: Option<&str>, rules: &[String]) -> bool {
    if rules.is_empty() {
        return true;
    }
    let mut has_positive = false;
    let mut matched = false;
    for rule in rules {
        if let Some(excluded) = rule.strip_prefix('!') {
            if actual == Some(excluded) {
                return false;
            }
        } else {
            has_positive = true;
            if rule == "any" || actual == Some(rule.as_str()) {
                matched = true;
            }
        }
    }
    !has_positive || matched
}

/// Actionable remediation category for a [`Warning`], independent of any
/// CLI flag spelling.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum WarningHint {
    /// Include a missing file or directory explicitly.
    IncludePath,
    /// Include a specific missing file or directory explicitly.
    IncludeSpecificPath(PathBuf),
    /// Include computed local files loaded dynamically.
    IncludeDynamicFiles,
    /// Include a file explicitly or pack it as a `node:sea` asset.
    IncludeOrAsset,
    /// Include a specific expected path explicitly or pack it as a `node:sea` asset.
    IncludeOrAssetPath(PathBuf),
    /// Enable required built-ins explicitly and include computed local files.
    WithBuiltinAndInclude,
    /// Install a missing package or include its path explicitly.
    InstallOrInclude,
    /// Dependency was omitted via the caller's allow-missing list.
    ExcludedMissing,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Warning {
    pub message: String,
    pub strict: bool,
    pub hint: Option<WarningHint>,
}

impl Warning {
    pub(crate) const fn new(message: String, strict: bool) -> Self {
        Self {
            message,
            strict,
            hint: None,
        }
    }

    pub(crate) const fn with_hint(message: String, strict: bool, hint: WarningHint) -> Self {
        Self {
            message,
            strict,
            hint: Some(hint),
        }
    }
}

/// Which files an implicitly scanned directory contributes.
///
/// The two signals stay separate because they mean different things. An
/// `fs.readdir` enumeration can name every entry, but naming a file does not load
/// it; those entries are payload data. A computed module load selects code, and
/// the files it can select are module roots whose imports the graph follows. A
/// directory can be both.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StaticDir {
    /// The directory was enumerated through `fs.readdir`.
    pub(crate) enumerated: bool,
    /// The extensions a computed module load selects, or `None`.
    pub(crate) modules: Option<BTreeSet<String>>,
    /// A dependency package's shipped runtime files, excluding tests, docs, and
    /// declarations. Only a fallback scan carries this flag.
    pub(crate) runtime_package: bool,
}

fn path_matches_extensions<S: AsRef<str>>(
    path: &Path,
    extensions: impl IntoIterator<Item = S>,
) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extensions
                .into_iter()
                .any(|candidate| candidate.as_ref() == extension)
        })
}

impl StaticDir {
    pub(crate) const fn enumerated() -> Self {
        Self {
            enumerated: true,
            modules: None,
            runtime_package: false,
        }
    }

    pub(crate) fn extensions<'a>(extensions: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            enumerated: false,
            modules: Some(extensions.into_iter().map(str::to_owned).collect()),
            runtime_package: false,
        }
    }

    pub(crate) fn modules() -> Self {
        Self::extensions(["js", "cjs", "mjs", "ts", "cts", "mts", "tsx"])
    }

    pub(crate) fn package() -> Self {
        let mut filter = Self::modules();
        filter.enumerated = true;
        filter
    }

    /// Dependency package fallback for an unanalyzable computed module load:
    /// carry its runtime JavaScript modules and assets, but not tests, docs,
    /// declarations, or source maps.
    pub(crate) fn runtime_package() -> Self {
        Self {
            enumerated: true,
            modules: Some(
                ["js", "cjs", "mjs"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            ),
            runtime_package: true,
        }
    }

    /// Dependency package fallback for an unanalyzable computed asset
    /// directory: carry its runtime files as data without analyzing every
    /// shipped script as an optional module root.
    pub(crate) const fn runtime_assets() -> Self {
        Self {
            enumerated: true,
            modules: None,
            runtime_package: true,
        }
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        self.enumerated |= other.enumerated;
        self.runtime_package &= other.runtime_package;
        match (&mut self.modules, &other.modules) {
            (Some(left), Some(right)) => left.extend(right.iter().cloned()),
            (None, Some(right)) => self.modules = Some(right.clone()),
            _ => {}
        }
    }

    /// Whether `fs.readdir` enumerated the directory, so every entry is data.
    #[must_use]
    pub const fn is_enumerated(&self) -> bool {
        self.enumerated
    }

    /// Whether this scan carries only a dependency package's runtime files.
    #[must_use]
    pub const fn is_runtime_package(&self) -> bool {
        self.runtime_package
    }

    /// The extensions a computed module load selects, if there is one.
    #[must_use]
    pub const fn module_extensions(&self) -> Option<&BTreeSet<String>> {
        self.modules.as_ref()
    }

    /// Whether a file in the directory is a computed module-load candidate.
    #[must_use]
    pub fn accepts(&self, path: &Path) -> bool {
        self.modules
            .as_ref()
            .is_some_and(|extensions| path_matches_extensions(path, extensions))
    }

    /// Whether `path` inside `root` may join a package fallback scan.
    #[must_use]
    pub fn accepts_runtime_entry(&self, root: &Path, path: &Path, is_dir: bool) -> bool {
        if !self.runtime_package {
            return true;
        }
        let Ok(relative) = path.strip_prefix(root) else {
            return false;
        };
        let Some(name) = relative.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        if !runtime_package_dir_allowed(name) {
            return false;
        }
        let dirs_ok = relative.parent().is_none_or(|parent| {
            parent.components().all(|component| match component {
                Component::Normal(name) => name.to_str().is_some_and(runtime_package_dir_allowed),
                _ => true,
            })
        });
        dirs_ok && (is_dir || runtime_package_file_allowed(path))
    }
}

fn runtime_package_dir_allowed(name: &str) -> bool {
    if name.starts_with('.') {
        return false;
    }
    ![
        "test",
        "tests",
        "__tests__",
        "spec",
        "specs",
        "fixture",
        "fixtures",
        "docs",
        "doc",
        "example",
        "examples",
        "benchmark",
        "benchmarks",
        "coverage",
    ]
    .iter()
    .any(|blocked| name.eq_ignore_ascii_case(blocked))
}

fn runtime_package_file_allowed(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name.starts_with('.') || thinpack_resolve::is_typescript(path) {
        return false;
    }
    let extension = path.extension().and_then(|extension| extension.to_str());
    if extension.is_some_and(|extension| {
        ["map", "md", "markdown", "mdx"]
            .iter()
            .any(|blocked| extension.eq_ignore_ascii_case(blocked))
    }) {
        return false;
    }
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let suffix = stem.rsplit('.').next().unwrap_or(stem);
    if suffix.eq_ignore_ascii_case("test") || suffix.eq_ignore_ascii_case("spec") {
        return false;
    }
    ![
        "readme",
        "changelog",
        "changes",
        "history",
        "license",
        "licence",
        "notice",
    ]
    .iter()
    .any(|prefix| {
        name.as_bytes()
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
    })
}

pub(crate) fn record_static_dir(
    dirs: &mut BTreeMap<PathBuf, StaticDir>,
    directory: PathBuf,
    filter: StaticDir,
) {
    dirs.entry(directory)
        .and_modify(|existing| existing.merge(&filter))
        .or_insert(filter);
}

/// The files one static directory contributes to the payload.
#[derive(Debug, Default)]
pub struct DirectoryExpansion {
    /// Files the payload carries as data without parsing.
    pub data: Vec<PathBuf>,
    /// Files that join the graph with the reach of the module that selected them.
    pub modules: Vec<PathBuf>,
    /// Why the caller left the directory to the host. The walk reports it once as
    /// a warning; a skipped directory contributes nothing.
    pub skipped: Option<&'static str>,
}

impl DirectoryExpansion {
    /// A directory the caller leaves to the host.
    #[must_use]
    pub const fn skipped(reason: &'static str) -> Self {
        Self {
            data: Vec::new(),
            modules: Vec::new(),
            skipped: Some(reason),
        }
    }
}

/// Expands a static directory during graph analysis.
pub trait StaticDirPolicy {
    /// Scan `directory`. `data` asks for every payload file, and `modules` asks
    /// for the files `filter` accepts as module roots.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the directory cannot be read.
    fn expand(
        &self,
        directory: &Path,
        filter: &StaticDir,
        data: bool,
        modules: bool,
    ) -> io::Result<DirectoryExpansion>;
}

/// Structured attribution explaining why a file was included in an [`Analysis`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileProvenance {
    Entry,
    ExplicitInclude,
    TraceManifest,
    StaticImport {
        from: PathBuf,
        specifier: String,
    },
    StaticRequire {
        from: PathBuf,
        specifier: String,
    },
    DynamicImport {
        from: PathBuf,
        specifier: String,
    },
    ResolveOnly {
        from: PathBuf,
        specifier: String,
    },
    Worker {
        from: PathBuf,
    },
    StaticAsset {
        from: PathBuf,
        api: &'static str,
    },
    StaticDir {
        from: PathBuf,
        dir: PathBuf,
    },
    PackageFallback {
        from: PathBuf,
        package_root: PathBuf,
    },
    NativeAddon {
        from: PathBuf,
        loader: &'static str,
    },
    PackageManifestAssets {
        manifest: PathBuf,
        field: &'static str,
    },
    PlatformOptionalPackage {
        from: PathBuf,
        package: String,
    },
    PackageMetadata,
}

fn display_rel(path: &Path, root: &Path) -> String {
    if !root.as_os_str().is_empty()
        && let Ok(relative) = path.strip_prefix(root)
    {
        let normalized = thinpack_resolve::normalize(relative);
        if !normalized.as_os_str().is_empty() {
            return normalized.to_string_lossy().replace('\\', "/");
        }
    }
    path.display().to_string()
}

impl FileProvenance {
    /// Render a concise, human-readable explanation relative to `root`.
    #[must_use]
    pub fn describe(&self, root: &Path) -> String {
        match self {
            Self::Entry => "entry".to_owned(),
            Self::ExplicitInclude => "explicit include".to_owned(),
            Self::TraceManifest => "runtime trace".to_owned(),
            Self::StaticImport { from, specifier } => {
                format!("import `{specifier}` from {}", display_rel(from, root))
            }
            Self::StaticRequire { from, specifier } => {
                format!("require `{specifier}` from {}", display_rel(from, root))
            }
            Self::DynamicImport { from, specifier } => {
                format!("import(`{specifier}`) from {}", display_rel(from, root))
            }
            Self::ResolveOnly { from, specifier } => {
                format!("resolve `{specifier}` from {}", display_rel(from, root))
            }
            Self::Worker { from } => format!("worker from {}", display_rel(from, root)),
            Self::StaticAsset { from, api } => format!("{api} in {}", display_rel(from, root)),
            Self::StaticDir { from, dir } => format!(
                "static directory {} from {}",
                display_rel(dir, root),
                display_rel(from, root)
            ),
            Self::PackageFallback { from, package_root } => format!(
                "package fallback {} from {}",
                display_rel(package_root, root),
                display_rel(from, root)
            ),
            Self::NativeAddon { from, loader } => {
                format!("{loader} addon from {}", display_rel(from, root))
            }
            Self::PackageManifestAssets { manifest, field } => {
                format!("{field} in {}", display_rel(manifest, root))
            }
            Self::PlatformOptionalPackage { from, package } => format!(
                "platform optional package `{package}` from {}",
                display_rel(from, root)
            ),
            Self::PackageMetadata => "package metadata".to_owned(),
        }
    }
}

impl fmt::Display for FileProvenance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.describe(Path::new("")))
    }
}

/// Why static analysis selected a capability module outside direct builtin
/// `require`/`import` edges.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapabilityReason {
    /// Unshadowed reference to a global identifier or global-object property
    /// (e.g. `Intl`, `fetch`, `CompressionStream`, `performance`).
    Global(String),
    /// Locale-sensitive prototype method call (e.g. `toLocaleString`, `localeCompare`).
    LocaleMethod(&'static str),
    /// Non-builtin `TextDecoder` / `TextDecoderStream` encoding label.
    LegacyEncoding,
    /// `stripTypeScriptTypes` API reference.
    StripTypeScriptTypes,
    /// Native addon `.node` file, `process.dlopen`, or addon loader package.
    NativeAddon,
    /// `CompressionStream` / `DecompressionStream` imported from `node:stream/web`.
    StreamWebCompression(&'static str),
    /// Declared in a package's `package.json#thinpack.with` list.
    PackageManifest,
    /// Discovered from a runtime trace manifest.
    TraceManifest,
}

impl fmt::Display for CapabilityReason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Global(name) => write!(formatter, "global {name}"),
            Self::LocaleMethod("localeCompare") => formatter.write_str("*.localeCompare(...)"),
            Self::LocaleMethod(method) => write!(formatter, "*.{method}(locale)"),
            Self::LegacyEncoding => formatter.write_str("TextDecoder(encoding)"),
            Self::StripTypeScriptTypes => formatter.write_str("stripTypeScriptTypes"),
            Self::NativeAddon => formatter.write_str("native addon"),
            Self::StreamWebCompression(name) => write!(formatter, "stream/web {name}"),
            Self::PackageManifest => formatter.write_str("package.json#thinpack"),
            Self::TraceManifest => formatter.write_str("runtime trace"),
        }
    }
}

/// Per-module attribution map for [`Analysis::capability_reasons`]:
/// capability module name -> selection reason -> requiring source files.
pub type CapabilityReasons = BTreeMap<String, BTreeMap<CapabilityReason, BTreeSet<PathBuf>>>;

#[derive(Debug)]
pub struct Analysis {
    /// The canonicalized entry file path.
    pub entry: PathBuf,
    pub files: Vec<PathBuf>,
    /// Every file the entry reaches without crossing an optional edge: a guarded
    /// `require`/`import()` (inside `try`) or an `optionalDependencies` entry. Always a
    /// subset of `files`.
    pub required: BTreeSet<PathBuf>,
    /// The `package.json` files the resolver and [`thinpack_resolve::format_of`] read
    /// while analyzing.
    pub manifests: BTreeSet<PathBuf>,
    /// Symbolic links traversed while resolving the module graph, mapping each
    /// link path (with a canonical parent directory) to its canonical target.
    pub symlinks: BTreeMap<PathBuf, PathBuf>,
    /// Non-symlink edges `(from, to)` recorded so external symlink mounts widen
    /// to preserve relative or hoisted `node_modules` lookups without merging
    /// unrelated host trees.
    pub(crate) direct_edges: BTreeSet<(PathBuf, PathBuf)>,
    pub builtins: BTreeMap<String, BTreeSet<PathBuf>>,
    /// Capability modules selected by a global reference, manifest declaration,
    /// or runtime feature, including modules with no Node builtin (`wasm`).
    pub global_modules: BTreeSet<String>,
    /// Detailed provenance for each module in [`Self::global_modules`].
    pub capability_reasons: CapabilityReasons,
    /// Files whose module format packing detected (a typeless `.js` or `.ts`
    /// written as an ES module).
    pub formats: BTreeMap<PathBuf, Format>,
    /// Files carried as raw data bytes without JS parsing.
    pub data_files: BTreeSet<PathBuf>,
    /// Directories enumerated through `fs.readdir`/`readdirSync`, or named by a
    /// literal prefix of a computed module load.
    pub static_dirs: BTreeMap<PathBuf, StaticDir>,
    /// TypeScript files replaced by the JavaScript packing stripped them to.
    pub stripped: BTreeMap<PathBuf, String>,
    /// Original bytes already read for JavaScript modules and package manifests.
    pub contents: BTreeMap<PathBuf, Vec<u8>>,
    /// Structured attribution recording why each file joined the analysis.
    pub file_provenance: BTreeMap<PathBuf, BTreeSet<FileProvenance>>,
    pub warnings: Vec<Warning>,
}

#[derive(Clone, Debug, thiserror::Error)]
pub enum Error {
    #[error("{}: {message}", path.display())]
    Read { path: PathBuf, message: String },
    #[error("{}: {message}", path.display())]
    Parse { path: PathBuf, message: String },
    /// The format the loader will read the file in cannot be decided, or the
    /// source is written in the other format.
    #[error("{}: {message}", path.display())]
    Format { path: PathBuf, message: String },
    /// The file cannot be packed (unsupported TypeScript/JSX or legacy V8/NAN
    /// native addon).
    #[error("{}: {message}", path.display())]
    Unsupported { path: PathBuf, message: String },
    #[error("cannot resolve `{specifier}` from {}: {message}", from.display())]
    Resolve {
        specifier: String,
        from: PathBuf,
        message: String,
    },
    #[error("unsupported Node.js builtin `{specifier}` in {}", from.display())]
    UnknownBuiltin { specifier: String, from: PathBuf },
    #[error(
        "{} resolves outside the project root {}; the payload is rooted there, so the file would be unreachable at run time",
        path.display(),
        root.display()
    )]
    OutsideRoot { path: PathBuf, root: PathBuf },
    /// A static directory named by the graph could not be scanned.
    #[error("{}: {message}", directory.display())]
    Scan { directory: PathBuf, message: String },
}

impl Error {
    /// The npm package name for an unresolved package specifier, when this
    /// error represents a missing package dependency rather than a relative,
    /// absolute, subpath-import, or builtin specifier.
    #[must_use]
    pub fn missing_package(&self) -> Option<&str> {
        match self {
            Self::Resolve { specifier, .. } if pkg_util::is_package_specifier(specifier) => {
                Some(thinpack_resolve::package_name(specifier))
            }
            _ => None,
        }
    }
}

static EMPTY_ALLOW_MISSING: BTreeSet<String> = BTreeSet::new();
static NO_STATIC_DIRS: NoStaticDirs = NoStaticDirs;

/// Configuration for [`analyze_with`].
#[derive(Clone, Copy)]
pub struct AnalyzeOptions<'a> {
    /// Additional explicit include roots analyzed as required alongside `entry`.
    pub roots: &'a [PathBuf],
    /// Additional roots recorded by a runtime trace manifest.
    pub trace_roots: &'a [PathBuf],
    /// Package names whose missing dependencies are allowed with a warning.
    pub allow_missing: &'a BTreeSet<String>,
    /// Custom package `exports`/`imports` conditions.
    pub custom_conditions: &'a [String],
    /// Policy for expanding discovered static directories during the walk.
    pub static_dirs: &'a dyn StaticDirPolicy,
    /// Target platform identity used when selecting native addons and optional
    /// platform packages.
    pub target: TargetPlatform,
}

impl fmt::Debug for AnalyzeOptions<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnalyzeOptions")
            .field("roots", &self.roots)
            .field("trace_roots", &self.trace_roots)
            .field("allow_missing", &self.allow_missing)
            .field("custom_conditions", &self.custom_conditions)
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

impl Default for AnalyzeOptions<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> AnalyzeOptions<'a> {
    /// Default analysis options for the host platform with no extra roots or
    /// directory expansion.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            roots: &[],
            trace_roots: &[],
            allow_missing: &EMPTY_ALLOW_MISSING,
            custom_conditions: &[],
            static_dirs: &NO_STATIC_DIRS,
            target: TargetPlatform::host(),
        }
    }

    #[must_use]
    pub const fn with_roots(mut self, roots: &'a [PathBuf]) -> Self {
        self.roots = roots;
        self
    }

    #[must_use]
    pub const fn with_trace_roots(mut self, trace_roots: &'a [PathBuf]) -> Self {
        self.trace_roots = trace_roots;
        self
    }

    #[must_use]
    pub const fn with_allow_missing(mut self, allow_missing: &'a BTreeSet<String>) -> Self {
        self.allow_missing = allow_missing;
        self
    }

    #[must_use]
    pub const fn with_conditions(mut self, custom_conditions: &'a [String]) -> Self {
        self.custom_conditions = custom_conditions;
        self
    }

    #[must_use]
    pub const fn with_static_dirs(mut self, static_dirs: &'a dyn StaticDirPolicy) -> Self {
        self.static_dirs = static_dirs;
        self
    }

    #[must_use]
    pub const fn with_target(mut self, target: TargetPlatform) -> Self {
        self.target = target;
        self
    }
}

/// Analyze `entry` with default options for the host platform.
///
/// # Errors
///
/// Returns [`Error::Read`] for unreadable or non-UTF-8 modules, [`Error::Parse`]
/// when a module does not parse in the format it will be loaded in, [`Error::Format`]
/// when that format is undecidable or contradicts the source, [`Error::Unsupported`]
/// for TypeScript that cannot be stripped or a required legacy V8/NAN native
/// addon, [`Error::Resolve`] for unresolvable non-optional specifiers and
/// [`Error::UnknownBuiltin`] for Node.js builtins that thinpack does not ship.
pub fn analyze(entry: &Path, fs: &(impl FileSystem + 'static)) -> Result<Analysis, Error> {
    analyze_with(entry, fs, &AnalyzeOptions::new())
}

/// Analyze `entry` and any explicit or traced roots with [`AnalyzeOptions`].
///
/// # Errors
///
/// Returns the same errors as [`analyze`], plus [`Error::Scan`] when a static
/// directory cannot be read.
pub fn analyze_with<F: FileSystem + 'static>(
    entry: &Path,
    fs: &F,
    options: &AnalyzeOptions<'_>,
) -> Result<Analysis, Error> {
    let is_host_fs = TypeId::of::<F>() == TypeId::of::<HostFs>();
    AnalysisSession::new(entry, fs, is_host_fs, options).analyze()
}

/// How the module graph uses a specifier.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent module edge properties"
)]
pub(crate) struct Usage {
    pub(crate) optional: bool,
    pub(crate) resolve_only: bool,
    pub(crate) conditional: bool,
    pub(crate) deferred: bool,
}

impl Usage {
    pub(crate) const fn with_optional(self, optional: bool) -> Self {
        Self { optional, ..self }
    }
}

/// How a module edge was discovered in a source file, used to construct
/// [`FileProvenance`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum EdgeOrigin {
    StaticImport,
    StaticRequire,
    DynamicImport,
    ResolveOnly,
    Worker,
    NativeAddon(&'static str),
}

#[derive(Clone, Debug)]
pub(crate) struct SpecifierEntry {
    pub(crate) usage: Usage,
    pub(crate) origins: BTreeSet<EdgeOrigin>,
}

pub(crate) type Specifiers = BTreeMap<(String, bool), SpecifierEntry>;

/// Why a static directory was recorded by a module, used to construct
/// [`FileProvenance`] for files expanded from it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum StaticDirOrigin {
    Directory,
    PackageFallback(PathBuf),
    PlatformOptional(String),
}

/// What the walk collects besides the module edges themselves.
#[derive(Default)]
pub(crate) struct WalkOutput {
    pub(crate) warnings: Vec<Warning>,
    pub(crate) missing_assets: Vec<(PathBuf, PathBuf)>,
    pub(crate) data_assets: BTreeMap<PathBuf, BTreeSet<&'static str>>,
    pub(crate) data_files: BTreeSet<PathBuf>,
    pub(crate) global_modules: BTreeSet<String>,
    pub(crate) capability_reasons: CapabilityReasons,
}

pub(crate) struct ParsedModule {
    pub(crate) specifiers: Specifiers,
    pub(crate) detected: Option<Format>,
    pub(crate) static_dirs: BTreeMap<PathBuf, StaticDir>,
    pub(crate) guarded_dirs: BTreeMap<PathBuf, StaticDir>,
    pub(crate) dir_origins: BTreeMap<PathBuf, BTreeSet<StaticDirOrigin>>,
}

pub(crate) struct FileOutcome {
    pub(crate) parsed: ParsedModule,
    pub(crate) output: WalkOutput,
}

/// How strongly the graph reaches a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reach {
    Optional,
    Required,
}

pub(crate) fn js_string(value: oxc_str::JSStr<'_>) -> String {
    value
        .as_str()
        .map_or_else(|| value.display().to_string(), str::to_owned)
}
