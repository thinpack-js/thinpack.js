mod constants;
mod path_calls;
mod payload;
mod require;
mod static_path;
mod typescript;
mod worker;

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;

pub use payload::{PayloadFile, PayloadSource, virtual_path};

use oxc_allocator::Allocator;
use oxc_ast::AstKind;
use oxc_ast::ast::{
    Argument, AssignmentExpression, BindingPattern, CallExpression, ConditionalExpression,
    ExportAllDeclaration, ExportFromDeclaration, Expression, FormalParameters, IdentifierReference,
    IfStatement, ImportDeclaration, ImportExpression, ImportMeta, LogicalExpression, NewExpression,
    ObjectProperty, Program, PropertyKey, StaticMemberExpression, StringLiteral, TryStatement,
    VariableDeclarator,
};

use oxc_ast_visit::{VisitJs, walk_js};
use oxc_parser::Parser;
use oxc_semantic::{IsGlobalReference, NodeId, ScopeId, Semantic, SemanticBuilder, SymbolId};
use oxc_span::{GetSpan, SourceType, Span};
use thinpack_resolve::{Conditions, FileSystem, Format, Resolver};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Warning {
    pub message: String,
    pub strict: bool,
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
    enumerated: bool,
    /// The extensions a computed module load selects, or `None`.
    modules: Option<BTreeSet<String>>,
    /// A dependency package's shipped runtime files, excluding tests, docs, and
    /// declarations. Only a fallback scan carries this flag.
    runtime_package: bool,
}

impl StaticDir {
    const fn enumerated() -> Self {
        Self {
            enumerated: true,
            modules: None,
            runtime_package: false,
        }
    }

    fn extensions<'a>(extensions: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            enumerated: false,
            modules: Some(extensions.into_iter().map(str::to_owned).collect()),
            runtime_package: false,
        }
    }

    fn modules() -> Self {
        Self::extensions(["js", "cjs", "mjs", "ts", "cts", "mts", "tsx"])
    }

    fn package() -> Self {
        let mut filter = Self::modules();
        filter.enumerated = true;
        filter
    }

    /// Dependency package fallback for an unanalyzable computed module load:
    /// carry its runtime JavaScript modules and assets, but not tests, docs,
    /// declarations, or source maps.
    fn runtime_package() -> Self {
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

    fn merge(&mut self, other: &Self) {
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
        self.modules.as_ref().is_some_and(|extensions| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extensions.contains(extension))
        })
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
    let name = name.to_ascii_lowercase();
    !matches!(
        name.as_str(),
        "test"
            | "tests"
            | "__tests__"
            | "spec"
            | "specs"
            | "fixture"
            | "fixtures"
            | "docs"
            | "doc"
            | "example"
            | "examples"
            | "benchmark"
            | "benchmarks"
            | "coverage"
    )
}

fn runtime_package_file_allowed(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if name.starts_with('.') || thinpack_resolve::is_typescript(path) {
        return false;
    }
    let name = name.to_ascii_lowercase();
    let extension = Path::new(name.as_str())
        .extension()
        .and_then(|extension| extension.to_str());
    if matches!(extension, Some("map" | "md" | "markdown" | "mdx")) {
        return false;
    }
    !(name.starts_with("readme")
        || name.starts_with("changelog")
        || name.starts_with("changes")
        || name.starts_with("history")
        || name.starts_with("license")
        || name.starts_with("licence")
        || name.starts_with("notice"))
}

fn record_static_dir(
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
///
/// The walk decides when a directory needs data files or new module extensions;
/// the policy decides whether the directory is inside the payload and how to
/// enumerate it.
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

#[derive(Debug)]
pub struct Analysis {
    pub files: Vec<PathBuf>,
    /// Every file the entry reaches without crossing an optional edge: a guarded
    /// `require`/`import()` (inside `try`) or an `optionalDependencies` entry. Always a
    /// subset of `files`; `merge` preserves that.
    pub required: BTreeSet<PathBuf>,
    /// The `package.json` files the resolver and [`thinpack_resolve::format_of`] read
    /// while analyzing. The loader reads the same ones at run time, so the payload
    /// has to carry them.
    pub manifests: BTreeSet<PathBuf>,
    pub builtins: BTreeMap<String, BTreeSet<PathBuf>>,
    /// Files whose module format packing detected (a typeless `.js` written as an ES
    /// module); the payload records them so the loader reads the same format.
    pub formats: BTreeMap<PathBuf, Format>,
    /// Files the payload carries as data instead of parsing: paths read through
    /// `fs.readFileSync`/`readFile`/`createReadStream`, declaration files a module
    /// names beside itself, targets named only by
    /// `require.resolve`/`import.meta.resolve`, and every file of a directory
    /// `fs.readdir` enumerated. Resolving or enumerating a path does not make it a
    /// module, so the payload keeps its bytes and parses nothing.
    pub data_files: BTreeSet<PathBuf>,
    /// Directories enumerated through `fs.readdir`/`readdirSync`, or named by a
    /// literal prefix of a computed module load. The CLI packs every entry of an
    /// enumerated directory as data; a computed load's candidates are module roots,
    /// so packing analyzes their imports. The filter keeps a computed load to the
    /// candidates its literal suffix names.
    pub static_dirs: BTreeMap<PathBuf, StaticDir>,
    /// TypeScript files replaced by the JavaScript packing stripped them to. The
    /// payload stores this text under the original path, so neither the loader nor
    /// the packed app ever evaluates TypeScript.
    pub stripped: BTreeMap<PathBuf, String>,
    /// Original bytes already read for JavaScript modules and package manifests.
    pub contents: BTreeMap<PathBuf, Vec<u8>>,
    pub warnings: Vec<Warning>,
}

impl Analysis {
    pub fn merge(&mut self, other: Self) {
        self.files.extend(other.files);
        self.files.sort();
        self.files.dedup();
        // A file required by either graph is required by the merged graph; the
        // optional files are what remains outside this set.
        self.required.extend(other.required);
        self.manifests.extend(other.manifests);
        for (builtin, files) in other.builtins {
            self.builtins.entry(builtin).or_default().extend(files);
        }
        self.formats.extend(other.formats);
        self.data_files.extend(other.data_files);
        for (directory, filter) in other.static_dirs {
            self.static_dirs
                .entry(directory)
                .and_modify(|existing| existing.merge(&filter))
                .or_insert(filter);
        }
        self.stripped.extend(other.stripped);
        self.contents.extend(other.contents);
        self.warnings.extend(other.warnings);
        self.warnings.sort();
        self.warnings.dedup();
    }
}

#[derive(Clone, Debug)]
pub enum Error {
    Read {
        path: PathBuf,
        message: String,
    },
    Parse {
        path: PathBuf,
        message: String,
    },
    /// The format the loader will read the file in cannot be decided, or the
    /// source is written in the other format. Either way the file would fail
    /// only once the artifact runs.
    Format {
        path: PathBuf,
        message: String,
    },
    /// The file is TypeScript that packing cannot turn into JavaScript: TypeScript
    /// under `node_modules`, `.tsx`, or syntax Node's strip-only mode rejects
    /// (enums, namespaces, parameter properties, and other constructs that need a
    /// transform).
    Unsupported {
        path: PathBuf,
        message: String,
    },
    Resolve {
        specifier: String,
        from: PathBuf,
        message: String,
    },
    UnknownBuiltin {
        specifier: String,
        from: PathBuf,
    },
    OutsideRoot {
        path: PathBuf,
        root: PathBuf,
    },
    /// A static directory named by the graph could not be scanned.
    Scan {
        directory: PathBuf,
        message: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, message }
            | Self::Parse { path, message }
            | Self::Format { path, message }
            | Self::Unsupported { path, message } => {
                write!(formatter, "{}: {message}", path.display())
            }
            Self::Resolve {
                specifier,
                from,
                message,
            } => {
                write!(
                    formatter,
                    "cannot resolve `{specifier}` from {}: {message}",
                    from.display()
                )?;
                if is_package_specifier(specifier) {
                    let package = thinpack_resolve::package_name(specifier);
                    write!(
                        formatter,
                        "\nIf `{package}` is intentionally unused, retry with `--allow-missing {package}` to exclude it."
                    )?;
                }
                Ok(())
            }
            Self::UnknownBuiltin { specifier, from } => write!(
                formatter,
                "unsupported Node.js builtin `{specifier}` in {}",
                from.display()
            ),
            Self::OutsideRoot { path, root } => write!(
                formatter,
                "{} resolves outside the project root {}; the payload is rooted there, so the file would be unreachable at run time. Copy it into the project or install the dependency inside the root",
                path.display(),
                root.display(),
            ),
            Self::Scan { directory, message } => {
                write!(formatter, "{}: {message}", directory.display())
            }
        }
    }
}

impl std::error::Error for Error {}

/// # Errors
///
/// Returns [`Error::Read`] for unreadable or non-UTF-8 modules, [`Error::Parse`]
/// when a module does not parse in the format it will be loaded in, [`Error::Format`]
/// when that format is undecidable or contradicts the source, [`Error::Unsupported`]
/// for TypeScript that cannot be stripped, [`Error::Resolve`] for unresolvable
/// non-optional specifiers and [`Error::UnknownBuiltin`] for Node.js builtins that
/// thinpack does not ship.
pub fn analyze(entry: &Path, fs: &impl FileSystem) -> Result<Analysis, Error> {
    analyze_roots(entry, &[], fs)
}

/// [`analyze`], with package names whose missing dependencies the caller has
/// explicitly excluded (`--allow-missing`).
///
/// # Errors
///
/// Returns the same errors as [`analyze`].
pub fn analyze_with(
    entry: &Path,
    fs: &impl FileSystem,
    allow_missing: &BTreeSet<String>,
    custom_conditions: &[String],
) -> Result<Analysis, Error> {
    analyze_roots_with(entry, &[], fs, allow_missing, custom_conditions)
}

/// Analyze the entry and explicit include roots as one graph.
///
/// Every root is required. A JavaScript root is parsed and its dependencies join
/// the same traversal; any other root is recorded as a required payload file. A
/// module shared by several roots is read and parsed once.
///
/// # Errors
///
/// Returns the same errors as [`analyze`].
pub fn analyze_roots(
    entry: &Path,
    roots: &[PathBuf],
    fs: &impl FileSystem,
) -> Result<Analysis, Error> {
    analyze_roots_with(entry, roots, fs, &BTreeSet::new(), &[])
}

/// [`analyze_roots`], with package names whose missing dependencies the caller has
/// explicitly excluded (`--allow-missing`) and custom package conditions.
///
/// # Errors
///
/// Returns the same errors as [`analyze`].
pub fn analyze_roots_with(
    entry: &Path,
    roots: &[PathBuf],
    fs: &impl FileSystem,
    allow_missing: &BTreeSet<String>,
    custom_conditions: &[String],
) -> Result<Analysis, Error> {
    analyze_roots_with_directories(
        entry,
        roots,
        fs,
        allow_missing,
        custom_conditions,
        &NoStaticDirs,
    )
}

/// Analyze the entry and explicit include roots while expanding static
/// directories through `policy` in the same walk.
///
/// A data directory contributes payload files. A directory selected by a
/// computed load contributes modules with the reach of the selecting module.
/// Expansion continues as those modules discover more directories.
///
/// # Errors
///
/// Returns the same errors as [`analyze`], plus [`Error::Scan`] when a static
/// directory cannot be read.
pub fn analyze_roots_with_directories(
    entry: &Path,
    roots: &[PathBuf],
    fs: &impl FileSystem,
    allow_missing: &BTreeSet<String>,
    custom_conditions: &[String],
    policy: &impl StaticDirPolicy,
) -> Result<Analysis, Error> {
    AnalysisSession::new(entry, roots, fs, allow_missing, custom_conditions, policy).analyze()
}

/// Whether `specifier` names a package rather than a relative, absolute, or
/// builtin module, so `--allow-missing <package>` can exclude it.
fn is_package_specifier(specifier: &str) -> bool {
    !specifier.is_empty()
        && !specifier.starts_with('.')
        && !specifier.starts_with('/')
        && !specifier.starts_with('\\')
        && !specifier.starts_with('#')
        && !specifier.starts_with("node:")
        && !Path::new(specifier).is_absolute()
}

/// A dependency's `package.json` is metadata a program may probe: version
/// checks and feature detection handle its absence, and a config branch that
/// never runs must not stop the pack. The app's own relative manifests stay
/// required.
fn is_dependency_metadata(specifier: &str, is_import: bool) -> bool {
    !is_import
        && specifier.ends_with("/package.json")
        && !specifier.starts_with('.')
        && !specifier.starts_with('#')
        && !Path::new(specifier).is_absolute()
}

/// A dependency package that requires a bare package its own manifest does not
/// declare. Node resolves such an import lazily, so the package's code may only
/// reach it from an optional feature; warn like a conditional dependency instead
/// of failing the whole pack.
fn is_undeclared_dependency(specifier: &str, from: &Path, resolver: &Resolver<'_>) -> bool {
    !specifier.starts_with('.')
        && !specifier.starts_with('/')
        && !specifier.starts_with('#')
        && !specifier.starts_with("node:")
        && thinpack_resolve::is_under_node_modules(from)
        && resolver.declared_dependency(from, specifier) == Some(false)
}

/// Resolves one dependency edge. `None` means an optional, `--allow-missing`, or
/// resolve-only target is absent: each warns because the app owns the failure. A
/// resolve-only reference locates a path without loading it, so a missing target
/// needs no bytes and fails at run time exactly as it does under Node. Any other
/// resolution error fails the pack.
fn resolve_dependency(
    specifier: &str,
    usage: Usage,
    from: &Path,
    resolver: &Resolver<'_>,
    conditions: &Conditions,
    allow_missing: &BTreeSet<String>,
    warnings: &mut Vec<Warning>,
) -> Result<Option<PathBuf>, Error> {
    match resolver.resolve_path_with_conditions(specifier, from, conditions) {
        Ok(path) => Ok(Some(path)),
        Err(error) if usage.optional => {
            let status = if matches!(error, thinpack_resolve::Error::NotFound) {
                "is missing"
            } else {
                "could not be resolved"
            };
            warnings.push(Warning {
                message: format!(
                    "{}: optional dependency `{specifier}` {status} ({error}). The app must handle the error",
                    from.display()
                ),
                strict: false,
            });
            Ok(None)
        }
        Err(error) if usage.conditional => {
            let status = if matches!(error, thinpack_resolve::Error::NotFound) {
                "is missing"
            } else {
                "could not be resolved"
            };
            warnings.push(Warning {
                message: format!(
                    "{}: conditional dependency `{specifier}` {status} ({error}). The app must handle the error if this branch runs",
                    from.display()
                ),
                strict: false,
            });
            Ok(None)
        }
        Err(error) if allow_missing.contains(thinpack_resolve::package_name(specifier)) => {
            warnings.push(Warning {
                message: format!(
                    "{}: dependency `{specifier}` excluded by --allow-missing ({error})",
                    from.display()
                ),
                strict: false,
            });
            Ok(None)
        }
        Err(error)
            if matches!(error, thinpack_resolve::Error::NotFound)
                && usage.deferred
                && is_undeclared_dependency(specifier, from, resolver) =>
        {
            warnings.push(Warning {
                message: format!(
                    "{}: undeclared dependency `{specifier}` is missing ({error}); the package manifest does not declare it and the app must handle the error if that path runs",
                    from.display()
                ),
                strict: false,
            });
            Ok(None)
        }
        Err(error) if usage.resolve_only && matches!(error, thinpack_resolve::Error::NotFound) => {
            warnings.push(Warning {
                message: format!(
                    "{}: resolve-only target `{specifier}` is missing ({error}); the reference is kept and fails at run time if reached",
                    from.display()
                ),
                strict: false,
            });
            Ok(None)
        }
        Err(error) => Err(Error::Resolve {
            specifier: specifier.to_owned(),
            from: from.to_path_buf(),
            message: error.to_string(),
        }),
    }
}

/// How the module graph uses a specifier.
#[derive(Clone, Copy, Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent module edge properties"
)]
struct Usage {
    /// The app owns a failed lookup: every reference is guarded (a `try` block or
    /// `process.getBuiltinModule`), or the edge is optional by dependency or subtree.
    optional: bool,
    /// Every reference only locates the target, so it joins the payload as data
    /// instead of being parsed as a module.
    resolve_only: bool,
    /// Every reference sits in a branch (`if`/`?:`/`&&`/`||`/`??`) that may not run
    /// during this app's lifetime. A missing target is a runtime error only if that
    /// branch executes, so pack warns instead of failing.
    conditional: bool,
    /// Every reference sits inside a function body or catch handler rather than at
    /// module initialization. An undeclared missing dependency is resolved lazily
    /// there, so it only warns like a conditional dependency.
    deferred: bool,
}

impl Usage {
    /// The same usage for an edge that is optional because of a guard, an optional
    /// dependency, or an optional subtree.
    const fn with_optional(self, optional: bool) -> Self {
        Self { optional, ..self }
    }
}

type Specifiers = BTreeMap<(String, bool), Usage>;

/// Records `specifier` when it names a builtin and reports whether it did. A
/// guarded reference to a builtin that may be absent only warns; an unguarded
/// unsupported `node:` or bare Node.js builtin fails the pack.
fn record_builtin(
    specifier: &str,
    optional: bool,
    from: &Path,
    builtins: &mut BTreeMap<String, BTreeSet<PathBuf>>,
    warnings: &mut Vec<Warning>,
) -> Result<bool, Error> {
    let Some(module) = thinpack_caps::module_for_builtin(specifier) else {
        if !specifier.starts_with("node:") && !thinpack_caps::is_node_builtin(specifier) {
            return Ok(false);
        }
        // A guarded `require` or a `process.getBuiltinModule` probe is how an app
        // checks for a builtin that may not ship; warn like an optional dependency
        // instead of failing the pack.
        if optional {
            warnings.push(Warning {
                message: format!(
                    "{}: unsupported Node.js builtin `{specifier}` may be absent; the app must handle ERR_UNKNOWN_BUILTIN_MODULE",
                    from.display()
                ),
                strict: false,
            });
            return Ok(true);
        }
        return Err(Error::UnknownBuiltin {
            specifier: specifier.to_owned(),
            from: from.to_path_buf(),
        });
    };
    if module.optional && optional {
        warnings.push(Warning {
            message: format!(
                "{}: optional builtin `{specifier}` may be absent; the app must handle ERR_UNKNOWN_BUILTIN_MODULE",
                from.display()
            ),
            strict: false,
        });
        return Ok(true);
    }
    let builtin = specifier
        .strip_prefix("node:")
        .unwrap_or(specifier)
        .to_owned();
    builtins
        .entry(builtin)
        .or_default()
        .insert(from.to_path_buf());
    Ok(true)
}

/// The parser dialect for a file: the extension supplies the language and
/// [`thinpack_resolve::format_of`] supplies the module kind the loader will read it
/// in. Parsing with the loader's rule — instead of letting a generic `.js` accept
/// both dialects — is what makes packing reject a file whose syntax and format
/// disagree, rather than leaving that failure to the artifact.
///
/// TypeScript reaches this point after [`typescript::strip`], so it parses as
/// JavaScript. `.mts`/`.cts` fix their format like `.mjs`/`.cjs`, and their format
/// is therefore not diagnosed against the manifest; `.ts` follows the `.js` rules.
fn parser_dialect(
    path: &Path,
    resolver: &Resolver<'_>,
) -> Result<(SourceType, Option<Format>), Error> {
    let extension = path.extension().and_then(|extension| extension.to_str());
    let source_type = match extension {
        Some("ts") => SourceType::unambiguous(),
        Some("mts") => SourceType::mjs(),
        Some("cts") => SourceType::cjs(),
        _ => SourceType::from_path(path).unwrap_or_default(),
    };
    let format_from_extension = matches!(extension, Some("cjs" | "mjs" | "cts" | "mts"));
    if format_from_extension {
        return Ok((source_type, None));
    }
    let format = resolver.format_of(path).map_err(|error| Error::Format {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    let source_type = match format {
        Format::Esm => source_type.with_module(true),
        Format::CommonJs => source_type.with_commonjs(true),
        // JSON and native addons are data, not modules; `analyze` skips them
        // before parsing.
        Format::Json | Format::Native => source_type,
    };
    Ok((source_type, Some(format)))
}

/// Explains a file whose syntax belongs to the other module format than the one its
/// path resolves to. The loader would reject it after the artifact is written, so
/// packing fails first and names the two ways to ask for the format it is written in.
/// Packing reads the file on disk; a hook that assigns a format or source only runs
/// in the artifact, so the message says why a hook cannot resolve this failure.
fn format_mismatch(path: &Path, format: Format) -> Option<String> {
    // A TypeScript file switches formats through its TypeScript extension, the
    // same choice Node documents for `.ts`.
    let commonjs = if thinpack_resolve::is_typescript(path) {
        ".cts"
    } else {
        ".cjs"
    };
    let esm = if thinpack_resolve::is_typescript(path) {
        ".mts"
    } else {
        ".mjs"
    };
    match format {
        Format::Esm => Some(format!(
            "uses CommonJS syntax but is loaded as an ES module; rename it to {commonjs} or remove \"type\": \"module\" from the nearest package.json. The analyzer does not run loader hooks; it uses the source and format on disk"
        )),
        Format::CommonJs => Some(format!(
            "uses ES module syntax but is loaded as CommonJS; rename it to {esm} or add \"type\": \"module\" to the nearest package.json. The analyzer does not run loader hooks; it uses the source and format on disk"
        )),
        Format::Json | Format::Native => None,
    }
}

/// What the walk collects besides the module edges themselves.
#[derive(Default)]
struct WalkOutput {
    warnings: Vec<Warning>,
    data_files: BTreeSet<PathBuf>,
}

struct ParsedModule {
    specifiers: Specifiers,
    detected: Option<Format>,
    static_dirs: BTreeMap<PathBuf, StaticDir>,
    guarded_dirs: BTreeMap<PathBuf, StaticDir>,
    // Manifest specifiers resolve relative to this module, not the whole graph.
    bin_selections: BTreeMap<String, BTreeSet<String>>,
}

struct FileOutcome {
    parsed: ParsedModule,
    output: WalkOutput,
}

/// How strongly the graph reaches a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reach {
    Optional,
    Required,
}

/// A module first reached through an optional edge. Its resolution warnings are
/// kept aside so a later required edge can replace them with the required ones.
struct OptionalModule {
    parsed: ParsedModule,
    warnings: Vec<Warning>,
}

struct NoStaticDirs;

impl StaticDirPolicy for NoStaticDirs {
    fn expand(
        &self,
        _directory: &Path,
        _filter: &StaticDir,
        _data: bool,
        _modules: bool,
    ) -> io::Result<DirectoryExpansion> {
        Ok(DirectoryExpansion::default())
    }
}

/// One graph walk. It owns the frontier, reachability, diagnostics, and static
/// directory expansion, so a directory discovered late joins the same walk
/// instead of restarting analysis over the whole graph.
struct AnalysisSession<'a, P: StaticDirPolicy> {
    fs: &'a dyn FileSystem,
    resolver: Resolver<'a>,
    modules: ModuleCache,
    allow_missing: &'a BTreeSet<String>,
    custom_conditions: &'a [String],
    policy: &'a P,
    workers: OnceLock<usize>,
    pending_required: VecDeque<PathBuf>,
    pending_optional: VecDeque<PathBuf>,
    visited: BTreeMap<PathBuf, Reach>,
    required: BTreeSet<PathBuf>,
    /// Initial and discovered non-module roots, which join the result as data
    /// after the walk instead of being parsed.
    data_roots: BTreeMap<PathBuf, Reach>,
    /// Files found by an enumerated directory; a file also reached as a module
    /// stays out of `data_files`.
    scanned_data: BTreeSet<PathBuf>,
    expanded_data: BTreeSet<PathBuf>,
    expanded_extensions: BTreeMap<(PathBuf, Reach), BTreeSet<String>>,
    static_dirs: BTreeMap<PathBuf, StaticDir>,
    skipped: BTreeSet<PathBuf>,
    /// Parsed modules first reached through an optional edge. A later required
    /// edge promotes the module from this cache instead of reading it again.
    optional_modules: BTreeMap<PathBuf, OptionalModule>,
    builtins: BTreeMap<String, BTreeSet<PathBuf>>,
    formats: BTreeMap<PathBuf, Format>,
    output: WalkOutput,
}

impl<'a, P: StaticDirPolicy> AnalysisSession<'a, P> {
    fn new(
        entry: &Path,
        roots: &[PathBuf],
        fs: &'a dyn FileSystem,
        allow_missing: &'a BTreeSet<String>,
        custom_conditions: &'a [String],
        policy: &'a P,
    ) -> Self {
        let roots: BTreeSet<PathBuf> = roots.iter().cloned().collect();
        let mut data_roots = BTreeMap::new();
        let mut module_roots = Vec::new();
        for root in roots {
            if thinpack_resolve::is_javascript(&root) {
                module_roots.push(root);
            } else {
                data_roots.insert(root, Reach::Required);
            }
        }
        let mut pending_required = VecDeque::with_capacity(module_roots.len() + 1);
        pending_required.push_back(entry.to_path_buf());
        pending_required.extend(module_roots);
        Self {
            fs,
            resolver: Resolver::new(fs),
            modules: ModuleCache::default(),
            allow_missing,
            custom_conditions,
            policy,
            workers: OnceLock::new(),
            pending_required,
            pending_optional: VecDeque::new(),
            visited: BTreeMap::new(),
            required: BTreeSet::new(),
            data_roots,
            scanned_data: BTreeSet::new(),
            expanded_data: BTreeSet::new(),
            expanded_extensions: BTreeMap::new(),
            static_dirs: BTreeMap::new(),
            skipped: BTreeSet::new(),
            optional_modules: BTreeMap::new(),
            builtins: BTreeMap::new(),
            formats: BTreeMap::new(),
            output: WalkOutput::default(),
        }
    }

    fn analyze(mut self) -> Result<Analysis, Error> {
        let mut allocator = Allocator::default();
        let mut outcomes = BTreeMap::new();
        let mut ready_required = VecDeque::new();
        let mut ready_optional = VecDeque::new();
        loop {
            if !self.pending_required.is_empty() {
                self.prepare_wave(&self.pending_required, &mut outcomes, &mut allocator);
                // New required edges go ahead of earlier siblings even when
                // the siblings have already finished parsing.
                for path in self.pending_required.drain(..).rev() {
                    ready_required.push_front(path);
                }
            }
            if let Some(path) = ready_required.pop_front() {
                self.visit(path, Reach::Required, &mut outcomes)?;
                continue;
            }
            if ready_optional.is_empty() {
                if self.pending_optional.is_empty() {
                    break;
                }
                self.prepare_wave(&self.pending_optional, &mut outcomes, &mut allocator);
                std::mem::swap(&mut ready_optional, &mut self.pending_optional);
            }
            if let Some(path) = ready_optional.pop_front() {
                self.visit(path, Reach::Optional, &mut outcomes)?;
            }
        }

        let mut files: BTreeSet<PathBuf> = self.visited.into_keys().collect();
        let mut required = self.required;
        for (path, reach) in self.data_roots {
            if reach == Reach::Required {
                required.insert(path.clone());
            }
            files.insert(path);
        }
        let mut data_files = self.output.data_files;
        data_files.extend(
            self.scanned_data
                .into_iter()
                .filter(|path| !files.contains(path)),
        );
        let mut warnings = self.output.warnings;
        warnings.extend(
            self.optional_modules
                .into_values()
                .flat_map(|module| module.warnings),
        );
        warnings.sort();
        warnings.dedup();
        let manifests = self.resolver.manifests();
        let mut contents = self.resolver.into_manifest_contents();
        let mut stripped = BTreeMap::new();
        for (path, source) in self.modules.into_sources() {
            match Arc::unwrap_or_clone(source) {
                ModuleSource::JavaScript(source) => {
                    contents.insert(path, source.into_bytes());
                }
                ModuleSource::Stripped(source) => {
                    if files.contains(&path) {
                        stripped.insert(path, source);
                    }
                }
            }
        }
        Ok(Analysis {
            files: files.into_iter().collect(),
            required,
            manifests,
            builtins: self.builtins,
            formats: self.formats,
            data_files,
            static_dirs: self.static_dirs,
            stripped,
            contents,
            warnings,
        })
    }

    fn prepare_wave(
        &self,
        pending: &VecDeque<PathBuf>,
        outcomes: &mut BTreeMap<PathBuf, Result<FileOutcome, Error>>,
        allocator: &mut Allocator,
    ) {
        let mut seen = BTreeSet::new();
        let batch: Vec<_> = pending
            .iter()
            .filter(|&path| {
                !self.visited.contains_key(path)
                    && !outcomes.contains_key(path)
                    && !is_json(path)
                    && !is_native_addon(path)
                    && seen.insert(path)
            })
            .map(PathBuf::as_path)
            .collect();
        let results = self.analyze_batch(&batch, allocator);
        outcomes.extend(batch.into_iter().map(Path::to_path_buf).zip(results));
    }

    fn analyze_batch(
        &self,
        batch: &[&Path],
        allocator: &mut Allocator,
    ) -> Vec<Result<FileOutcome, Error>> {
        let (modules, fs, resolver) = (&self.modules, self.fs, &self.resolver);
        let analyze_file =
            |path, allocator: &Allocator| modules.analyze_file(path, fs, resolver, allocator);
        let workers = match batch.len() {
            count @ 0..=1 => count,
            count => count.min(
                *self
                    .workers
                    .get_or_init(|| thread::available_parallelism().map_or(1, usize::from)),
            ),
        };
        if workers < 2 {
            return batch
                .iter()
                .map(|&path| {
                    let result = analyze_file(path, allocator);
                    allocator.reset();
                    result
                })
                .collect();
        }

        let cursor = AtomicUsize::new(0);
        let results: Vec<_> = batch.iter().map(|_| OnceLock::new()).collect();
        let run = |allocator: &mut Allocator| {
            loop {
                let index = cursor.fetch_add(1, Ordering::Relaxed);
                let Some(&path) = batch.get(index) else { break };
                results[index].get_or_init(|| analyze_file(path, allocator));
                allocator.reset();
            }
        };
        thread::scope(|scope| {
            for _ in 1..workers {
                scope.spawn(|| run(&mut Allocator::default()));
            }
            run(allocator);
        });
        results
            .into_iter()
            .map(|result| result.into_inner().unwrap())
            .collect()
    }

    fn visit(
        &mut self,
        path: PathBuf,
        reach: Reach,
        outcomes: &mut BTreeMap<PathBuf, Result<FileOutcome, Error>>,
    ) -> Result<(), Error> {
        match self.visited.get(&path).copied() {
            Some(Reach::Optional) if reach == Reach::Required => {
                self.visited.insert(path.clone(), Reach::Required);
                self.required.insert(path.clone());
                let Some(module) = self.optional_modules.remove(&path) else {
                    return Ok(());
                };
                self.walk_dependencies(&path, &module.parsed, reach)?;
                return self.expand_module_dirs(&module.parsed, reach);
            }
            Some(_) => return Ok(()),
            None => {}
        }

        self.visited.insert(path.clone(), reach);
        if reach == Reach::Required {
            self.required.insert(path.clone());
        }
        if is_json(&path) || is_native_addon(&path) {
            return Ok(());
        }

        let FileOutcome { parsed, output } = outcomes.remove(&path).expect("prepared module")?;
        self.output.warnings.extend(output.warnings);
        self.output.data_files.extend(output.data_files);
        let warnings = self.output.warnings.len();
        self.walk_dependencies(&path, &parsed, reach)?;
        let optional_warnings =
            (reach == Reach::Optional).then(|| self.output.warnings.split_off(warnings));
        self.expand_module_dirs(&parsed, reach)?;
        if let Some(warnings) = optional_warnings {
            self.optional_modules
                .insert(path, OptionalModule { parsed, warnings });
        }
        Ok(())
    }

    fn walk_dependencies(
        &mut self,
        path: &Path,
        parsed: &ParsedModule,
        reach: Reach,
    ) -> Result<(), Error> {
        let optional_subtree = reach == Reach::Optional;
        if let Some(format) = parsed.detected {
            self.formats.insert(path.to_path_buf(), format);
        }
        let optional_dependencies = self.resolver.optional_dependencies(path);
        for ((specifier, is_import), usage) in &parsed.specifiers {
            // A dependency listed in `optionalDependencies` is optional even when the
            // request is unguarded, so a hoisted install the payload cannot reach is
            // omitted with a warning instead of failing the pack. The inherited edge is
            // deliberately excluded here: `record_builtin` decides whether to link an
            // optional builtin from the reference itself.
            let direct_optional = usage.optional
                || is_dependency_metadata(specifier, *is_import)
                || thinpack_resolve::is_optional_dependency(specifier, &optional_dependencies);
            if record_builtin(
                specifier,
                direct_optional,
                path,
                &mut self.builtins,
                &mut self.output.warnings,
            )? {
                continue;
            }
            // Every file under an optional edge is optional, however the file itself
            // reaches its dependencies. Required targets are visited first, so a file
            // also reachable by a required edge still fails the pack.
            let optional_edge = optional_subtree || direct_optional;
            let conditions = Conditions {
                import: *is_import,
                custom: self.custom_conditions.to_vec(),
            };
            let Some(resolved) = resolve_dependency(
                specifier,
                usage.with_optional(optional_edge),
                path,
                &self.resolver,
                &conditions,
                self.allow_missing,
                &mut self.output.warnings,
            )?
            else {
                continue;
            };
            // A resolve-only reference only locates the target. Data and
            // manifests join the payload as bytes; a JavaScript module can be
            // passed to a later require, so carry its dependency graph too
            // (Jest loads the runner it located with require.resolve).
            if usage.resolve_only {
                if resolved
                    .file_name()
                    .is_some_and(|name| name == "package.json")
                    && let Some(bins) = parsed.bin_selections.get(specifier)
                {
                    self.include_selected_bins(&resolved, bins, optional_edge)?;
                }
                if thinpack_resolve::is_javascript(&resolved) {
                    if optional_edge {
                        self.queue_optional(resolved);
                    } else {
                        self.queue_required(resolved);
                    }
                } else {
                    self.output.data_files.insert(resolved);
                }
            } else if optional_edge {
                self.queue_optional(resolved);
            } else {
                self.queue_required(resolved);
            }
        }
        Ok(())
    }

    fn include_selected_bins(
        &mut self,
        manifest: &Path,
        bins: &BTreeSet<String>,
        optional: bool,
    ) -> Result<(), Error> {
        for bin in bins {
            self.include_selected_bin(manifest, bin, optional)?;
        }
        Ok(())
    }

    /// Queue one executable target that a computed module load selected from a
    /// resolved package manifest. The manifest can be resolved for its version
    /// without selecting anything; only a literal `pkg.bin[name]` used as a module
    /// target reaches this path.
    fn include_selected_bin(
        &mut self,
        manifest: &Path,
        name: &str,
        optional: bool,
    ) -> Result<(), Error> {
        let bin = self
            .resolver
            .declared_bin(manifest, name)
            .map_err(|error| Error::Format {
                path: manifest.to_path_buf(),
                message: error.to_string(),
            })?;
        let Some(bin) = bin else {
            return Ok(());
        };
        if !self.resolver.is_file(&bin) {
            self.output.warnings.push(Warning {
                message: format!(
                    "{}: declared bin {} is missing; the app must handle the error",
                    manifest.display(),
                    bin.display()
                ),
                strict: false,
            });
            return Ok(());
        }
        if thinpack_resolve::is_javascript(&bin) {
            if optional {
                self.queue_optional(bin);
            } else {
                self.queue_required(bin);
            }
        } else {
            self.output.data_files.insert(bin);
        }
        Ok(())
    }

    fn queue_required(&mut self, path: PathBuf) {
        if self.visited.get(&path) == Some(&Reach::Required) {
            return;
        }
        self.pending_required.push_front(path);
    }

    fn queue_optional(&mut self, path: PathBuf) {
        if self.visited.contains_key(&path) {
            return;
        }
        self.pending_optional.push_back(path);
    }

    fn expand_module_dirs(&mut self, parsed: &ParsedModule, reach: Reach) -> Result<(), Error> {
        self.expand_static_dirs(&parsed.static_dirs, reach)?;
        self.expand_static_dirs(&parsed.guarded_dirs, Reach::Optional)
    }

    fn expand_static_dirs(
        &mut self,
        dirs: &BTreeMap<PathBuf, StaticDir>,
        reach: Reach,
    ) -> Result<(), Error> {
        for (directory, filter) in dirs {
            record_static_dir(&mut self.static_dirs, directory.clone(), filter.clone());
            if self.skipped.contains(directory) {
                continue;
            }
            let collect_data = filter.is_enumerated() && !self.expanded_data.contains(directory);
            let required_extensions = self
                .expanded_extensions
                .get(&(directory.clone(), Reach::Required));
            let expanded = self.expanded_extensions.get(&(directory.clone(), reach));
            let extensions: BTreeSet<_> = filter
                .module_extensions()
                .into_iter()
                .flatten()
                .filter(|extension| {
                    required_extensions.is_none_or(|set| !set.contains(*extension))
                        && expanded.is_none_or(|set| !set.contains(*extension))
                })
                .cloned()
                .collect();
            let collect_modules = !extensions.is_empty();
            if !collect_data && !collect_modules {
                continue;
            }
            let filter = StaticDir {
                enumerated: filter.enumerated,
                modules: collect_modules.then(|| extensions.clone()),
                runtime_package: filter.runtime_package,
            };

            let expansion = self
                .policy
                .expand(directory, &filter, collect_data, collect_modules)
                .map_err(|error| Error::Scan {
                    directory: directory.clone(),
                    message: error.to_string(),
                })?;
            if let Some(reason) = expansion.skipped {
                self.output.warnings.push(Warning {
                    message: format!(
                        "static directory {} {reason}; add it with --include",
                        directory.display()
                    ),
                    strict: false,
                });
                self.skipped.insert(directory.clone());
                continue;
            }
            if collect_data {
                self.expanded_data.insert(directory.clone());
                self.scanned_data.extend(expansion.data);
            }
            if collect_modules {
                self.expanded_extensions
                    .entry((directory.clone(), reach))
                    .or_default()
                    .extend(extensions);
                let mut modules = expansion.modules;
                modules.sort();
                modules.dedup();
                for path in modules {
                    if thinpack_resolve::is_javascript(&path) {
                        match reach {
                            Reach::Optional => self.queue_optional(path),
                            Reach::Required => self.queue_required(path),
                        }
                    } else {
                        let current = self.data_roots.entry(path).or_insert(reach);
                        *current = (*current).max(reach);
                    }
                }
            }
        }
        Ok(())
    }
}

fn is_json(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "json")
}

fn is_native_addon(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "node")
}

#[derive(Clone)]
enum ModuleSource {
    JavaScript(String),
    Stripped(String),
}

impl ModuleSource {
    fn text(&self) -> &str {
        match self {
            Self::JavaScript(source) | Self::Stripped(source) => source,
        }
    }
}

type ModuleSyntax<'a> = (Program<'a>, Option<Format>);
type ParserDialect = (SourceType, Option<Format>);

#[derive(Default)]
struct ModuleCache {
    entries: RwLock<BTreeMap<PathBuf, Arc<CachedModule>>>,
}

#[derive(Default)]
struct CachedModule {
    source: OnceLock<Result<Arc<ModuleSource>, Error>>,
    dialect: OnceLock<Result<ParserDialect, Error>>,
    constants: OnceLock<Arc<constants::Properties>>,
    require_exports: OnceLock<BTreeSet<String>>,
}

impl ModuleCache {
    fn entry(&self, path: &Path) -> Arc<CachedModule> {
        if let Some(module) = self.entries.read().unwrap().get(path) {
            return Arc::clone(module);
        }
        Arc::clone(
            self.entries
                .write()
                .unwrap()
                .entry(path.to_path_buf())
                .or_default(),
        )
    }

    fn analyze_file(
        &self,
        path: &Path,
        fs: &dyn FileSystem,
        resolver: &Resolver<'_>,
        allocator: &Allocator,
    ) -> Result<FileOutcome, Error> {
        let module = self.entry(path);
        let source = module.source(path, fs)?;
        let syntax = parse_module(
            allocator,
            source.text(),
            path,
            resolver,
            module.dialect(path, resolver)?,
        )?;
        let mut output = WalkOutput::default();
        if syntax.1 == Some(Format::Esm) {
            output.warnings.push(Warning {
                message: format!(
                    "{}: contains ES module syntax in a package without \"type\"; packed as an ES module. Add \"type\": \"module\" to the nearest package.json to make the format explicit",
                    path.display()
                ),
                strict: false,
            });
        }
        let parsed =
            collect_specifiers_isolated(syntax, path, fs, resolver, self, &mut output, allocator);
        Ok(FileOutcome { parsed, output })
    }

    fn constants(
        &self,
        path: &Path,
        fs: &dyn FileSystem,
        resolver: &Resolver<'_>,
        allocator: &Allocator,
    ) -> Arc<constants::Properties> {
        let module = self.entry(path);
        Arc::clone(module.constants.get_or_init(|| {
            let values = module.source(path, fs).and_then(|source| {
                let dialect = module.dialect(path, resolver)?;
                let source = source.text();
                if !source.contains(':') || !source.contains(['\'', '"', '`']) {
                    return Ok(constants::Properties::default());
                }
                let (program, _) = parse_module(allocator, source, path, resolver, dialect)?;
                Ok(constants::read(&program))
            });
            Arc::new(values.unwrap_or_default())
        }))
    }

    fn exports_require_wrapper(
        &self,
        path: &Path,
        name: &str,
        fs: &dyn FileSystem,
        resolver: &Resolver<'_>,
    ) -> bool {
        let module = self.entry(path);
        module
            .require_exports
            .get_or_init(|| {
                let Ok(source) = module.source(path, fs) else {
                    return BTreeSet::new();
                };
                let source = source.text();
                if !source.contains("typeof") || !source.contains("require") {
                    return BTreeSet::new();
                }
                let allocator = Allocator::default();
                let Ok((program, _)) = module
                    .dialect(path, resolver)
                    .and_then(|dialect| parse_module(&allocator, source, path, resolver, dialect))
                else {
                    return BTreeSet::new();
                };
                let semantic = SemanticBuilder::new()
                    .with_build_nodes(true)
                    .build(&program)
                    .semantic;
                require::exported_esbuild_wrappers(&program, &semantic)
            })
            .contains(name)
    }

    fn into_sources(self) -> impl Iterator<Item = (PathBuf, Arc<ModuleSource>)> {
        self.entries
            .into_inner()
            .unwrap()
            .into_iter()
            .filter_map(|(path, module)| {
                let module = Arc::into_inner(module).expect("analysis workers have finished");
                module
                    .source
                    .into_inner()?
                    .ok()
                    .map(|source| (path, source))
            })
    }
}

impl CachedModule {
    fn source(&self, path: &Path, fs: &dyn FileSystem) -> Result<Arc<ModuleSource>, Error> {
        self.source
            .get_or_init(|| {
                let bytes = fs.read(path).map_err(|error| Error::Read {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                })?;
                let source = String::from_utf8(bytes).map_err(|_| Error::Read {
                    path: path.to_path_buf(),
                    message: "module is not valid UTF-8".to_owned(),
                })?;
                Ok(Arc::new(if thinpack_resolve::is_typescript(path) {
                    ModuleSource::Stripped(typescript::strip(path, source)?)
                } else {
                    ModuleSource::JavaScript(source)
                }))
            })
            .clone()
    }

    fn dialect(&self, path: &Path, resolver: &Resolver<'_>) -> Result<ParserDialect, Error> {
        self.dialect
            .get_or_init(|| parser_dialect(path, resolver))
            .clone()
    }
}

fn parse_module<'a>(
    allocator: &'a Allocator,
    source: &'a str,
    path: &Path,
    resolver: &Resolver<'_>,
    (source_type, format): ParserDialect,
) -> Result<ModuleSyntax<'a>, Error> {
    let parsed = Parser::new(allocator, source, source_type).parse();
    if parsed.diagnostics.is_empty() {
        return Ok((parsed.program, None));
    }

    let alternate_type = match format {
        Some(Format::CommonJs) => Some(source_type.with_module(true)),
        Some(Format::Esm) => Some(source_type.with_commonjs(true)),
        _ => None,
    };
    if let (Some(alternate_type), Some(format)) = (alternate_type, format) {
        let alternate = Parser::new(allocator, source, alternate_type).parse();
        if alternate.diagnostics.is_empty() {
            if format == Format::CommonJs {
                // Only a typeless package opts into Node's detect-module fallback.
                let package_type = resolver.package_type(path).map_err(|error| Error::Format {
                    path: path.to_path_buf(),
                    message: error.to_string(),
                })?;
                if package_type.is_none() {
                    return Ok((alternate.program, Some(Format::Esm)));
                }
            }
            if let Some(message) = format_mismatch(path, format) {
                return Err(Error::Format {
                    path: path.to_path_buf(),
                    message,
                });
            }
        }
    }

    let messages: Vec<String> = parsed.diagnostics.iter().map(ToString::to_string).collect();
    Err(Error::Parse {
        path: path.to_path_buf(),
        message: messages.join("; "),
    })
}

fn collect_specifiers_isolated(
    (program, detected): ModuleSyntax<'_>,
    path: &Path,
    fs: &dyn FileSystem,
    resolver: &Resolver<'_>,
    modules: &ModuleCache,
    output: &mut WalkOutput,
    allocator: &Allocator,
) -> ParsedModule {
    let source = program.source_text;
    // Escaped identifiers and string literals can hide any of the trigger names.
    let escaped = source.contains('\\');
    let module_loads = escaped
        || ["require", "import", "getBuiltinModule"]
            .into_iter()
            .any(|name| source.contains(name));
    let asset_calls = escaped
        || ["readFile", "createReadStream", "readdir"]
            .into_iter()
            .any(|name| source.contains(name));

    if !escaped
        && !module_loads
        && !asset_calls
        && !source.contains("import(")
        && !source.contains("import.meta")
        && !has_capability_global(source)
    {
        return StaticSpecifiers::collect(
            &program,
            detected,
            path,
            resolver,
            &mut output.data_files,
        );
    }

    let full_nodes = needs_full_nodes(&program, escaped, asset_calls);
    let builder = SemanticBuilder::new();
    let builder = if full_nodes {
        builder.with_build_nodes(true)
    } else {
        builder
    };
    let semantic = builder.build(&program).semantic;
    let late_import_bindings =
        if full_nodes && module_loads && (escaped || source.contains("Function")) {
            require::late_import_bindings(&semantic)
        } else {
            BTreeMap::new()
        };
    let late_import_factories = late_import_bindings
        .values()
        .map(|late_import| late_import.span)
        .collect();
    let require_bindings = if full_nodes && module_loads {
        require::bindings(&semantic)
    } else {
        BTreeSet::new()
    };
    let parameter_specifiers = if full_nodes && module_loads {
        require::parameter_specifiers(&semantic)
    } else {
        BTreeMap::new()
    };
    let mut collector = SpecifierCollector {
        path,
        program: &program,
        specifiers: BTreeMap::new(),
        try_depth: 0,
        conditional_depth: 0,
        function_depth: 0,
        catch_depth: 0,
        semantic: &semantic,
        require_bindings,
        named_imports: None,
        late_import_bindings,
        late_import_factories,
        manifest_bindings: BTreeMap::new(),
        importer_url_stable: Cell::new((!source.contains("import")).then_some(true)),
        module_loads: match (module_loads, full_nodes) {
            (false, _) => ModuleLoads::None,
            (true, false) => ModuleLoads::Literal,
            (true, true) => ModuleLoads::Full,
        },
        asset_calls,
        worker_threads: false,
        worker_candidates: BTreeMap::new(),
        parameter_specifiers,
        constants: None,
        constant_dependencies: None,
        modules,
        allocator,
        warnings: &mut output.warnings,
        data_files: &mut output.data_files,
        static_dirs: BTreeMap::new(),
        guarded_dirs: BTreeMap::new(),
        bin_selections: BTreeMap::new(),
        fs,
        resolver,
    };
    collector.visit_program(&program);
    if full_nodes {
        collector.record_worker_modules();
    }
    ParsedModule {
        specifiers: collector.specifiers,
        detected,
        static_dirs: collector.static_dirs,
        guarded_dirs: collector.guarded_dirs,
        bin_selections: collector.bin_selections,
    }
}

fn has_capability_global(source: &str) -> bool {
    static GLOBALS: OnceLock<Vec<&str>> = OnceLock::new();
    GLOBALS
        .get_or_init(|| {
            thinpack_caps::MODULES
                .iter()
                .flat_map(|module| module.globals.iter().copied())
                .chain(["globalThis"])
                .collect()
        })
        .iter()
        .any(|name| source.contains(name))
}

struct StaticSpecifiers<'s> {
    path: &'s Path,
    resolver: &'s Resolver<'s>,
    specifiers: Specifiers,
    data_files: &'s mut BTreeSet<PathBuf>,
}

impl<'s> StaticSpecifiers<'s> {
    fn collect(
        program: &Program<'_>,
        detected: Option<Format>,
        path: &'s Path,
        resolver: &'s Resolver<'s>,
        data_files: &'s mut BTreeSet<PathBuf>,
    ) -> ParsedModule {
        let mut collector = Self {
            path,
            resolver,
            specifiers: BTreeMap::new(),
            data_files,
        };
        collector.visit_program(program);
        ParsedModule {
            specifiers: collector.specifiers,
            detected,
            static_dirs: BTreeMap::new(),
            guarded_dirs: BTreeMap::new(),
            bin_selections: BTreeMap::new(),
        }
    }

    fn add(&mut self, literal: &StringLiteral<'_>) {
        self.specifiers.insert(
            (js_string(literal.value), true),
            Usage {
                optional: false,
                resolve_only: false,
                conditional: false,
                deferred: false,
            },
        );
    }
}

impl<'a> VisitJs<'a> for StaticSpecifiers<'_> {
    fn visit_import_declaration(&mut self, declaration: &ImportDeclaration<'a>) {
        self.add(&declaration.source);
        walk_js::walk_import_declaration(self, declaration);
    }

    fn visit_export_from_declaration(&mut self, declaration: &ExportFromDeclaration<'a>) {
        self.add(&declaration.source);
        walk_js::walk_export_from_declaration(self, declaration);
    }

    fn visit_export_all_declaration(&mut self, declaration: &ExportAllDeclaration<'a>) {
        self.add(&declaration.source);
        walk_js::walk_export_all_declaration(self, declaration);
    }

    fn visit_string_literal(&mut self, literal: &StringLiteral<'a>) {
        self.data_files
            .extend(sibling_declaration(self.path, self.resolver, literal));
    }
}

fn needs_full_nodes(program: &Program<'_>, escaped: bool, asset_calls: bool) -> bool {
    // MessageChannel and MessagePort can select worker_threads as globals.
    if escaped
        || asset_calls
        || [
            "worker_threads",
            "Worker",
            "MessageChannel",
            "MessagePort",
            "Function",
            "createRequire",
            ".resolve",
            "import.meta",
            "eval",
        ]
        .into_iter()
        .any(|name| program.source_text.contains(name))
    {
        return true;
    }
    let mut check = NodeRequirements::default();
    check.visit_program(program);
    check.full_nodes
}

fn literal_module_argument<'a, 'e>(argument: &'e Argument<'a>) -> Option<&'e StringLiteral<'a>> {
    match argument.as_expression()?.without_parentheses() {
        Expression::StringLiteral(literal) => Some(literal),
        _ => None,
    }
}

#[derive(Default)]
struct NodeRequirements {
    full_nodes: bool,
}

impl<'a> VisitJs<'a> for NodeRequirements {
    fn visit_expression(&mut self, expression: &Expression<'a>) {
        if !self.full_nodes {
            walk_js::walk_expression(self, expression);
        }
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        let callee = call.callee.without_parentheses();
        let name = match callee {
            Expression::Identifier(identifier) => identifier.name.as_str(),
            Expression::StaticMemberExpression(member) => member.property.name.as_str(),
            _ => "",
        };
        if matches!(name, "require" | "import" | "getBuiltinModule")
            && call
                .arguments
                .first()
                .is_some_and(|argument| literal_module_argument(argument).is_none())
        {
            self.full_nodes = true;
        } else if matches!(callee, Expression::Identifier(_))
            && matches!(name, "require" | "module")
        {
            self.visit_arguments(&call.arguments);
        } else {
            walk_js::walk_call_expression(self, call);
        }
    }

    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        self.full_nodes |= matches!(identifier.name.as_str(), "require" | "module");
    }

    fn visit_import_expression(&mut self, expression: &ImportExpression<'a>) {
        self.full_nodes |= !matches!(expression.source, Expression::StringLiteral(_));
        walk_js::walk_import_expression(self, expression);
    }

    fn visit_import_meta(&mut self, _meta: &ImportMeta) {
        self.full_nodes = true;
    }
}

/// The path expression a module load names, unwrapping `pathToFileURL(...)`.
fn module_target<'a>(expression: &'a Expression<'a>) -> &'a Expression<'a> {
    let Expression::CallExpression(call) = expression.without_parentheses() else {
        return expression;
    };
    let is_path_to_file_url = matches!(
        call.callee.without_parentheses(),
        Expression::Identifier(identifier) if identifier.name == "pathToFileURL"
    ) || matches!(
        call.callee.without_parentheses(),
        Expression::StaticMemberExpression(member) if member.property.name == "pathToFileURL"
    );
    if is_path_to_file_url
        && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
    {
        return argument.without_parentheses();
    }
    expression
}

fn js_string(value: oxc_str::JSStr<'_>) -> String {
    value
        .as_str()
        .map_or_else(|| value.display().to_string(), str::to_owned)
}

/// A raw module path rendered as a resolver specifier. A drive-less absolute
/// path (`/app` on Windows) renders with backslashes but is still a POSIX payload
/// path, so keep the leading `/` the resolver's absolute check expects.
fn path_specifier(path: &Path) -> String {
    if path.has_root() && !path.is_absolute() {
        path.to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/")
    } else {
        path.to_string_lossy().into_owned()
    }
}

/// Whether `call` reads an asset through `readFile`, `readFileSync`, or
/// `createReadStream` on any receiver. Direct reads keep their long-standing
/// receiver-independent behavior; only inference needs a proven `fs` binding.
fn is_direct_asset_read(call: &CallExpression<'_>) -> bool {
    let Some(member) = call.callee.as_member_expression() else {
        return false;
    };
    matches!(
        member
            .static_property_name()
            .and_then(oxc_str::JSStr::as_str),
        Some("readFile" | "readFileSync" | "createReadStream")
    )
}

/// The global an expression names, either bare or through `globalThis`.
fn global_name<'a>(expression: &'a Expression<'_>) -> Option<&'a str> {
    match expression {
        Expression::Identifier(identifier) => Some(identifier.name.as_str()),
        Expression::StaticMemberExpression(member) => match &member.object {
            Expression::Identifier(object) if object.name == "globalThis" => {
                Some(member.property.name.as_str())
            }
            _ => None,
        },
        _ => None,
    }
}

enum ModuleLoads {
    None,
    Literal,
    Full,
}

struct SpecifierCollector<'a, 's> {
    path: &'s Path,
    program: &'s Program<'a>,
    specifiers: Specifiers,
    try_depth: usize,
    conditional_depth: usize,
    function_depth: usize,
    catch_depth: usize,
    semantic: &'s Semantic<'a>,
    require_bindings: BTreeSet<SymbolId>,
    named_imports: Option<BTreeMap<SymbolId, (&'a str, &'a str)>>,
    late_import_bindings: BTreeMap<SymbolId, require::LateImport>,
    /// The constructor expressions that belong to a stable late-import binding.
    late_import_factories: BTreeSet<Span>,
    /// Bindings assigned by `require.resolve`/`import.meta.resolve` to a literal
    /// package manifest.
    manifest_bindings: BTreeMap<SymbolId, BTreeSet<String>>,
    /// Lazily proven once per module: whether no `import.meta` use can change the
    /// module URL.
    importer_url_stable: Cell<Option<bool>>,
    module_loads: ModuleLoads,
    asset_calls: bool,
    /// Whether this module loads `worker_threads`; a computed `__dirname` path to
    /// an existing JavaScript file may then be the worker it starts.
    worker_threads: bool,
    worker_candidates: BTreeMap<PathBuf, bool>,
    /// Parameters of same-file functions and methods used as module specifiers,
    /// with the argument every direct call passes for them.
    parameter_specifiers: BTreeMap<SymbolId, require::ParameterArguments<'a>>,
    /// Literal properties of this module and its direct relative dependencies.
    constants: Option<constants::Constants>,
    constant_dependencies: Option<BTreeSet<PathBuf>>,
    modules: &'s ModuleCache,
    allocator: &'s Allocator,
    warnings: &'s mut Vec<Warning>,
    data_files: &'s mut BTreeSet<PathBuf>,
    static_dirs: BTreeMap<PathBuf, StaticDir>,
    guarded_dirs: BTreeMap<PathBuf, StaticDir>,
    bin_selections: BTreeMap<String, BTreeSet<String>>,
    fs: &'s dyn FileSystem,
    resolver: &'s Resolver<'s>,
}

impl<'a> SpecifierCollector<'a, '_> {
    fn add_specifier(&mut self, specifier: String, is_import: bool) {
        self.add(specifier, is_import, self.try_depth > 0, false);
    }

    /// The installed package root of this module when it lives under `node_modules`.
    fn package_fallback_root(&self) -> Option<PathBuf> {
        if !thinpack_resolve::is_under_node_modules(self.path) {
            return None;
        }
        let components: Vec<_> = self.path.components().collect();
        let node_modules = components
            .iter()
            .rposition(|component| component.as_os_str() == "node_modules")?;
        let start = node_modules + 1;
        let first = components.get(start)?.as_os_str().to_string_lossy();
        let width = if first.starts_with('@') { 2 } else { 1 };
        let end = start + width;
        if components.len() <= end {
            return None;
        }
        let root: PathBuf = components[..end].iter().collect();
        (self.resolver.is_dir(&root) && self.resolver.is_file(&root.join("package.json")))
            .then_some(root)
    }

    fn record_package_fallback(&mut self) -> Option<PathBuf> {
        let root = self.package_fallback_root()?;
        // Fallback files are included for completeness, not because this
        // package definitely loads them. Treat their dependency graph as
        // optional so a dead file in a third-party package cannot fail packing.
        record_static_dir(
            &mut self.guarded_dirs,
            root.clone(),
            StaticDir::runtime_package(),
        );
        Some(root)
    }

    /// Warn about a computed load the analyzer cannot follow. Inside an installed
    /// dependency package, include that package's shipped runtime files so default
    /// packing stays complete without `--include`.
    fn warn_unanalyzed_load(
        &mut self,
        summary: &str,
        hint: &str,
        strict: bool,
        package_local: bool,
    ) {
        let fallback = package_local
            .then(|| self.record_package_fallback())
            .flatten();
        let message = fallback.map_or_else(
            || format!("{summary}; {hint}"),
            |root| {
                format!(
                    "{summary}; including the runtime files of package {} automatically",
                    root.display()
                )
            },
        );
        self.warnings.push(Warning { message, strict });
    }

    fn add(&mut self, specifier: String, is_import: bool, optional: bool, resolve_only: bool) {
        if matches!(specifier.as_str(), "worker_threads" | "node:worker_threads") {
            self.worker_threads = true;
        }
        let conditional = self.conditional_depth > 0;
        let deferred = self.function_depth > 0 || self.catch_depth > 0;
        self.specifiers
            .entry((specifier, is_import))
            .and_modify(|existing| {
                // A load in any reference makes the file a module; an unguarded
                // reference makes the edge required.
                existing.optional &= optional;
                existing.resolve_only &= resolve_only;
                existing.conditional &= conditional;
                existing.deferred &= deferred;
            })
            .or_insert(Usage {
                optional,
                resolve_only,
                conditional,
                deferred,
            });
    }

    fn add_builtins(&mut self, builtins: &[&str]) {
        for builtin in builtins {
            self.add_specifier((*builtin).to_owned(), false);
        }
    }

    /// A static reference to a global selects the capability that owns it, so the
    /// whole shared closure follows the reference instead of a local call name.
    fn add_global(&mut self, name: &str) {
        if let Some(module) = thinpack_caps::module_for_global(name) {
            self.add_builtins(module.builtins);
        }
    }

    fn add_global_reference(&mut self, identifier: &IdentifierReference<'_>) {
        if identifier.is_global_reference(self.semantic.scoping()) {
            self.add_global(identifier.name.as_str());
        }
    }

    fn is_require_binding(&self, identifier: &IdentifierReference<'_>) -> bool {
        require::is_require_binding(identifier, self.semantic.scoping(), &self.require_bindings)
    }

    fn imported_require_builtin(&mut self, call: &CallExpression<'_>) {
        let Some(argument) = call.arguments.first().and_then(literal_module_argument) else {
            return;
        };
        let Some(builtin) = argument.value.as_str() else {
            return;
        };
        if thinpack_caps::module_for_builtin(builtin).is_none() {
            return;
        }
        let Some(identifier) = call.callee.without_parentheses().get_identifier_reference() else {
            return;
        };
        let Some(symbol) = require::referenced_symbol(identifier, self.semantic.scoping()) else {
            return;
        };
        let Some(&(specifier, name)) = self
            .named_imports
            .get_or_insert_with(|| require::named_imports(self.program))
            .get(&symbol)
        else {
            return;
        };
        let Some(producer) = constants::dependency_file(specifier, self.path, self.resolver) else {
            return;
        };
        if self
            .modules
            .exports_require_wrapper(&producer, name, self.fs, self.resolver)
        {
            self.add_specifier(builtin.to_owned(), false);
        }
    }

    fn literal_require_call(&mut self, call: &CallExpression<'_>) {
        let Some(literal) = call.arguments.first().and_then(literal_module_argument) else {
            return;
        };
        match call.callee.without_parentheses() {
            Expression::Identifier(identifier) if self.is_require_binding(identifier) => {
                self.add_specifier(js_string(literal.value), false);
            }
            Expression::StaticMemberExpression(member)
                if member.property.name == "getBuiltinModule"
                    && matches!(&member.object, Expression::Identifier(object) if object.name == "process") =>
            {
                self.add(js_string(literal.value), false, true, false);
            }
            _ => {}
        }
    }

    /// Whether this module's `import.meta.url` provably stays its own URL. The
    /// proof scans the module once and is cached for the remaining calls.
    fn importer_url_is_stable(&self) -> bool {
        self.importer_url_stable.get().unwrap_or_else(|| {
            let stable = require::importer_url_is_stable(self.semantic);
            self.importer_url_stable.set(Some(stable));
            stable
        })
    }

    /// A call through a stable `Function`-built import factory names its target the
    /// same way `import(...)` does.
    fn late_import_call(&mut self, call: &CallExpression<'_>) {
        let Expression::Identifier(identifier) = call.callee.without_parentheses() else {
            return;
        };
        let Some(symbol) = require::referenced_symbol(identifier, self.semantic.scoping()) else {
            return;
        };
        let Some(argument_index) = self
            .late_import_bindings
            .get(&symbol)
            .map(|late_import| late_import.argument)
        else {
            return;
        };
        let complete = call
            .arguments
            .get(argument_index)
            .and_then(Argument::as_expression)
            .is_some_and(|argument| {
                require::specifiers(argument, self.semantic, |specifier| {
                    self.add(specifier, true, self.try_depth > 0, false);
                })
            });
        if !complete {
            if let Some(argument) = call
                .arguments
                .get(argument_index)
                .and_then(Argument::as_expression)
            {
                self.record_bin_selection(argument);
            }
            self.warn_unanalyzed_load(
                &format!(
                    "{}: a `Function`-built import with a non-literal argument cannot be analyzed",
                    self.path.display()
                ),
                "add computed local files with `--include <path>` (relative to the project root)",
                true,
                true,
            );
        }
    }

    fn require_call(&mut self, call: &CallExpression<'_>) {
        // (receiver or callee, member suffix, resolves as import, never throws in
        // Node, only locates the target)
        use require::ModuleLoadCallee;

        let Some(target) = require::module_load_callee(&call.callee, self.semantic, |identifier| {
            self.is_require_binding(identifier)
        }) else {
            return;
        };
        let (target, member, is_import, optional, resolve_only, package_local) = match target {
            ModuleLoadCallee::Require(name) => (name, "", false, false, false, true),
            ModuleLoadCallee::RequireResolve(name) => (name, ".resolve", false, false, true, true),
            ModuleLoadCallee::ImportMetaResolve => {
                ("import.meta", ".resolve", true, false, true, true)
            }
            ModuleLoadCallee::ModuleRequire => ("module", ".require", false, false, false, true),
            ModuleLoadCallee::GetBuiltinModule => {
                ("process", ".getBuiltinModule", false, true, false, false)
            }
            ModuleLoadCallee::CreateRequire => {
                if !self.importer_url_is_stable() {
                    self.warn_unanalyzed_load(
                        &format!(
                            "{}: `createRequire(import.meta.url)(...)` may use a changed URL because this module also uses `import.meta`",
                            self.path.display()
                        ),
                        "add computed local files with `--include <path>` (relative to the project root)",
                        true,
                        true,
                    );
                    return;
                }
                (
                    "createRequire(import.meta.url)",
                    "",
                    false,
                    false,
                    false,
                    true,
                )
            }
        };

        let Some(argument) = call.arguments.first() else {
            return;
        };
        let expression = argument.as_expression();
        let optional = optional || self.try_depth > 0;
        let mut resolved = Vec::new();
        let mut complete = expression.is_some_and(|argument| {
            if resolve_only
                && let Some(specifier) = require::static_string(argument, self.semantic)
                && specifier.ends_with("/package.json")
            {
                resolved.push(specifier.clone());
                self.add(specifier, is_import, optional, true);
                return true;
            }
            require::specifiers(argument, self.semantic, |specifier| {
                if resolve_only {
                    resolved.push(specifier.clone());
                }
                self.add(specifier, is_import, optional, resolve_only);
            }) || self.add_constant_module_path(argument, is_import, optional, resolve_only)
        });
        if !complete && let Some(argument) = expression {
            complete = self.add_constant_specifiers(
                argument,
                is_import,
                optional,
                resolve_only,
                &mut resolved,
            );
        }
        if complete && resolve_only {
            self.record_manifest_binding(call, &resolved);
        }
        let static_module_dir = !optional
            && !resolve_only
            && expression
                .is_some_and(|argument| self.add_static_module_dir(argument, Reach::Required));
        let parameter_specifier = !complete
            && self.add_parameter_specifiers(expression, is_import, optional, resolve_only);
        if !complete && !static_module_dir && !parameter_specifier {
            if let Some(argument) = expression.filter(|_| !resolve_only) {
                self.record_bin_selection(argument);
            }
            self.warn_unanalyzed_load(
                &format!(
                    "{}: `{target}{member}(...)` with a non-literal argument cannot be analyzed",
                    self.path.display()
                ),
                "Add required built-ins with `--with <module>`, and computed local files with `--include <path>` (relative to the project root)",
                true,
                package_local
                    && expression.is_some_and(|argument| {
                        require::is_package_local_target(argument, self.semantic)
                    }),
            );
        }
    }

    fn record_manifest_binding(&mut self, call: &CallExpression<'_>, specifiers: &[String]) {
        if specifiers.is_empty() {
            return;
        }
        let AstKind::VariableDeclarator(declaration) =
            self.semantic.nodes().parent_kind(call.node_id.get())
        else {
            return;
        };
        let Some(symbol) = declaration
            .id
            .get_binding_identifier()
            .and_then(|identifier| identifier.symbol_id.get())
        else {
            return;
        };
        self.manifest_bindings
            .entry(symbol)
            .or_default()
            .extend(specifiers.iter().cloned());
    }

    fn record_bin_selection(&mut self, expression: &Expression<'_>) {
        let selected = require::selected_bins(expression, self.semantic, &self.manifest_bindings);
        for (manifest, bin) in selected {
            self.bin_selections.entry(manifest).or_default().insert(bin);
        }
    }

    /// `new Function(...)`/`Function(...)` hides imports from the analyzer. Warn only
    /// when a literal body actually mentions `require`/`import`, so ordinary dynamic
    /// expressions stay quiet. A body that is only `return import(<parameter>)` is a
    /// late-import factory instead; its stable binding and direct calls are analyzed
    /// separately, and any other form keeps a strict warning.
    fn dynamic_function(
        &mut self,
        span: Span,
        callee: &Expression<'_>,
        arguments: &[Argument<'_>],
    ) {
        if require::late_import(callee, arguments, self.semantic).is_some() {
            if !self.late_import_factories.contains(&span) {
                self.warn_unanalyzed_load(
                    &format!(
                        "{}: a `Function`-built import is not confined to direct calls in this module",
                        self.path.display()
                    ),
                    "add the files it loads with `--include <path>` (relative to the project root)",
                    true,
                    true,
                );
            }
            return;
        }
        if global_name(callee).is_none_or(|name| name != "Function") {
            return;
        }
        let body = arguments
            .iter()
            .filter_map(Argument::as_expression)
            .filter_map(|expression| match expression {
                Expression::StringLiteral(literal) => Some(js_string(literal.value)),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !body.contains("require(") && !body.contains("import(") {
            return;
        }
        self.warn_unanalyzed_load(
            &format!(
                "{}: code built with `Function` is not analyzed",
                self.path.display()
            ),
            "add the files it loads with `--include <path>` (relative to the project root)",
            false,
            true,
        );
    }
    /// Record a package-relative asset read through `fs.readFileSync`, `readFile`,
    /// `fs.promises.readFile`, or `createReadStream` when the path is built from
    /// `__dirname`. This is the `errorhandler` case: a runtime asset that no import
    /// reaches. A direct read keeps its receiver-independent behavior; the promise
    /// API and same-file function inference need a proven `fs` binding.
    fn static_asset(&mut self, call: &CallExpression<'_>) {
        let fs_call = self.is_fs_call(
            call,
            &["readFile", "readFileSync", "createReadStream"],
            &["readFile"],
        );
        if !fs_call && !is_direct_asset_read(call) {
            return;
        }
        if let Some(path) = self.static_path_argument(call) {
            self.record_asset(path);
            return;
        }
        if self.record_constant_paths(call, |collector, path| {
            if collector.resolver.is_file(&path) {
                collector.data_files.insert(path);
                true
            } else {
                false
            }
        }) {
            return;
        }
        if !fs_call {
            return;
        }
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return;
        };
        for path in self.function_asset_paths(call.node_id.get(), argument) {
            self.record_asset(path);
        }
    }

    fn record_constant_paths(
        &mut self,
        call: &CallExpression<'_>,
        mut record: impl FnMut(&mut Self, PathBuf) -> bool,
    ) -> bool {
        let Some(argument) = call.arguments.first().and_then(Argument::as_expression) else {
            return false;
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let properties = static_path::unresolved_member_properties(argument, base, self.semantic);
        let mut found = false;
        for property in properties {
            for value in self.constant_values(&property) {
                if let Some(path) = static_path::evaluate_with_member(
                    argument,
                    base,
                    self.semantic,
                    &property,
                    &value,
                    static_path::PathContext {
                        resolver: Some(self.resolver),
                        fs: Some(self.fs),
                        module: Some(self.path),
                    },
                ) {
                    found |= record(self, path);
                }
            }
        }
        found
    }

    fn constants(&mut self) -> &constants::Constants {
        self.constants
            .get_or_insert_with(|| constants::Constants::collect(self.program, self.semantic))
    }

    fn local_constant_values(&mut self, property: &str) -> Vec<String> {
        self.constants()
            .local
            .get(property)
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }

    /// Local values take precedence over literals in direct dependencies.
    fn constant_values(&mut self, property: &str) -> Vec<String> {
        let local = self.local_constant_values(property);
        if !local.is_empty() {
            return local;
        }
        let path = self.path;
        let resolver = self.resolver;
        if self.constant_dependencies.is_none() {
            self.constant_dependencies = Some(
                self.constants()
                    .specifiers
                    .iter()
                    .filter_map(|specifier| constants::dependency_file(specifier, path, resolver))
                    .collect(),
            );
        }
        let mut values = BTreeSet::new();
        for dependency in self.constant_dependencies.iter().flatten() {
            let module = self
                .modules
                .constants(dependency, self.fs, self.resolver, self.allocator);
            if let Some(found) = module.get(property) {
                values.extend(found.iter().cloned());
            }
        }
        values.into_iter().collect()
    }

    /// The paths a read reaches through a stable same-file function. Each direct
    /// call supplies the literal arguments for one evaluation, so alternatives
    /// stay distinct instead of becoming a guessed union.
    fn function_asset_paths(&self, node_id: NodeId, argument: &'a Expression<'a>) -> Vec<PathBuf> {
        let Some((symbol, parameters, scope)) = self.enclosing_function(node_id) else {
            return Vec::new();
        };
        let Some(calls) = require::literal_calls(symbol, parameters, scope, self.semantic) else {
            return Vec::new();
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        calls
            .into_iter()
            .filter_map(|bindings| {
                static_path::evaluate_with_bindings(
                    argument,
                    base,
                    self.semantic,
                    &bindings,
                    self.importer_url_is_stable(),
                    static_path::PathContext {
                        resolver: Some(self.resolver),
                        fs: Some(self.fs),
                        module: Some(self.path),
                    },
                )
            })
            .collect()
    }

    /// The nearest function and its stable binding, if that function is declared
    /// in this module and cannot rewrite its parameters through `arguments`. An
    /// anonymous callback has no binding to enumerate.
    fn enclosing_function(
        &self,
        node_id: NodeId,
    ) -> Option<(SymbolId, &'a FormalParameters<'a>, Option<ScopeId>)> {
        let nodes = self.semantic.nodes();
        for ancestor in nodes.ancestors(node_id) {
            match ancestor.kind() {
                AstKind::Function(function) => {
                    if require::uses_arguments(ancestor.id(), self.semantic) {
                        return None;
                    }
                    let symbol = match nodes.parent_kind(ancestor.id()) {
                        AstKind::VariableDeclarator(declaration)
                            if declaration
                                .init
                                .as_ref()
                                .is_some_and(|init| init.span() == function.span) =>
                        {
                            declaration.id.get_binding_identifier()?.symbol_id.get()?
                        }
                        _ => function.id.as_ref()?.symbol_id.get()?,
                    };
                    return Some((symbol, &function.params, function.scope_id.get()));
                }
                AstKind::ArrowFunctionExpression(function) => {
                    let AstKind::VariableDeclarator(declaration) = nodes.parent_kind(ancestor.id())
                    else {
                        return None;
                    };
                    if declaration
                        .init
                        .as_ref()
                        .is_none_or(|init| init.span() != function.span)
                    {
                        return None;
                    }
                    let symbol = declaration.id.get_binding_identifier()?.symbol_id.get()?;
                    return Some((symbol, &function.params, function.scope_id.get()));
                }
                _ => {}
            }
        }
        None
    }

    fn record_asset(&mut self, path: PathBuf) {
        if self.resolver.is_file(&path) {
            self.data_files.insert(path);
        } else {
            self.warnings.push(Warning {
                message: format!(
                    "{}: static asset {} is missing; add it with --include or --asset",
                    self.path.display(),
                    path.display()
                ),
                strict: false,
            });
        }
    }

    /// Record a require of one constant path expression rooted away from `cwd`,
    /// such as npm's `require(path.resolve(__dirname, 'cli/entry.js'))`. A path
    /// that depends on `cwd` is left to the dynamic warning.
    fn add_constant_module_path(
        &mut self,
        expression: &Expression<'_>,
        is_import: bool,
        optional: bool,
        resolve_only: bool,
    ) -> bool {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let target = module_target(expression);
        let Some(path) = static_path::evaluate_rooted(
            target,
            base,
            self.semantic,
            static_path::PathContext {
                resolver: Some(self.resolver),
                fs: Some(self.fs),
                module: Some(self.path),
            },
        ) else {
            return false;
        };
        let specifier = path_specifier(&path);
        // A path that reads a constant carries a name-matched guess. Only a
        // resolvable target may become required; a stale value must not fail a
        // pack that used to succeed with a warning.
        if !static_path::unresolved_member_properties(target, base, self.semantic).is_empty()
            && !constants::resolves(&specifier, self.path, self.resolver)
        {
            return false;
        }
        self.add(specifier, is_import, optional, resolve_only);
        true
    }

    /// Add a module target whose specifier reads a constant from a plain object
    /// literal. Only values that resolve are added: a property can hold a
    /// description next to the module name, and that value is not a target.
    fn add_constant_specifiers(
        &mut self,
        argument: &Expression<'_>,
        is_import: bool,
        optional: bool,
        resolve_only: bool,
        resolved: &mut Vec<String>,
    ) -> bool {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let properties = static_path::unresolved_member_properties(argument, base, self.semantic);
        let semantic = self.semantic;
        let path = self.path;
        let mut added = false;
        for property in properties {
            // A module target must come from a stable binding in this module; a
            // dependency could mutate its exported object after the literal.
            for value in self.local_constant_values(&property) {
                require::specifiers_with_member(
                    argument,
                    semantic,
                    &property,
                    &value,
                    |specifier| {
                        if thinpack_caps::module_for_builtin(&specifier).is_some()
                            || constants::resolves(&specifier, path, self.resolver)
                        {
                            if resolve_only {
                                resolved.push(specifier.clone());
                            }
                            self.add(specifier, is_import, optional, resolve_only);
                            added = true;
                        }
                    },
                );
                // A bare member value is a module name, not a path below this
                // module. Only a computed path, or an absolute value, names a
                // file here.
                let bare_member = matches!(
                    argument.without_parentheses(),
                    Expression::StaticMemberExpression(_)
                );
                if (!bare_member || Path::new(&value).is_absolute())
                    && let Some(candidate) = static_path::evaluate_with_member(
                        argument,
                        base,
                        semantic,
                        &property,
                        &value,
                        static_path::PathContext {
                            resolver: Some(self.resolver),
                            fs: Some(self.fs),
                            module: Some(self.path),
                        },
                    )
                {
                    let specifier = path_specifier(&candidate);
                    // A constant is a name-matched guess; only a resolvable
                    // target may become required, or a stale value would fail
                    // a pack that used to succeed with a warning.
                    if constants::resolves(&specifier, path, self.resolver) {
                        if resolve_only {
                            resolved.push(specifier.clone());
                        }
                        self.add(specifier, is_import, optional, resolve_only);
                        added = true;
                    }
                }
            }
        }
        added
    }

    /// Add the module candidates a parameter carries from direct calls of its
    /// same-file function or method. Returns whether any candidate was added.
    fn add_parameter_specifiers(
        &mut self,
        expression: Option<&Expression<'_>>,
        is_import: bool,
        optional: bool,
        resolve_only: bool,
    ) -> bool {
        let Some(Expression::Identifier(identifier)) =
            expression.map(Expression::without_parentheses)
        else {
            return false;
        };
        let Some(symbol) = require::referenced_symbol(identifier, self.semantic.scoping()) else {
            return false;
        };
        let Some(parameter) = self.parameter_specifiers.get(&symbol).cloned() else {
            return false;
        };
        let mut complete = !parameter.arguments.is_empty();
        for argument in parameter.arguments {
            if !require::specifiers(argument, self.semantic, |specifier| {
                self.add(specifier, is_import, optional, resolve_only);
            }) {
                complete = false;
                self.add_constant_module_path(argument, is_import, optional, resolve_only);
            }
        }
        complete && parameter.confined
    }

    /// Record a computed path stored in a static object property. pnpm builds
    /// `workerScriptPath: path.join(__dirname, "worker.js")` and its worker pool
    /// later passes the field to `Worker`; the property is the only static edge.
    fn worker_property(&mut self, property: &ObjectProperty<'_>) {
        if property.key.is_computed() || require::property_key(&property.key).is_none() {
            return;
        }
        let value = property.value.without_parentheses();
        if matches!(
            value,
            Expression::CallExpression(_) | Expression::BinaryExpression(_)
        ) {
            self.record_worker_path(value, property.node_id.get());
        }
    }

    /// Record a static path passed to a `Worker`-named constructor. The callee
    /// may be a namespace member built by a lazy require, as in jest-worker.
    fn worker_static_argument(&mut self, call: &NewExpression<'_>) {
        if worker::constructor(call.callee.without_parentheses(), self.semantic)
            && let Some(argument) = call.arguments.first().and_then(Argument::as_expression)
        {
            self.record_worker_path(argument, call.node_id.get());
        }
    }

    fn record_worker_path(&mut self, expression: &Expression<'_>, node: NodeId) {
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let path = static_path::evaluate_rooted(
            expression,
            base,
            self.semantic,
            static_path::PathContext {
                resolver: Some(self.resolver),
                fs: Some(self.fs),
                module: Some(self.path),
            },
        )
        .or_else(|| {
            let returned = worker::method_return(expression, self.semantic)?;
            static_path::evaluate_module_url(
                returned,
                self.path,
                self.semantic,
                self.importer_url_is_stable(),
            )
        });
        let Some(path) = path else {
            return;
        };
        if thinpack_resolve::is_javascript(&path) && self.resolver.is_file(&path) {
            let optional = self.worker_is_guarded(node);
            self.worker_candidates
                .entry(path)
                .and_modify(|current| *current &= optional)
                .or_insert(optional);
        }
    }

    /// Add the worker candidates after the module's builtin references are known.
    fn record_worker_modules(&mut self) {
        if !self.worker_threads {
            return;
        }
        for node in self.semantic.nodes().iter() {
            match node.kind() {
                AstKind::ObjectProperty(property) => self.worker_property(property),
                AstKind::NewExpression(call) => {
                    self.worker_entry(call);
                    self.worker_static_argument(call);
                }
                _ => {}
            }
        }
        for (path, optional) in std::mem::take(&mut self.worker_candidates) {
            self.add(path_specifier(&path), false, optional, false);
        }
    }

    fn worker_is_guarded(&self, node: NodeId) -> bool {
        let nodes = self.semantic.nodes();
        let span = nodes.kind(node).span();
        nodes.ancestors(node).any(|ancestor| {
            matches!(ancestor.kind(), AstKind::TryStatement(statement)
                if statement.block.span.contains_inclusive(span))
        })
    }

    /// Record the module a `new Worker(new URL(...))` call starts as a module
    /// edge, so the worker and everything it imports join the payload. The proof
    /// is the immutable `worker_threads.Worker` and `node:url` imports, the
    /// relative literal, and this module's own unchanged URL; a worker path the
    /// program computes stays a runtime value and still needs `--include`.
    fn worker_entry(&mut self, call: &NewExpression<'_>) {
        let Some(path) = worker::entry(call, self.semantic, self.path) else {
            return;
        };
        if !self.importer_url_is_stable() {
            return;
        }
        self.add(
            path_specifier(&path),
            true,
            self.worker_is_guarded(call.node_id.get()),
            false,
        );
    }

    /// Record the directory named by a computed module load when the loaded
    /// binding has a `path.join`/`path.resolve` assignment with a literal
    /// `__dirname` prefix and one final computed segment. The filter keeps only
    /// files with the literal suffix that segment appends, or JavaScript modules
    /// when it has none.
    fn add_static_module_dir(&mut self, expression: &Expression<'_>, reach: Reach) -> bool {
        let expression = module_target(expression);
        let values: Vec<&Expression<'_>> = match expression.without_parentheses() {
            Expression::Identifier(identifier) => {
                let Some(symbol) = require::referenced_symbol(identifier, self.semantic.scoping())
                else {
                    return false;
                };
                require::assigned_values(symbol, self.semantic)
            }
            _ => vec![expression],
        };
        let base = self.path.parent().unwrap_or_else(|| Path::new("/"));
        let mut found = false;
        for value in values {
            let Some((directory, extension)) =
                static_path::module_directory(value, base, self.semantic)
            else {
                continue;
            };
            if reach == Reach::Optional
                && (extension.is_none()
                    || !matches!(value.without_parentheses(), Expression::CallExpression(_)))
            {
                continue;
            }
            if !self.resolver.is_dir(&directory) {
                continue;
            }
            let filter = extension.map_or_else(StaticDir::modules, |extension| {
                StaticDir::extensions([extension])
            });
            let dirs = match reach {
                Reach::Required => &mut self.static_dirs,
                Reach::Optional => &mut self.guarded_dirs,
            };
            record_static_dir(dirs, directory, filter);
            found = true;
        }
        found
    }

    /// Record a package-relative directory enumerated through `fs.readdir`,
    /// `fs.readdirSync`, or the promise API's `fs.promises.readdir`. The names
    /// they return are not known statically, but the directory is, so it can be
    /// packed like `--include <directory>`. Only a call on the `fs` module counts:
    /// another object's `readdir` does not enumerate files the payload carries.
    fn static_directory(&mut self, call: &CallExpression<'_>) {
        if !self.is_fs_call(call, &["readdir", "readdirSync"], &["readdir"]) {
            return;
        }
        let Some(path) = self.static_path_argument(call) else {
            self.record_constant_paths(call, Self::record_directory);
            return;
        };
        self.record_directory(path);
    }

    fn record_directory(&mut self, path: PathBuf) -> bool {
        if !self.resolver.is_dir(&path) {
            return false;
        }
        let filter = if thinpack_resolve::is_under_node_modules(&path)
            && self.resolver.is_file(&path.join("package.json"))
        {
            StaticDir::package()
        } else {
            StaticDir::enumerated()
        };
        record_static_dir(&mut self.static_dirs, path, filter);
        true
    }

    /// A dependency package root obtained through
    /// `path.dirname(require.resolve("<package>"))` is a directory the program can
    /// enumerate for runtime assets (Node-RED scans its nodes package this way).
    /// Record that package root as data when the program stores it on an object
    /// property or binding; specific files and assembled paths still use the
    /// ordinary static-asset rules.
    fn record_package_root(&mut self, expression: &Expression<'a>) {
        let Some(root) = self.package_root_directory(expression) else {
            return;
        };
        self.record_directory(root);
    }

    fn package_root_directory(&self, expression: &Expression<'a>) -> Option<PathBuf> {
        let Expression::CallExpression(call) = expression.without_parentheses() else {
            return None;
        };
        let callee = match call.callee.without_parentheses() {
            Expression::Identifier(identifier) => identifier.name.as_str(),
            Expression::StaticMemberExpression(member) => member.property.name.as_str(),
            _ => return None,
        };
        if callee != "dirname" {
            return None;
        }
        let argument = call
            .arguments
            .first()?
            .as_expression()?
            .without_parentheses();
        let Expression::CallExpression(resolve) = argument else {
            return None;
        };
        let Expression::StaticMemberExpression(member) = resolve.callee.without_parentheses()
        else {
            return None;
        };
        if member.property.name != "resolve"
            || !require::is_runtime_require(&member.object, self.semantic)
        {
            return None;
        }
        let Expression::StringLiteral(specifier) = resolve
            .arguments
            .first()?
            .as_expression()?
            .without_parentheses()
        else {
            return None;
        };
        let specifier = specifier.value.as_str()?;
        if specifier.starts_with('.')
            || specifier.starts_with('/')
            || specifier.ends_with("/package.json")
        {
            return None;
        }
        let resolved = self.resolver.resolve_path(specifier, self.path).ok()?;
        let root = resolved.parent()?.to_path_buf();
        (thinpack_resolve::is_under_node_modules(&root)
            && self.resolver.is_dir(&root)
            && self.resolver.is_file(&root.join("package.json")))
        .then_some(root)
    }

    /// Whether `call` invokes a requested operation through a proven `fs`
    /// binding, including named imports and aliases.
    fn is_fs_call(&self, call: &CallExpression<'_>, direct: &[&str], promises: &[&str]) -> bool {
        let Some(member) = call.callee.as_member_expression() else {
            return direct.iter().any(|name| {
                require::named_import(&call.callee, self.semantic, name, &["fs", "node:fs"])
            }) || promises.iter().any(|name| {
                require::named_import(
                    &call.callee,
                    self.semantic,
                    name,
                    &["fs/promises", "node:fs/promises"],
                )
            });
        };
        let Some(property) = member
            .static_property_name()
            .and_then(oxc_str::JSStr::as_str)
        else {
            return false;
        };
        let receiver = match member.object() {
            Expression::Identifier(receiver) if direct.contains(&property) => receiver,
            Expression::StaticMemberExpression(promise_namespace)
                if promise_namespace.property.name == "promises"
                    && promises.contains(&property) =>
            {
                let Expression::Identifier(receiver) = &promise_namespace.object else {
                    return false;
                };
                receiver
            }
            _ => return false,
        };
        self.is_fs_binding(receiver)
    }

    /// Whether `identifier` names the `fs` module, bound once to `require('fs')`
    /// or `require('node:fs')`.
    fn is_fs_binding(&self, identifier: &IdentifierReference<'_>) -> bool {
        let Some(symbol) = require::referenced_symbol(identifier, self.semantic.scoping()) else {
            return false;
        };
        let Some(Expression::CallExpression(call)) = require::initializer(symbol, self.semantic)
        else {
            return false;
        };
        let Some(callee) = call.callee.without_parentheses().get_identifier_reference() else {
            return false;
        };
        self.is_require_binding(callee)
            && matches!(
                call.arguments.first().and_then(Argument::as_expression),
                Some(Expression::StringLiteral(literal))
                    if matches!(literal.value.as_str(), Some("fs" | "node:fs"))
            )
    }

    fn static_path_argument(&self, call: &CallExpression<'_>) -> Option<PathBuf> {
        let expression = call.arguments.first().and_then(Argument::as_expression)?;
        static_path::evaluate(
            expression,
            self.path.parent().unwrap_or_else(|| Path::new("/")),
            self.semantic,
            self.importer_url_is_stable(),
            static_path::PathContext {
                resolver: Some(self.resolver),
                fs: Some(self.fs),
                module: Some(self.path),
            },
        )
    }
}

/// Declaration files named by a literal beside the importer are payload data.
fn sibling_declaration(
    importer: &Path,
    resolver: &Resolver<'_>,
    literal: &StringLiteral<'_>,
) -> Option<PathBuf> {
    let name = Path::new(literal.value.as_str()?);
    if !thinpack_resolve::is_declaration(name) || name.file_name()? != name.as_os_str() {
        return None;
    }
    let path = importer
        .parent()
        .unwrap_or_else(|| Path::new("/"))
        .join(name);
    resolver.is_file(&path).then_some(path)
}

impl<'a> VisitJs<'a> for SpecifierCollector<'a, '_> {
    fn visit_import_declaration(&mut self, declaration: &ImportDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        walk_js::walk_import_declaration(self, declaration);
    }

    fn visit_export_from_declaration(&mut self, declaration: &ExportFromDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        walk_js::walk_export_from_declaration(self, declaration);
    }

    fn visit_export_all_declaration(&mut self, declaration: &ExportAllDeclaration<'a>) {
        self.add_specifier(js_string(declaration.source.value), true);
        walk_js::walk_export_all_declaration(self, declaration);
    }

    fn visit_import_expression(&mut self, expression: &ImportExpression<'a>) {
        if let Expression::StringLiteral(literal) = &expression.source {
            self.add_specifier(js_string(literal.value), true);
        } else {
            self.record_bin_selection(&expression.source);
            let parameter = self.add_parameter_specifiers(
                Some(&expression.source),
                true,
                self.try_depth > 0,
                false,
            ) || self.add_constant_specifiers(
                &expression.source,
                true,
                self.try_depth > 0,
                false,
                &mut Vec::new(),
            );
            let reach = if self.try_depth > 0 {
                Reach::Optional
            } else {
                Reach::Required
            };
            if !parameter && !self.add_static_module_dir(&expression.source, reach) {
                self.warn_unanalyzed_load(
                    &format!(
                        "{}: `import(...)` with a non-literal argument cannot be analyzed",
                        self.path.display()
                    ),
                    "add computed local files with `--include <path>` (relative to the project root)",
                    true,
                    require::is_package_local_target(&expression.source, self.semantic),
                );
            }
        }
        walk_js::walk_import_expression(self, expression);
    }

    fn visit_call_expression(&mut self, call: &CallExpression<'a>) {
        if self.asset_calls {
            self.static_asset(call);
            self.static_directory(call);
        }
        self.imported_require_builtin(call);
        match self.module_loads {
            ModuleLoads::None => {}
            ModuleLoads::Literal => self.literal_require_call(call),
            ModuleLoads::Full => {
                self.dynamic_function(call.span, &call.callee, &call.arguments);
                self.late_import_call(call);
                self.require_call(call);
            }
        }
        walk_js::walk_call_expression(self, call);
    }

    fn visit_identifier_reference(&mut self, identifier: &IdentifierReference<'a>) {
        self.add_global_reference(identifier);
        walk_js::walk_identifier_reference(self, identifier);
    }

    fn visit_string_literal(&mut self, literal: &StringLiteral<'a>) {
        self.data_files
            .extend(sibling_declaration(self.path, self.resolver, literal));
        walk_js::walk_string_literal(self, literal);
    }

    fn visit_static_member_expression(&mut self, member: &StaticMemberExpression<'a>) {
        if let Expression::Identifier(object) = &member.object
            && object.name == "globalThis"
            && object.is_global_reference(self.semantic.scoping())
        {
            self.add_global(member.property.name.as_str());
        }
        walk_js::walk_static_member_expression(self, member);
    }

    fn visit_assignment_expression(&mut self, assignment: &AssignmentExpression<'a>) {
        self.record_package_root(&assignment.right);
        walk_js::walk_assignment_expression(self, assignment);
    }

    fn visit_variable_declarator(&mut self, declarator: &VariableDeclarator<'a>) {
        if let Some(Expression::Identifier(init)) = declarator.init.as_ref()
            && init.name == "globalThis"
            && init.is_global_reference(self.semantic.scoping())
            && let BindingPattern::ObjectPattern(pattern) = &declarator.id
        {
            for property in &pattern.properties {
                if let PropertyKey::StaticIdentifier(key) = &property.key {
                    self.add_global(key.name.as_str());
                }
            }
        }
        walk_js::walk_variable_declarator(self, declarator);
    }

    fn visit_function_body(&mut self, body: &oxc_ast::ast::FunctionBody<'a>) {
        self.function_depth += 1;
        walk_js::walk_function_body(self, body);
        self.function_depth -= 1;
    }

    fn visit_catch_clause(&mut self, clause: &oxc_ast::ast::CatchClause<'a>) {
        self.catch_depth += 1;
        walk_js::walk_catch_clause(self, clause);
        self.catch_depth -= 1;
    }

    fn visit_try_statement(&mut self, statement: &TryStatement<'a>) {
        // Only the `try` block is guarded: a throw from the handler or the finalizer
        // is not caught by this statement.
        self.try_depth += 1;
        self.visit_block_statement(&statement.block);
        self.try_depth -= 1;
        if let Some(handler) = &statement.handler {
            self.visit_catch_clause(handler);
        }
        if let Some(finalizer) = &statement.finalizer {
            self.visit_block_statement(finalizer);
        }
    }

    fn visit_if_statement(&mut self, statement: &IfStatement<'a>) {
        // The test always runs; only the selected branch is conditional.
        self.visit_expression(&statement.test);
        self.conditional_depth += 1;
        self.visit_statement(&statement.consequent);
        if let Some(alternate) = &statement.alternate {
            self.visit_statement(alternate);
        }
        self.conditional_depth -= 1;
    }

    fn visit_conditional_expression(&mut self, expression: &ConditionalExpression<'a>) {
        self.visit_expression(&expression.test);
        self.conditional_depth += 1;
        self.visit_expression(&expression.consequent);
        self.visit_expression(&expression.alternate);
        self.conditional_depth -= 1;
    }

    fn visit_logical_expression(&mut self, expression: &LogicalExpression<'a>) {
        self.visit_expression(&expression.left);
        self.conditional_depth += 1;
        self.visit_expression(&expression.right);
        self.conditional_depth -= 1;
    }

    fn visit_new_expression(&mut self, expression: &NewExpression<'a>) {
        if matches!(self.module_loads, ModuleLoads::Full) {
            self.dynamic_function(expression.span, &expression.callee, &expression.arguments);
        }
        walk_js::walk_new_expression(self, expression);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fmt::Write as _;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use super::*;

    struct MemoryFs {
        files: BTreeMap<PathBuf, String>,
        directories: BTreeSet<PathBuf>,
        reads: Mutex<BTreeMap<PathBuf, usize>>,
        format_checks: Mutex<BTreeMap<PathBuf, usize>>,
    }

    impl MemoryFs {
        fn new(files: &[(&str, &str)]) -> Self {
            let mut fs = Self {
                files: BTreeMap::new(),
                directories: BTreeSet::new(),
                reads: Mutex::default(),
                format_checks: Mutex::default(),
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
            let contents = self
                .files
                .get(path)
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
            *self
                .reads
                .lock()
                .unwrap()
                .entry(path.to_path_buf())
                .or_default() += 1;
            Ok(contents.clone().into_bytes())
        }

        fn format_override(&self, path: &Path) -> Option<Format> {
            *self
                .format_checks
                .lock()
                .unwrap()
                .entry(path.to_path_buf())
                .or_default() += 1;
            None
        }
    }

    struct MemoryDirectories<'a> {
        fs: &'a MemoryFs,
    }

    impl StaticDirPolicy for MemoryDirectories<'_> {
        fn expand(
            &self,
            directory: &Path,
            filter: &StaticDir,
            data: bool,
            modules: bool,
        ) -> io::Result<DirectoryExpansion> {
            let mut expansion = DirectoryExpansion::default();
            for path in self.fs.files.keys() {
                if path.as_path() == directory
                    || !path.starts_with(directory)
                    || !filter.accepts_runtime_entry(directory, path, false)
                {
                    continue;
                }
                if data {
                    expansion.data.push(path.clone());
                }
                if modules && filter.accepts(path) {
                    expansion.modules.push(path.clone());
                }
            }
            Ok(expansion)
        }
    }

    fn capabilities(analysis: &Analysis) -> Vec<String> {
        let roots: Vec<String> = analysis
            .builtins
            .keys()
            .filter_map(|builtin| thinpack_caps::module_for_builtin(builtin))
            .map(|module| module.name.to_owned())
            .collect();
        thinpack_caps::closure(&roots)
            .unwrap()
            .iter()
            .map(|module| module.name.to_owned())
            .collect()
    }

    #[test]
    fn walks_relative_and_builtin_requires() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", "{}"),
            (
                "/app/main.js",
                "const path = require('node:path');\nrequire('./lib');\n",
            ),
            ("/app/lib/index.js", "require('node:events');\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert_eq!(
            analysis.files,
            vec![
                PathBuf::from("/app/lib/index.js"),
                PathBuf::from("/app/main.js")
            ]
        );
        assert_eq!(capabilities(&analysis), vec!["events", "path", "process"]);
        assert_eq!(
            analysis.builtins["events"],
            BTreeSet::from([PathBuf::from("/app/lib/index.js")])
        );
        assert_eq!(analysis.warnings, Vec::new());
    }

    #[test]
    fn collects_esm_specifiers() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            (
                "/app/main.js",
                "import './a.js';\nexport * from './b.js';\n",
            ),
            ("/app/a.js", "export const a = 1;\n"),
            ("/app/b.js", "export const b = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert_eq!(analysis.files.len(), 3);
    }

    #[test]
    fn a_nested_manifest_decides_the_dialect_of_its_files() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"name": "app"}"#),
            ("/app/main.js", "require('./sub/x.js');\n"),
            ("/app/sub/package.json", r#"{"type": "module"}"#),
            ("/app/sub/x.js", "export const x = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(analysis.files.contains(&PathBuf::from("/app/sub/x.js")));
    }

    #[test]
    fn typescript_is_stripped_and_format_checked() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            (
                "/app/main.ts",
                "import { helper } from './helper.ts';\nconst value: number = helper(1);\nconsole.log(value);\n",
            ),
            (
                "/app/helper.ts",
                "export function helper(value: number): number { return value; }\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.ts"), &fs).unwrap();
        assert!(analysis.files.contains(&PathBuf::from("/app/helper.ts")));
        assert!(
            analysis
                .manifests
                .contains(&PathBuf::from("/app/package.json"))
        );
        assert!(analysis.formats.is_empty());

        let main = &analysis.stripped[Path::new("/app/main.ts")];
        assert!(!main.contains(": number"), "{main}");
        assert!(main.contains("helper(1)"), "{main}");
        let helper = &analysis.stripped[Path::new("/app/helper.ts")];
        assert!(!helper.contains(": number"), "{helper}");
        assert!(helper.contains("return value;"), "{helper}");
    }

    #[test]
    fn typescript_in_node_modules_is_rejected() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.ts",
                "import { value } from 'dep';\nconsole.log(value);\n",
            ),
            (
                "/app/node_modules/dep/package.json",
                r#"{"name": "dep", "type": "module", "exports": "./index.ts"}"#,
            ),
            (
                "/app/node_modules/dep/index.ts",
                "export const value: number = 1;\n",
            ),
        ]);
        match analyze(Path::new("/app/main.ts"), &fs) {
            Err(Error::Unsupported { path, message }) => {
                assert_eq!(path, PathBuf::from("/app/node_modules/dep/index.ts"));
                assert!(
                    message.contains("ERR_UNSUPPORTED_NODE_MODULES_TYPE_STRIPPING"),
                    "{message}"
                );
            }
            other => panic!("expected an unsupported TypeScript error, got {other:?}"),
        }
    }

    #[test]
    fn typescript_type_only_imports_are_erased_before_analysis() {
        let fs = MemoryFs::new(&[(
            "/app/main.ts",
            "import type { Missing } from './missing.ts';\nconst value: Missing = 1 as Missing;\nconsole.log(value);\n",
        )]);
        let analysis = analyze(Path::new("/app/main.ts"), &fs).unwrap();
        assert_eq!(analysis.files, vec![PathBuf::from("/app/main.ts")]);
        assert!(analysis.formats.is_empty());
        assert_eq!(analysis.warnings, Vec::new());
    }

    #[test]
    fn typescript_transform_only_syntax_is_rejected() {
        let fs = MemoryFs::new(&[("/app/main.ts", "enum Mode { A }\nconsole.log(Mode.A);\n")]);
        match analyze(Path::new("/app/main.ts"), &fs) {
            Err(Error::Unsupported { path, message }) => {
                assert_eq!(path, PathBuf::from("/app/main.ts"));
                assert!(
                    message.contains("TypeScript enum is not supported in strip-only mode"),
                    "{message}"
                );
                assert!(message.starts_with("1:"), "{message}");
            }
            other => panic!("expected an unsupported TypeScript error, got {other:?}"),
        }
    }

    #[test]
    fn tsx_is_rejected() {
        let fs = MemoryFs::new(&[("/app/main.tsx", "console.log(<div />);\n")]);
        match analyze(Path::new("/app/main.tsx"), &fs) {
            Err(Error::Unsupported { path, message }) => {
                assert_eq!(path, PathBuf::from("/app/main.tsx"));
                assert!(
                    message.contains("TypeScript JSX (.tsx) is not supported"),
                    "{message}"
                );
            }
            other => panic!("expected an unsupported TypeScript error, got {other:?}"),
        }
    }

    #[test]
    fn mts_and_cts_fix_their_format() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "commonjs"}"#),
            ("/app/main.mts", "export const value: number = 1;\n"),
            (
                "/app/main.cts",
                "const value: number = require('./other.cjs');\nmodule.exports = value;\n",
            ),
            ("/app/other.cjs", "module.exports = 1;\n"),
        ]);
        let esm = analyze(Path::new("/app/main.mts"), &fs).unwrap();
        assert!(esm.formats.is_empty());
        let commonjs = analyze(Path::new("/app/main.cts"), &fs).unwrap();
        assert!(commonjs.formats.is_empty());
        assert!(commonjs.stripped.contains_key(Path::new("/app/main.cts")));
    }

    #[test]
    fn a_ts_file_loaded_as_commonjs_suggests_mts() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "commonjs"}"#),
            ("/app/main.ts", "import 'node:fs';\n"),
        ]);
        match analyze(Path::new("/app/main.ts"), &fs) {
            Err(Error::Format { message, .. }) => {
                assert!(message.contains("rename it to .mts"), "{message}");
                assert!(!message.contains(".mjs"), "{message}");
            }
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    #[test]
    fn a_js_file_loaded_as_commonjs_cannot_use_es_module_syntax() {
        let fs = MemoryFs::new(&[
            (
                "/app/package.json",
                r#"{"name": "esm-bundle", "type": "commonjs"}"#,
            ),
            (
                "/app/main.js",
                "import { readFileSync } from 'node:fs';\nconsole.log(readFileSync);\n",
            ),
        ]);
        match analyze(Path::new("/app/main.js"), &fs) {
            Err(Error::Format { path, message }) => {
                assert_eq!(path, PathBuf::from("/app/main.js"));
                assert!(message.contains("loaded as CommonJS"), "{message}");
                assert!(message.contains("rename it to .mjs"), "{message}");
                assert!(message.contains("\"type\": \"module\""), "{message}");
                assert!(
                    message.contains("The analyzer does not run loader hooks"),
                    "{message}"
                );
            }
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    #[test]
    fn a_js_file_loaded_as_esm_cannot_use_commonjs_syntax() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            ("/app/main.js", "return;\n"),
        ]);
        match analyze(Path::new("/app/main.js"), &fs) {
            Err(Error::Format { message, .. }) => {
                assert!(message.contains("loaded as an ES module"), "{message}");
                assert!(message.contains("remove \"type\": \"module\""), "{message}");
                assert!(
                    message.contains("The analyzer does not run loader hooks"),
                    "{message}"
                );
            }
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    #[test]
    fn a_cjs_file_keeps_the_parser_message_for_module_syntax() {
        let fs = MemoryFs::new(&[("/app/main.cjs", "import 'node:fs';\n")]);
        match analyze(Path::new("/app/main.cjs"), &fs) {
            Err(Error::Parse { path, message }) => {
                assert_eq!(path, PathBuf::from("/app/main.cjs"));
                assert!(message.contains("import"), "{message}");
            }
            other => panic!("expected a parse error, got {other:?}"),
        }
    }

    #[test]
    fn missing_optional_dependency_only_warns() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "try { require('optional-dep'); } catch {}\nrequire('./lib.js');\n",
            ),
            ("/app/lib.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.message.contains("optional-dep"))
        );
        assert_eq!(analysis.files.len(), 2);

        let required = MemoryFs::new(&[("/app/main.js", "require('required-dep');\n")]);
        let error = analyze(Path::new("/app/main.js"), &required).unwrap_err();
        assert!(
            error.to_string().contains("--allow-missing required-dep"),
            "{error}"
        );
        let scoped = MemoryFs::new(&[("/app/main.js", "require('@scope/missing/subpath');\n")]);
        let error = analyze(Path::new("/app/main.js"), &scoped).unwrap_err();
        assert!(
            error.to_string().contains("--allow-missing @scope/missing"),
            "{error}"
        );
        let relative = MemoryFs::new(&[("/app/main.js", "require('./missing.js');\n")]);
        let error = analyze(Path::new("/app/main.js"), &relative).unwrap_err();
        assert!(!error.to_string().contains("--allow-missing"), "{error}");
    }

    #[test]
    fn conditional_missing_dependency_only_warns() {
        let fs = MemoryFs::new(&[(
            "/app/main.js",
            "const options = process.argv[2] ? {} : {};\nif (options.spdy) require('spdy');\nconst fallback = options.spdy ? require('spdy2') : null;\nconst chained = options.spdy && require('spdy3');\n",
        )]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        for specifier in ["spdy", "spdy2", "spdy3"] {
            assert!(
                analysis.warnings.iter().any(|warning| warning
                    .message
                    .contains(&format!("conditional dependency `{specifier}` is missing"))),
                "{specifier}: {:?}",
                analysis.warnings
            );
        }

        let required = MemoryFs::new(&[(
            "/app/main.js",
            "if (process.argv[2]) require('spdy');\nrequire('spdy');\n",
        )]);
        assert!(matches!(
            analyze(Path::new("/app/main.js"), &required),
            Err(Error::Resolve { specifier, .. }) if specifier == "spdy"
        ));
    }

    #[test]
    fn an_optional_native_addon_is_included_without_parsing() {
        let fs = MemoryFs::new(&[
            ("/app/main.js", "try { require('./addon.node'); } catch {}"),
            ("/app/addon.node", "not UTF-8 \u{1} binary"),
            ("/app/required.js", "require('./direct.node');"),
            ("/app/direct.node", "not UTF-8 \u{1} binary"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
        assert!(
            analysis
                .files
                .iter()
                .any(|path| path == Path::new("/app/addon.node"))
        );
        assert!(!analysis.data_files.contains(Path::new("/app/addon.node")));

        let required = analyze(Path::new("/app/required.js"), &fs).unwrap();
        assert!(
            required
                .files
                .iter()
                .any(|path| path == Path::new("/app/direct.node"))
        );
    }

    #[test]
    fn a_missing_dependency_under_a_guarded_import_only_warns() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.mjs",
                "try { await import('./feature.mjs'); } catch (error) { if (error.code !== 'ERR_MODULE_NOT_FOUND') throw error; }\n",
            ),
            ("/app/feature.mjs", "import './nested.mjs';\n"),
            (
                "/app/nested.mjs",
                "import 'optional-package-not-installed';\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        for path in ["/app/feature.mjs", "/app/nested.mjs"] {
            assert!(analysis.files.contains(&PathBuf::from(path)), "{path}");
            assert!(!analysis.required.contains(&PathBuf::from(path)), "{path}");
        }
        assert!(
            analysis.warnings.iter().any(|warning| warning
                .message
                .contains("optional dependency `optional-package-not-installed` is missing")),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn a_missing_dependency_under_an_unhandled_import_fails() {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", "await import('./feature.mjs');\n"),
            (
                "/app/feature.mjs",
                "import 'optional-package-not-installed';\n",
            ),
        ]);
        match analyze(Path::new("/app/main.mjs"), &fs) {
            Err(Error::Resolve { specifier, .. }) => {
                assert_eq!(specifier, "optional-package-not-installed");
            }
            other => panic!("expected a resolve error, got {other:?}"),
        }
    }

    #[test]
    fn a_required_edge_keeps_a_shared_file_required() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "try { require('./optional-path'); } catch {}\nrequire('./required-path');\n",
            ),
            ("/app/optional-path.js", "require('./feature');\n"),
            ("/app/required-path.js", "require('./feature');\n"),
            (
                "/app/feature.js",
                "require('optional-package-not-installed');\n",
            ),
        ]);
        match analyze(Path::new("/app/main.js"), &fs) {
            Err(Error::Resolve { specifier, .. }) => {
                assert_eq!(specifier, "optional-package-not-installed");
            }
            other => panic!("expected a resolve error, got {other:?}"),
        }
    }

    #[test]
    fn files_reached_only_through_optional_edges_are_optional() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "try { require('./guarded'); } catch {}\nrequire('./needed');\n",
            ),
            (
                "/app/guarded/index.js",
                "module.exports = require('./nested');\n",
            ),
            ("/app/guarded/nested.js", "module.exports = 1;\n"),
            ("/app/needed.js", "module.exports = 2;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(analysis.required.contains(&PathBuf::from("/app/main.js")));
        assert!(analysis.required.contains(&PathBuf::from("/app/needed.js")));
        assert!(
            !analysis
                .required
                .contains(&PathBuf::from("/app/guarded/index.js"))
        );
        // The whole subtree keeps the optionality of the edge that reached it.
        assert!(
            !analysis
                .required
                .contains(&PathBuf::from("/app/guarded/nested.js"))
        );
        assert!(
            analysis
                .files
                .contains(&PathBuf::from("/app/guarded/nested.js"))
        );
    }

    #[test]
    fn a_later_required_edge_beats_an_earlier_optional_one() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "try { require('./a'); } catch {}\nrequire('./b');\n",
            ),
            ("/app/a.js", "try { require('./shared'); } catch {}\n"),
            ("/app/b.js", "require('./shared');\n"),
            ("/app/shared.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(analysis.required.contains(&PathBuf::from("/app/shared.js")));
    }

    #[test]
    fn a_new_required_dependency_fails_before_a_prepared_sibling() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('./a.cjs'); require('./z.cjs');"),
            ("/app/z.cjs", "require('./child.cjs');"),
            ("/app/a.cjs", "const = 1;"),
            ("/app/child.cjs", "require('./missing.cjs');"),
        ]);
        assert!(matches!(
            analyze(Path::new("/app/main.cjs"), &fs),
            Err(Error::Resolve { specifier, from, .. })
                if specifier == "./missing.cjs" && from == Path::new("/app/child.cjs")
        ));
    }

    #[test]
    fn a_require_in_a_catch_or_finally_block_is_required() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "try { require('./primary'); } catch { require('./fallback'); } finally { require('./cleanup'); }\n",
            ),
            ("/app/primary.js", "module.exports = 1;\n"),
            ("/app/fallback.js", "module.exports = 2;\n"),
            ("/app/cleanup.js", "module.exports = 3;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis
                .required
                .contains(&PathBuf::from("/app/primary.js"))
        );
        assert!(
            analysis
                .required
                .contains(&PathBuf::from("/app/fallback.js"))
        );
        assert!(
            analysis
                .required
                .contains(&PathBuf::from("/app/cleanup.js"))
        );
    }

    #[test]
    fn records_the_manifests_the_loader_reads() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type": "module"}"#),
            ("/app/main.mjs", "require('./lib');\nrequire('./helper');\n"),
            ("/app/helper.js", "module.exports = 1;\n"),
            ("/app/lib/package.json", r#"{"main": "entry.js"}"#),
            ("/app/lib/entry.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis
                .manifests
                .contains(&PathBuf::from("/app/package.json"))
        );
        assert!(
            analysis
                .manifests
                .contains(&PathBuf::from("/app/lib/package.json"))
        );
        assert_eq!(analysis.manifests.len(), 2);
        assert_eq!(
            fs.reads.lock().unwrap().get(Path::new("/app/package.json")),
            Some(&1)
        );
        assert_eq!(
            fs.reads
                .lock()
                .unwrap()
                .get(Path::new("/app/lib/package.json")),
            Some(&1)
        );
    }

    #[test]
    fn records_a_malformed_manifest_read_by_an_optional_lookup() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", "{}"),
            ("/app/main.js", "try { require('broken'); } catch {}\n"),
            ("/app/node_modules/broken/package.json", "{invalid"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let manifest = Path::new("/app/node_modules/broken/package.json");
        assert!(analysis.manifests.contains(manifest));
        assert_eq!(fs.reads.lock().unwrap().get(manifest), Some(&1));
    }

    #[test]
    fn a_file_reached_both_ways_is_required() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "try { require('./shared'); } catch {}\nrequire('./shared');\n",
            ),
            ("/app/shared.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(analysis.required.contains(&PathBuf::from("/app/shared.js")));
    }

    #[test]
    fn merging_promotes_files_required_by_any_graph() {
        let guarded = MemoryFs::new(&[
            ("/app/main.js", "try { require('./shared'); } catch {}\n"),
            ("/app/shared.js", "module.exports = 1;\n"),
        ]);
        let mut analysis = analyze(Path::new("/app/main.js"), &guarded).unwrap();
        assert!(!analysis.required.contains(&PathBuf::from("/app/shared.js")));

        let needed = MemoryFs::new(&[
            ("/app/main.js", "require('./shared');\n"),
            ("/app/shared.js", "module.exports = 1;\n"),
        ]);
        analysis.merge(analyze(Path::new("/app/main.js"), &needed).unwrap());
        assert!(analysis.required.contains(&PathBuf::from("/app/shared.js")));
    }

    #[test]
    fn shared_roots_are_read_once_without_changing_the_analysis() {
        let fixture = [
            ("/app/package.json", "{}"),
            (
                "/app/main.js",
                "try { require('./shared'); } catch {}\ntry { require('./guarded'); } catch {}\nrequire('./entry-only');\n",
            ),
            ("/app/entry-only.js", "require('node:events');\n"),
            (
                "/app/extra.js",
                "require('./shared');\nrequire('node:fs');\n",
            ),
            (
                "/app/shared.js",
                "require('./leaf');\nrequire('node:path');\n",
            ),
            ("/app/leaf.js", "require('node:os');\n"),
            ("/app/guarded.js", "module.exports = 1;\n"),
        ];
        let roots = [
            PathBuf::from("/app/extra.js"),
            PathBuf::from("/app/shared.js"),
            PathBuf::from("/app/leaf.js"),
        ];

        let separate = MemoryFs::new(&fixture);
        let mut merged = analyze(Path::new("/app/main.js"), &separate).unwrap();
        for root in &roots {
            merged.merge(analyze(root, &separate).unwrap());
        }

        let fs = MemoryFs::new(&fixture);
        let analysis = analyze_roots(Path::new("/app/main.js"), &roots, &fs).unwrap();
        assert_eq!(analysis.files, merged.files);
        assert_eq!(analysis.required, merged.required);
        assert_eq!(analysis.builtins, merged.builtins);
        assert_eq!(analysis.warnings, merged.warnings);
        assert_eq!(capabilities(&analysis), capabilities(&merged));
        for root in [
            "/app/main.js",
            "/app/entry-only.js",
            "/app/extra.js",
            "/app/shared.js",
            "/app/leaf.js",
            "/app/guarded.js",
        ] {
            assert_eq!(
                fs.reads.lock().unwrap().get(Path::new(root)),
                Some(&1),
                "{root} was read more than once"
            );
        }
        assert!(analysis.required.contains(&PathBuf::from("/app/shared.js")));
        assert!(
            !analysis
                .required
                .contains(&PathBuf::from("/app/guarded.js"))
        );
    }

    #[test]
    fn warns_about_dynamic_requires() {
        let fs = MemoryFs::new(&[(
            "/app/main.js",
            "const name = process.argv[2];\nrequire(name);\n",
        )]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
        assert!(analysis.warnings[0].message.contains("--include"));
        assert!(analysis.warnings[0].strict);
        assert!(analysis.static_dirs.is_empty());
    }

    #[test]
    fn an_unanalyzed_dependency_load_records_package_runtime_fallback() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs"}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "const name = process.argv[2];\nmodule.exports = () => require('./lib/' + name + '/index.cjs');\n",
            ),
            (
                "/app/node_modules/widget/lib/rule/index.cjs",
                "module.exports = 1;\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let root = PathBuf::from("/app/node_modules/widget");
        let filter = analysis
            .static_dirs
            .get(&root)
            .expect("package fallback static directory");
        assert!(filter.is_runtime_package());
        assert!(filter.accepts(&root.join("lib/rule/index.cjs")));
        assert!(analysis.warnings.iter().any(|warning| {
            warning.strict
                && warning
                    .message
                    .contains("including the runtime files of package")
                && warning.message.contains("widget")
        }));
    }

    #[test]
    fn a_scoped_dependency_fallback_uses_the_package_root() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('@scope/widget');\n"),
            (
                "/app/node_modules/@scope/widget/package.json",
                r#"{"name":"@scope/widget","main":"index.cjs"}"#,
            ),
            (
                "/app/node_modules/@scope/widget/index.cjs",
                "const name = process.argv[2];\nmodule.exports = require('./lib/' + name + '/index.cjs');\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let root = PathBuf::from("/app/node_modules/@scope/widget");
        let filter = analysis
            .static_dirs
            .get(&root)
            .expect("scoped package fallback static directory");
        assert!(filter.is_runtime_package());
    }

    #[test]
    fn a_non_local_dependency_dynamic_load_does_not_include_package_files() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs"}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "const plugin = process.argv[2];\nmodule.exports = require(plugin);\n",
            ),
            (
                "/app/node_modules/widget/unused.cjs",
                "module.exports = 1;\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(analysis.static_dirs.is_empty());
        assert!(
            analysis.warnings.iter().any(|warning| warning.strict
                && warning.message.contains("non-literal")
                && warning.message.contains("--include")
                && !warning
                    .message
                    .contains("including the runtime files of package")),
            "{:?}",
            analysis.warnings
        );
        assert!(
            !analysis
                .files
                .contains(&PathBuf::from("/app/node_modules/widget/unused.cjs"))
        );
    }

    #[test]
    fn a_module_rooted_dependency_load_records_package_runtime_fallback() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs"}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "const path = require('node:path');\nconst name = process.argv[2];\nmodule.exports = require(path.join(__dirname, name));\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let root = PathBuf::from("/app/node_modules/widget");
        let filter = analysis
            .static_dirs
            .get(&root)
            .expect("module-rooted package fallback static directory");
        assert!(filter.is_runtime_package());
    }

    #[test]
    fn a_static_template_require_is_resolved_like_a_literal() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "const path = require(`node:path`);\nconst helper = require(`./helper.cjs`);\n",
            ),
            ("/app/helper.cjs", "module.exports = path;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
        assert_eq!(
            analysis.files,
            vec![
                PathBuf::from("/app/helper.cjs"),
                PathBuf::from("/app/main.js")
            ]
        );
        assert_eq!(
            analysis.builtins["path"],
            BTreeSet::from([PathBuf::from("/app/main.js")])
        );
    }

    #[test]
    fn a_static_template_require_inside_a_package_does_not_include_package_files() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs"}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "const { TextEncoder } = require(`util`);\nmodule.exports = TextEncoder;\n",
            ),
            (
                "/app/node_modules/widget/glue.mjs",
                "import wasm from './glue.wasm';\nexport default wasm;\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(analysis.static_dirs.is_empty());
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
        assert!(
            !analysis
                .files
                .contains(&PathBuf::from("/app/node_modules/widget/glue.mjs"))
        );
    }

    #[test]
    fn package_runtime_fallback_analyzes_files_with_optional_reachability() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs"}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "const name = process.argv[2];\nmodule.exports = () => require('./lib/' + name + '/index.cjs');\n",
            ),
            (
                "/app/node_modules/widget/unused.cjs",
                "module.exports = require('missing-dep');\n",
            ),
        ]);
        let analysis = analyze_roots_with_directories(
            Path::new("/app/main.cjs"),
            &[],
            &fs,
            &BTreeSet::new(),
            &[],
            &MemoryDirectories { fs: &fs },
        )
        .unwrap();
        let unused = PathBuf::from("/app/node_modules/widget/unused.cjs");
        assert!(analysis.files.contains(&unused));
        assert!(!analysis.required.contains(&unused));
        assert!(
            analysis.warnings.iter().any(|warning| {
                !warning.strict
                    && warning
                        .message
                        .contains("optional dependency `missing-dep` is missing")
            }),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn package_runtime_fallback_packs_modules_and_skips_tests_docs_and_declarations() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs"}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "const name = process.argv[2];\nmodule.exports = () => require('./lib/' + name + '/index.cjs');\n",
            ),
            (
                "/app/node_modules/widget/lib/rule/index.cjs",
                "module.exports = require('./helper.cjs');\n",
            ),
            (
                "/app/node_modules/widget/lib/rule/helper.cjs",
                "module.exports = 1;\n",
            ),
            ("/app/node_modules/widget/lib/rule/data.json", "{}\n"),
            (
                "/app/node_modules/widget/tests/rule.test.cjs",
                "require('missing-test-package');\n",
            ),
            (
                "/app/node_modules/widget/docs/example.cjs",
                "require('missing-doc-package');\n",
            ),
            (
                "/app/node_modules/widget/example/run.cjs",
                "require('missing-example-package');\n",
            ),
            (
                "/app/node_modules/widget/types/index.d.ts",
                "declare const value: number;\n",
            ),
            ("/app/node_modules/widget/lib/rule/index.cjs.map", "{}\n"),
        ]);
        let analysis = analyze_roots_with_directories(
            Path::new("/app/main.cjs"),
            &[],
            &fs,
            &BTreeSet::new(),
            &[],
            &MemoryDirectories { fs: &fs },
        )
        .unwrap();
        for path in [
            "/app/main.cjs",
            "/app/node_modules/widget/index.cjs",
            "/app/node_modules/widget/lib/rule/index.cjs",
            "/app/node_modules/widget/lib/rule/helper.cjs",
        ] {
            assert!(
                analysis.files.contains(&PathBuf::from(path)),
                "missing {path}: {:?}",
                analysis.files
            );
        }
        assert!(analysis.data_files.contains(&PathBuf::from(
            "/app/node_modules/widget/lib/rule/data.json"
        )));
        for excluded in [
            "/app/node_modules/widget/tests/rule.test.cjs",
            "/app/node_modules/widget/docs/example.cjs",
            "/app/node_modules/widget/example/run.cjs",
            "/app/node_modules/widget/types/index.d.ts",
            "/app/node_modules/widget/lib/rule/index.cjs.map",
        ] {
            assert!(
                !analysis.files.contains(&PathBuf::from(excluded))
                    && !analysis.data_files.contains(&PathBuf::from(excluded)),
                "packed excluded package file {excluded}"
            );
        }
    }

    #[test]
    fn dynamic_import_is_required_unless_guarded() {
        let fs = MemoryFs::new(&[("/app/main.js", "import('./missing.js');\n")]);
        assert!(matches!(
            analyze(Path::new("/app/main.js"), &fs),
            Err(Error::Resolve { .. })
        ));

        let fs = MemoryFs::new(&[("/app/main.js", "try { import('./missing.js'); } catch {}\n")]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.message.contains("optional dependency")),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn a_shadowed_require_is_not_a_dependency() {
        let fs = MemoryFs::new(&[(
            "/app/main.js",
            "(function (require) { return require('./bundle-only.cjs'); })(() => 42);\n",
        )]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert_eq!(analysis.files, vec![PathBuf::from("/app/main.js")]);
    }

    #[test]
    fn detects_esm_syntax_in_a_typeless_js_file() {
        let fs = MemoryFs::new(&[("/app/main.js", "export const answer = 42;\n")]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert_eq!(
            analysis.formats.get(Path::new("/app/main.js")),
            Some(&Format::Esm)
        );
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.message.contains("without \"type\"")),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn an_explicit_commonjs_type_does_not_detect_esm_syntax() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type":"commonjs"}"#),
            ("/app/main.js", "export const answer = 42;\n"),
        ]);
        assert!(matches!(
            analyze(Path::new("/app/main.js"), &fs),
            Err(Error::Format { .. })
        ));
    }

    #[test]
    fn follows_a_function_built_import_target() {
        let factory = "const load = new Function('specifier', 'return import(specifier)');\n";
        for source in [
            format!("{factory}load('./late.mjs');\n"),
            format!(
                "export function run() {{\n  {factory}  return load('./late.mjs');\n}}\nrun();\n"
            ),
        ] {
            let fs = MemoryFs::new(&[
                ("/app/main.mjs", &source),
                ("/app/late.mjs", "export const answer = 42;\n"),
            ]);
            let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
            assert!(
                analysis.files.contains(&PathBuf::from("/app/late.mjs")),
                "{source}: {:?}",
                analysis.files
            );
            assert!(
                analysis.warnings.is_empty(),
                "{source}: {:?}",
                analysis.warnings
            );
        }
    }

    #[test]
    fn a_function_built_import_with_a_computed_target_warns() {
        for argument in ["process.argv[2]", "...['./late.mjs']"] {
            let source = format!(
                "const load = new Function('specifier', 'return import(specifier)');\nload({argument});\n"
            );
            let fs = MemoryFs::new(&[("/app/main.mjs", &source)]);
            let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
            let [warning] = analysis.warnings.as_slice() else {
                panic!(
                    "{source}: expected one warning, got {:?}",
                    analysis.warnings
                );
            };
            assert!(warning.strict, "{source}");
            assert!(
                warning.message.contains("`Function`-built import"),
                "{source}"
            );
            assert!(warning.message.contains("--include"), "{source}");
        }
    }

    #[test]
    fn a_function_built_import_that_escapes_warns() {
        let factory = "const load = new Function('specifier', 'return import(specifier)');\n";
        let cases = [
            ("alias", format!("{factory}const alias = load;\nalias('./late.mjs');\n")),
            ("object", format!("{factory}({{ load }}).load('./late.mjs');\n")),
            (
                "return",
                format!(
                    "function get() {{\n  {factory}  return load;\n}}\nget()('./late.mjs');\n"
                ),
            ),
            ("reference", format!("{factory}pass(load);\n")),
            (
                "inline",
                "(new Function('specifier', 'return import(specifier)'))('./late.mjs');\n"
                    .to_owned(),
            ),
            (
                "exported declaration",
                "export const load = new Function('specifier', 'return import(specifier)');\nload('./late.mjs');\n".to_owned(),
            ),
            (
                "exported reference",
                format!("{factory}export {{ load }};\nload('./late.mjs');\n"),
            ),
        ];
        for (case, source) in cases {
            let fs = MemoryFs::new(&[
                ("/app/main.mjs", &source),
                ("/app/late.mjs", "export const answer = 42;\n"),
            ]);
            let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
            assert!(
                !analysis.files.contains(&PathBuf::from("/app/late.mjs")),
                "{case}: {:?}",
                analysis.files
            );
            assert!(
                analysis
                    .warnings
                    .iter()
                    .any(|warning| warning.strict && warning.message.contains("--include")),
                "{case}: {:?}",
                analysis.warnings
            );
        }
    }

    #[test]
    fn a_guarded_function_built_import_keeps_its_optionality() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.mjs",
                "const load = new Function('specifier', 'return import(specifier)');\ntry { await load('./feature.mjs'); } catch {}\n",
            ),
            ("/app/feature.mjs", "import './nested.mjs';\n"),
            (
                "/app/nested.mjs",
                "import 'optional-package-not-installed';\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        for path in ["/app/feature.mjs", "/app/nested.mjs"] {
            assert!(analysis.files.contains(&PathBuf::from(path)), "{path}");
            assert!(!analysis.required.contains(&PathBuf::from(path)), "{path}");
        }
        assert!(
            analysis.warnings.iter().any(|warning| warning
                .message
                .contains("optional dependency `optional-package-not-installed` is missing")),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn warns_about_function_constructed_imports() {
        let fs = MemoryFs::new(&[(
            "/app/main.js",
            "new Function('module', \"return import(module + '.js')\");\n",
        )]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("--include"));
    }

    #[test]
    fn records_a_static_asset_read_through_dirname() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, 'data.css'), 'utf8');\n",
            ),
            ("/app/data.css", "body {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.data_files.contains(Path::new("/app/data.css")),
            "{:?}",
            analysis.data_files
        );
    }

    #[test]
    fn records_assets_only_from_the_stable_module_directory() {
        let entry = Path::new("/app/main.mjs");
        let builtin = "import { join } from 'node:path';";
        for (join, change, expected) in [
            (builtin, "", true),
            (builtin, "import.meta.dirname = '/app/other';", false),
            (
                builtin,
                "const meta = import.meta; meta.dirname = '/app/other';",
                false,
            ),
            (
                "function join() { return '/app/other/template.txt'; }",
                "",
                false,
            ),
        ] {
            let source = format!(
                "import {{ readFileSync }} from 'node:fs';
                 {join}
                 {change}
                 readFileSync(join(import.meta.dirname, 'template.txt'));"
            );
            let fs = MemoryFs::new(&[
                ("/app/main.mjs", &source),
                ("/app/template.txt", "template"),
            ]);
            let analysis = analyze(entry, &fs).unwrap();
            assert_eq!(
                analysis.data_files.contains(Path::new("/app/template.txt")),
                expected
            );
        }
    }

    #[test]
    fn records_assets_named_by_relative_module_urls() {
        let fs = MemoryFs::new(&[
            (
                "/app/cases/url.mjs",
                "import fs from 'node:fs';\n\
                 import { URL as NodeURL } from 'node:url';\n\
                 import { readFileSync as read } from 'node:fs';\n\
                 fs.readFileSync(new URL('./data.json', import.meta.url), 'utf8');\n\
                 const text = new URL('./text.txt', import.meta.url);\n\
                 fs.readFileSync(text, 'utf8');\n\
                 const imported = new NodeURL('./imported.txt', import.meta.url);\n\
                 read(imported, 'utf8');\n",
            ),
            ("/app/cases/data.json", "{}\n"),
            ("/app/cases/text.txt", "text\n"),
            ("/app/cases/imported.txt", "imported\n"),
        ]);
        let analysis = analyze(Path::new("/app/cases/url.mjs"), &fs).unwrap();
        assert_eq!(
            analysis.data_files,
            BTreeSet::from([
                PathBuf::from("/app/cases/data.json"),
                PathBuf::from("/app/cases/imported.txt"),
                PathBuf::from("/app/cases/text.txt"),
            ])
        );
    }

    #[test]
    fn does_not_infer_assets_from_unproved_module_urls() {
        let source = |body: &str| {
            MemoryFs::new(&[
                ("/app/main.mjs", body),
                ("/app/data.json", "{}\n"),
                ("/app/other.json", "{}\n"),
            ])
        };
        for body in [
            "import fs from 'node:fs';\nconst URL = class {};\nconst data = new URL('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
            "import fs from 'node:fs';\nconst Resource = URL;\nconst data = new Resource('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
            "import fs from 'node:fs';\nglobalThis.URL = function () { return '/app/other.json'; };\nconst data = new URL('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
            "import fs from 'node:fs';\nURL = function () { return '/app/other.json'; };\nconst data = new URL('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
            "import fs from 'node:fs';\nimport.meta.url = '/app/other.json';\nconst data = new URL('./data.json', import.meta.url);\nfs.readFileSync(data);\n",
            "import fs from 'node:fs';\nconst name = process.argv[2];\nfs.readFileSync(new URL(name, import.meta.url));\n",
            "import fs from 'node:fs';\nfs.readFileSync(new URL('file:///app/data.json'));\n",
            "const data = new URL('./data.json', import.meta.url);\nconsole.log(data);\n",
            "import fs from 'node:fs';\nlet data = new URL('./data.json', import.meta.url);\ndata = new URL('./other.json', import.meta.url);\nfs.readFileSync(data);\n",
        ] {
            let analysis = analyze(Path::new("/app/main.mjs"), &source(body)).unwrap();
            assert!(
                analysis.data_files.is_empty(),
                "{body}: {:?}",
                analysis.data_files
            );
        }
    }

    #[test]
    fn records_a_declaration_file_named_beside_a_module() {
        let fs = MemoryFs::new(&[
            (
                "/app/compiler.js",
                "const fs = require('node:fs');\nconst libs = ['lib.d.ts', 'helper.js', 'data.json', 'nested/lib.d.ts'];\nfor (const lib of libs) fs.readFileSync(lib);\n",
            ),
            ("/app/lib.d.ts", "/// <reference lib=\"es2020\" />\n"),
            ("/app/helper.js", "module.exports = 42;\n"),
            ("/app/data.json", "{}\n"),
            ("/app/nested/lib.d.ts", "declare const nested: number;\n"),
        ]);
        let analysis = analyze(Path::new("/app/compiler.js"), &fs).unwrap();
        assert_eq!(
            analysis.data_files,
            BTreeSet::from([PathBuf::from("/app/lib.d.ts")])
        );
    }

    #[test]
    fn a_resolve_only_target_is_payload_data_not_a_module() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type":"commonjs"}"#),
            (
                "/app/main.cjs",
                "const tool = require.resolve('./tool');\nconsole.log(tool.endsWith('/tool'));\n",
            ),
            ("/app/tool", "#!/bin/sh\nset -e\necho never-run\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.data_files.contains(Path::new("/app/tool")),
            "{:?}",
            analysis.data_files
        );
        assert!(
            !analysis
                .files
                .iter()
                .any(|path| path == Path::new("/app/tool"))
        );
        assert_eq!(fs.reads.lock().unwrap().get(Path::new("/app/tool")), None);
    }

    #[test]
    fn a_missing_resolve_only_target_only_warns() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type":"commonjs"}"#),
            (
                "/app/main.cjs",
                "console.log(require.resolve('./missing.js'));\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
        assert!(
            analysis.warnings.iter().any(|warning| !warning.strict
                && warning
                    .message
                    .contains("resolve-only target `./missing.js` is missing")),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn a_missing_target_still_fails_when_a_resolve_only_reference_also_loads_it() {
        let fs = MemoryFs::new(&[
            ("/app/package.json", r#"{"type":"commonjs"}"#),
            (
                "/app/main.cjs",
                "console.log(require.resolve('./missing.js'));\nrequire('./missing.js');\n",
            ),
        ]);
        assert!(matches!(
            analyze(Path::new("/app/main.cjs"), &fs),
            Err(Error::Resolve { specifier, .. }) if specifier == "./missing.js"
        ));
    }

    #[test]
    fn static_manifest_names_need_plain_data_and_direct_calls() {
        let load = "const load = (options) => require.resolve(`${options.package}/package.json`);";
        let cases = [
            ("plain", format!("const cli = {{ package: 'tool' }};\n{load}\nload(cli);\n"), false),
            ("string key", format!("const cli = {{ \"package\": 'tool' }};\n{load}\nload(cli);\n"), false),
            ("object literal argument", format!("{load}\nload({{ package: 'tool' }});\n"), false),
            ("spread", format!("const cli = {{ ...{{ package: 'tool' }} }};\n{load}\nload(cli);\n"), true),
            ("computed key", format!("const cli = {{ ['package']: 'tool' }};\n{load}\nload(cli);\n"), true),
            ("duplicate key", format!("const cli = {{ package: 'old', package: 'tool' }};\n{load}\nload(cli);\n"), true),
            ("getter", format!("const cli = {{ get package() {{ return 'tool'; }} }};\n{load}\nload(cli);\n"), true),
            ("alias write", format!("const cli = {{ package: 'tool' }};\nconst alias = cli;\nalias.package = 'old';\n{load}\nload(cli);\n"), true),
            ("escape", format!("const cli = {{ package: 'tool' }};\nmutate(cli);\n{load}\nload(cli);\n"), true),
            ("parameter reassignment", "const load = (options) => { options = { package: 'tool' }; return require.resolve(`${options.package}/package.json`); };\nload({ package: 'tool' });\n".to_owned(), true),
            ("parameter destructuring", "const load = ({ package: name }) => require.resolve(`${name}/package.json`);\nload({ package: 'tool' });\n".to_owned(), true),
            ("conflicting calls", format!("const cli = {{ package: 'tool' }};\nconst other = {{ package: 'other' }};\n{load}\nload(cli);\nload(other);\n"), true),
            ("escaped function", format!("const cli = {{ package: 'tool' }};\n{load}\nmodule.exports.load = load;\nload(cli);\n"), true),
        ];
        for (name, source, rejected) in cases {
            let fs = MemoryFs::new(&[
                ("/app/package.json", r#"{"type":"commonjs"}"#),
                ("/app/main.cjs", &source),
                (
                    "/app/node_modules/tool/package.json",
                    r#"{"name":"tool","version":"1.0.0"}"#,
                ),
                (
                    "/app/node_modules/other/package.json",
                    r#"{"name":"other","version":"1.0.0"}"#,
                ),
            ]);
            let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
            let strict = analysis.warnings.iter().any(|warning| warning.strict);
            assert_eq!(strict, rejected, "{name}: {:?}", analysis.warnings);
            let resolved = analysis
                .data_files
                .iter()
                .any(|path| path.ends_with("tool/package.json"));
            assert_eq!(resolved, !rejected, "{name}: {:?}", analysis.data_files);
        }
    }

    #[test]
    fn a_resolve_only_target_is_still_parsed_when_also_loaded() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "console.log(require.resolve('./tool'));\nrequire('./tool');\n",
            ),
            ("/app/tool", "#!/bin/sh\nset -e\necho never-run\n"),
        ]);
        assert!(matches!(
            analyze(Path::new("/app/main.cjs"), &fs),
            Err(Error::Parse { .. })
        ));
    }

    #[test]
    fn an_extensionless_javascript_module_still_loads() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "console.log(require('./tool'));\n"),
            ("/app/tool", "#!/usr/bin/env node\nmodule.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .files
                .iter()
                .any(|path| path == Path::new("/app/tool")),
            "{:?}",
            analysis.files
        );
    }

    #[test]
    fn a_leading_slash_in_a_joined_asset_stays_under_dirname() {
        let fs = MemoryFs::new(&[
            (
                "/app/nested/main.cjs",
                "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, '/public/style.css'), 'utf8');\n",
            ),
            ("/app/nested/public/style.css", "body {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/nested/main.cjs"), &fs).unwrap();
        assert_eq!(
            analysis.data_files,
            BTreeSet::from([PathBuf::from("/app/nested/public/style.css")])
        );
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn a_resolved_asset_still_resets_at_a_leading_slash() {
        // Control for the join case: `path.resolve` drops the module directory.
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.resolve(__dirname, '/public/style.css'), 'utf8');\n",
            ),
            ("/public/style.css", "body {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert_eq!(
            analysis.data_files,
            BTreeSet::from([PathBuf::from("/public/style.css")])
        );
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn a_concatenated_asset_keeps_its_leading_slash_under_dirname() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "const fs = require('node:fs');\nfs.readFileSync(__dirname + '/data.css', 'utf8');\n",
            ),
            ("/app/data.css", "body {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert_eq!(
            analysis.data_files,
            BTreeSet::from([PathBuf::from("/app/data.css")])
        );
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn a_dynamic_asset_path_is_left_alone() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "const fs = require('node:fs');\nconst path = require('node:path');\nfs.readFileSync(path.join(__dirname, name), 'utf8');\n",
            ),
            ("/app/data.css", "body {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(analysis.data_files.is_empty());
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn records_assets_read_through_literal_calls_of_a_stable_function() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('node:fs');\n\
                 const path = require('node:path');\n\
                 async function asset(name) {\n\
                   return (await fs.promises.readFile(path.resolve(__dirname, name))).toString();\n\
                 }\n\
                 async function watchAsset() { return asset('watch.js'); }\n\
                 const inline = (name) => fs.readFileSync(path.join(__dirname, name));\n\
                 console.log(watchAsset, asset('bespoke.js'), asset(process.argv[2]), inline('inline.css'));\n",
            ),
            ("/app/bespoke.js", "console.log('bespoke');\n"),
            ("/app/watch.js", "console.log('watch');\n"),
            ("/app/inline.css", "a {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert_eq!(
            analysis.data_files,
            BTreeSet::from([
                PathBuf::from("/app/bespoke.js"),
                PathBuf::from("/app/inline.css"),
                PathBuf::from("/app/watch.js")
            ])
        );
    }

    #[test]
    fn does_not_infer_assets_from_a_reassigned_parameter_or_binding() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('node:fs');\n\
                 const path = require('node:path');\n\
                 function read(name) {\n\
                   name = name + '.bak';\n\
                   fs.readFileSync(path.join(__dirname, name));\n\
                 }\n\
                 let suffix = '.css';\n\
                 function theme(name) {\n\
                   fs.readFileSync(path.join(__dirname, name + suffix));\n\
                 }\n\
                 read('watch.js');\n\
                 theme('plain');\n\
                 function mapped(name) {\n\
                   arguments[0] = 'other.css';\n\
                   fs.readFileSync(path.join(__dirname, name));\n\
                 }\n\
                 mapped('plain.css');\n\
                 suffix = '.bak';\n",
            ),
            ("/app/watch.js", "console.log('watch');\n"),
            ("/app/plain.css", "plain {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    }

    #[test]
    fn does_not_infer_assets_from_redeclared_functions_or_parameters() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('node:fs');\n\
                 const path = require('node:path');\n\
                 function read(name) { fs.readFileSync(path.join(__dirname, name + '-one.css')); }\n\
                 function read(name) { fs.readFileSync(path.join(__dirname, name + '-two.css')); }\n\
                 read('dup');\n\
                 function pair(first, first) { fs.readFileSync(path.join(__dirname, first)); }\n\
                 pair('only.css');\n",
            ),
            ("/app/dup-one.css", "a {}\n"),
            ("/app/dup-two.css", "b {}\n"),
            ("/app/only.css", "c {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    }

    #[test]
    fn records_direct_asset_reads_without_a_proven_fs_binding() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const path = require('node:path');\n\
                 async function main() {\n\
                   const fs = await import('node:fs');\n\
                   fs.readFileSync(path.join(__dirname, 'data.txt'), 'utf8');\n\
                 }\n\
                 main();\n\
                 require('node:fs').readFileSync(__dirname + '/inline.txt', 'utf8');\n\
                 const chained = require('node:fs').promises;\n\
                 chained.readFile(path.join(__dirname, 'chained.txt'));\n\
                 const reader = { readFileSync: () => 'x', promises: { readFile: async () => 'x' } };\n\
                 reader.readFileSync(path.join(__dirname, 'reader.txt'));\n\
                 reader.promises.readFile(path.join(__dirname, 'promised.txt'));\n",
            ),
            ("/app/data.txt", "asset-visible\n"),
            ("/app/inline.txt", "inline\n"),
            ("/app/chained.txt", "chained\n"),
            ("/app/reader.txt", "reader\n"),
            ("/app/promised.txt", "promised\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert_eq!(
            analysis.data_files,
            BTreeSet::from([
                PathBuf::from("/app/chained.txt"),
                PathBuf::from("/app/data.txt"),
                PathBuf::from("/app/inline.txt"),
                PathBuf::from("/app/promised.txt"),
                PathBuf::from("/app/reader.txt"),
            ])
        );
    }

    #[test]
    fn does_not_infer_through_unproven_promise_handlers_or_aliased_functions() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('node:fs');\n\
                 const path = require('node:path');\n\
                 const reader = { promises: { readFile: async (name) => name } };\n\
                 function show(name) { return reader.promises.readFile(path.join(__dirname, name)); }\n\
                 show('handler.css');\n\
                 function load(name) { fs.readFileSync(path.join(__dirname, name)); }\n\
                 const loadAlias = load;\n\
                 loadAlias('aliased.css');\n\
                 load('direct.css');\n",
            ),
            ("/app/handler.css", "a {}\n"),
            ("/app/aliased.css", "a {}\n"),
            ("/app/direct.css", "a {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    }

    #[test]
    fn does_not_infer_assets_through_an_exported_function() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.mjs",
                "const fs = require('node:fs');\n\
                 const path = require('node:path');\n\
                 export function read(name) {\n\
                   fs.readFileSync(path.join(__dirname, name));\n\
                 }\n\
                 read('exported.css');\n",
            ),
            ("/app/exported.css", "a {}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(analysis.data_files.is_empty(), "{:?}", analysis.data_files);
    }

    #[test]
    fn a_missing_dependency_undeclared_by_its_package_only_warns() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs","dependencies":{}}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "module.exports = function spawnTerminal() { return require('pty.js'); };\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.warnings.iter().any(|warning| {
                !warning.strict
                    && warning
                        .message
                        .contains("undeclared dependency `pty.js` is missing")
            }),
            "{:?}",
            analysis.warnings
        );
        assert!(
            analysis
                .files
                .contains(&PathBuf::from("/app/node_modules/widget/index.cjs"))
        );
    }

    #[test]
    fn a_top_level_undeclared_missing_dependency_still_fails() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs","dependencies":{}}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "module.exports = require('pty.js');\n",
            ),
        ]);
        assert!(matches!(
            analyze(Path::new("/app/main.cjs"), &fs),
            Err(Error::Resolve { specifier, .. }) if specifier == "pty.js"
        ));
    }

    #[test]
    fn a_declared_missing_dependency_still_fails_a_pack() {
        let fs = MemoryFs::new(&[
            ("/app/main.cjs", "require('widget');\n"),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs","dependencies":{"pty.js":"1.0.0"}}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "module.exports = require('pty.js');\n",
            ),
        ]);
        assert!(matches!(
            analyze(Path::new("/app/main.cjs"), &fs),
            Err(Error::Resolve { specifier, .. }) if specifier == "pty.js"
        ));
    }

    #[test]
    fn package_root_from_require_resolve_records_package_directory() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const path = require('node:path');\nmodule.exports = path.dirname(require.resolve('widget'));\n",
            ),
            (
                "/app/node_modules/widget/package.json",
                r#"{"name":"widget","main":"index.cjs"}"#,
            ),
            (
                "/app/node_modules/widget/index.cjs",
                "module.exports = require('fs').readdirSync(__dirname);\n",
            ),
            (
                "/app/node_modules/widget/examples/demo.cjs",
                "module.exports = 1;\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let root = PathBuf::from("/app/node_modules/widget");
        let filter = &analysis.static_dirs[&root];
        assert!(filter.is_enumerated());
        assert!(filter.accepts(&root.join("index.cjs")));
    }

    #[test]
    fn imported_path_helper_is_evaluated_for_static_reads() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.mjs",
                "import { readFileSync } from 'node:fs';\n\
                 import { join } from 'node:path';\n\
                 import { getExportDir } from './config/config.mjs';\n\
                 const dir = getExportDir();\n\
                 console.log(readFileSync(join(dir, 'template.html'), 'utf8'));\n",
            ),
            (
                "/app/config/config.mjs",
                "import { existsSync } from 'node:fs';\n\
                 import { dirname, join } from 'node:path';\n\
                 import { fileURLToPath } from 'node:url';\n\
                 const __dirname = dirname(fileURLToPath(import.meta.url));\n\
                 export function getExportDir() {\n\
                   const base = join(__dirname, '..');\n\
                   const folder = existsSync(join(base, 'src')) ? 'src' : 'dist';\n\
                   return join(base, folder, 'template');\n\
                 }\n",
            ),
            ("/app/dist/template/template.html", "<h1>template</h1>\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(
            analysis
                .data_files
                .contains(&PathBuf::from("/app/dist/template/template.html")),
            "{:?}",
            analysis.data_files
        );
    }

    #[test]
    fn a_resolve_only_javascript_target_includes_its_dependencies() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "console.log(require.resolve('./runner.cjs'));\n",
            ),
            (
                "/app/runner.cjs",
                "module.exports = require('./helper.cjs');\n",
            ),
            ("/app/helper.cjs", "module.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(analysis.files.contains(&PathBuf::from("/app/runner.cjs")));
        assert!(analysis.files.contains(&PathBuf::from("/app/helper.cjs")));
        assert!(analysis.data_files.is_empty());
    }

    #[test]
    fn records_a_static_directory_scanned_through_dirname() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('node:fs');\nconst dir = __dirname + '/plugins';\nfs.readdirSync(dir);\n",
            ),
            ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let filter = &analysis.static_dirs[Path::new("/app/plugins")];
        assert!(filter.is_enumerated());
        assert!(!filter.accepts(Path::new("/app/plugins/plugin.cjs")));
    }

    #[test]
    fn records_a_static_directory_scanned_through_promises() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('node:fs');\nfs.promises.readdir(__dirname + '/plugins');\n",
            ),
            ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert_eq!(
            analysis.static_dirs,
            BTreeMap::from([(PathBuf::from("/app/plugins"), StaticDir::enumerated())])
        );
    }

    #[test]
    fn enumeration_and_a_computed_load_keep_both_signals() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('node:fs');\nfor (const file of fs.readdirSync(__dirname + '/plugins')) require('./plugins/' + file);\n",
            ),
            ("/app/plugins/plugin.cjs", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let filter = &analysis.static_dirs[Path::new("/app/plugins")];
        assert!(filter.is_enumerated());
        assert!(filter.accepts(Path::new("/app/plugins/plugin.cjs")));
    }

    #[test]
    fn static_directory_roots_keep_the_reach_of_the_importer() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "try { require('./plugins/modules/shared.cjs'); } catch {}\n\
                 try { require('./plugins/scanner.cjs'); } catch {}\n\
                 require('./plugins/required.cjs');\n",
            ),
            (
                "/app/plugins/required.cjs",
                "require('./modules/' + process.argv[2] + '.js');\n",
            ),
            (
                "/app/plugins/scanner.cjs",
                "const name = process.argv[2];\nrequire('./modules/' + name + '.cjs');\n",
            ),
            (
                "/app/plugins/modules/shared.cjs",
                "const path = require('node:path');\n\
                 const name = process.argv[2];\n\
                 require.resolve('./missing.cjs');\n\
                 require(path.join(__dirname, '../extra', name + '.cjs'));\n",
            ),
            ("/app/plugins/modules/required.js", "module.exports = 23;\n"),
            ("/app/plugins/extra/helper.cjs", "module.exports = 42;\n"),
        ]);
        let directories = MemoryDirectories { fs: &fs };
        let analysis = analyze_roots_with_directories(
            Path::new("/app/main.cjs"),
            &[],
            &fs,
            &BTreeSet::new(),
            &[],
            &directories,
        )
        .unwrap();

        assert_eq!(
            analysis.files,
            vec![
                PathBuf::from("/app/main.cjs"),
                PathBuf::from("/app/plugins/extra/helper.cjs"),
                PathBuf::from("/app/plugins/modules/required.js"),
                PathBuf::from("/app/plugins/modules/shared.cjs"),
                PathBuf::from("/app/plugins/required.cjs"),
                PathBuf::from("/app/plugins/scanner.cjs"),
            ]
        );
        assert_eq!(
            analysis.required,
            BTreeSet::from([
                PathBuf::from("/app/main.cjs"),
                PathBuf::from("/app/plugins/modules/required.js"),
                PathBuf::from("/app/plugins/required.cjs"),
            ])
        );
        for path in [
            "/app/plugins/extra/helper.cjs",
            "/app/plugins/modules/shared.cjs",
            "/app/plugins/scanner.cjs",
        ] {
            assert_eq!(
                fs.reads.lock().unwrap().get(Path::new(path)),
                Some(&1),
                "{path} was read more than once"
            );
        }
        let [warning] = analysis.warnings.as_slice() else {
            panic!("expected one warning, got {:?}", analysis.warnings);
        };
        assert!(
            warning
                .message
                .contains("optional dependency `./missing.cjs`"),
            "{}",
            warning.message
        );
    }

    #[test]
    fn a_guarded_computed_import_does_not_add_a_static_directory() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.mjs",
                "try { await import('./plugins/' + process.argv[2] + '.mjs'); } catch {}\n",
            ),
            ("/app/plugins/plugin.mjs", "export default 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(analysis.static_dirs.is_empty());
        assert_eq!(analysis.files, [PathBuf::from("/app/main.mjs")]);
    }

    #[test]
    fn guarded_file_url_import_keeps_bounded_candidates_optional() {
        let fs = MemoryFs::new(&[
            (
                "/app/lib/main.cjs",
                r"const path = require('node:path');
                   const { pathToFileURL } = require('node:url');
                   async function load(name) {
                     let target;
                     try { target = require.resolve(name); }
                     catch { target = path.resolve(__dirname, '../plugins', `${name}.cjs`); }
                     try { return await import(pathToFileURL(target)); } catch {}
                   }
                   load(process.argv[2]);",
            ),
            ("/app/plugins/one.cjs", "require('./missing.cjs');"),
            ("/app/plugins/two.js", "export default 2;"),
        ]);
        let entry = Path::new("/app/lib/main.cjs");
        let analysis = analyze_roots_with_directories(
            entry,
            &[],
            &fs,
            &BTreeSet::new(),
            &[],
            &MemoryDirectories { fs: &fs },
        )
        .unwrap();
        assert!(
            analysis
                .files
                .contains(&PathBuf::from("/app/plugins/one.cjs"))
        );
        assert!(
            !analysis
                .files
                .contains(&PathBuf::from("/app/plugins/two.js"))
        );
        assert_eq!(analysis.required, BTreeSet::from([entry.to_path_buf()]));
        assert!(analysis.warnings.iter().any(|warning| {
            warning
                .message
                .contains("optional dependency `./missing.cjs`")
        }));
    }

    #[test]
    fn a_concatenated_module_load_keeps_its_literal_extension() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const names = ['one'];\nfor (const name of names) require('./lib/formatters/' + name + '.cjs');\n",
            ),
            ("/app/lib/formatters/one.cjs", "module.exports = 1;\n"),
            ("/app/lib/formatters/one.js", "module.exports = 2;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let filter = &analysis.static_dirs[Path::new("/app/lib/formatters")];
        assert!(filter.accepts(Path::new("/app/lib/formatters/one.cjs")));
        assert!(!filter.accepts(Path::new("/app/lib/formatters/one.js")));
    }

    #[test]
    fn a_concatenated_module_load_requires_a_directory_separator() {
        // `'./plugins' + name` can name the sibling `plugins-extra` as easily as
        // a child of `./plugins`, so it does not prove a directory.
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const name = process.argv[2];\nrequire('./plugins' + name);\n",
            ),
            ("/app/plugins/plugin.cjs", "module.exports = 1;\n"),
            ("/app/plugins-extra.cjs", "module.exports = 2;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
    }

    #[test]
    fn a_concatenated_module_load_keeps_a_non_extension_suffix_diagnostic() {
        // `/index.js` selects a path below `./plugins`, not an entry in it, so the
        // suffix cannot turn the directory's files into module roots.
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const name = process.argv[2];\nrequire('./plugins/' + name + '/index.js');\n",
            ),
            ("/app/plugins/one/index.js", "module.exports = 1;\n"),
            ("/app/plugins/unrelated.cjs", "module.exports = 2;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
    }

    #[test]
    fn a_joined_module_load_keeps_a_non_extension_suffix_diagnostic() {
        // The same rule holds when `join` inserts the separators: appending
        // `/index.js` names a path below the directory, not an entry in it.
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const path = require('node:path');\nconst name = process.argv[2];\nrequire(path.join(__dirname, 'plugins', name + '/index.js'));\n",
            ),
            ("/app/plugins/one/index.js", "module.exports = 1;\n"),
            ("/app/plugins/unrelated.cjs", "module.exports = 2;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
    }

    #[test]
    fn a_computed_module_load_records_its_candidate_directory() {
        let fs = MemoryFs::new(&[
            (
                "/app/lib/main.cjs",
                "const path = require('node:path');\n\
                 const { pathToFileURL } = require('node:url');\n\
                 async function load(name) {\n\
                   let formatterPath = path.resolve(process.cwd(), name);\n\
                   formatterPath = path.resolve(__dirname, '../', 'formatters', `${name}.js`);\n\
                   return import(pathToFileURL(formatterPath));\n\
                 }\n\
                 console.log(load);\n",
            ),
            ("/app/formatters/stylish.js", "module.exports = () => '';\n"),
            ("/app/formatters/meta.json", "[]\n"),
        ]);
        let analysis = analyze(Path::new("/app/lib/main.cjs"), &fs).unwrap();
        let filter = &analysis.static_dirs[Path::new("/app/formatters")];
        assert!(filter.accepts(Path::new("/app/formatters/stylish.js")));
        assert!(!filter.accepts(Path::new("/app/formatters/meta.json")));
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn direct_eval_keeps_a_computed_manifest_dynamic() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                r#"const paths = { package: "old" };
                   eval('paths.package = "needed"');
                   require.resolve(`${paths.package}/package.json`);"#,
            ),
            ("/app/node_modules/old/package.json", r#"{"name":"old"}"#),
        ]);
        let result = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(result.data_files.is_empty());
        assert!(result.warnings.iter().any(|warning| warning.strict));
    }

    #[test]
    fn a_bin_selection_does_not_leak_to_another_importer() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                r#"const path = require("node:path");
                   const name = require.resolve("tool/package.json");
                   const pkg = require(name);
                   require(path.resolve(path.dirname(name), pkg.bin.tool));
                   require("./viewer/view.cjs");"#,
            ),
            (
                "/app/node_modules/tool/package.json",
                r#"{"name":"tool","bin":{"tool":"entry.cjs"}}"#,
            ),
            ("/app/node_modules/tool/entry.cjs", "module.exports = 1;"),
            (
                "/app/viewer/view.cjs",
                r#"require.resolve("tool/package.json");"#,
            ),
            (
                "/app/viewer/node_modules/tool/package.json",
                r#"{"name":"tool","bin":{"tool":"entry.cjs"}}"#,
            ),
            (
                "/app/viewer/node_modules/tool/entry.cjs",
                "module.exports = 2;",
            ),
        ]);
        let result = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            result
                .files
                .contains(&PathBuf::from("/app/node_modules/tool/entry.cjs"))
        );
        assert!(
            !result
                .files
                .contains(&PathBuf::from("/app/viewer/node_modules/tool/entry.cjs"))
        );
        assert!(
            result
                .data_files
                .contains(Path::new("/app/viewer/node_modules/tool/package.json"))
        );
    }

    #[test]
    fn follows_a_require_of_a_resolved_constant_path() {
        let fs = MemoryFs::new(&[
            (
                "/app/lib/cli.js",
                "const path = require('node:path');\nconst cliEntry = path.resolve(__dirname, 'cli/entry.js');\nmodule.exports = () => require(cliEntry);\n",
            ),
            ("/app/lib/cli/entry.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/lib/cli.js"), &fs).unwrap();
        assert!(
            analysis
                .files
                .contains(&PathBuf::from("/app/lib/cli/entry.js")),
            "{:?}",
            analysis.files
        );
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[cfg(windows)]
    #[test]
    fn follows_a_require_of_a_resolved_constant_path_on_a_windows_host() {
        let fs = MemoryFs::new(&[
            (
                "C:\\app\\lib\\cli.js",
                "const path = require('node:path');\nconst cliEntry = path.resolve(__dirname, 'cli/entry.js');\nmodule.exports = () => require(cliEntry);\n",
            ),
            ("C:\\app\\lib\\cli\\entry.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("C:\\app\\lib\\cli.js"), &fs).unwrap();
        assert!(
            analysis
                .files
                .contains(&PathBuf::from("C:\\app\\lib\\cli\\entry.js")),
            "{:?}",
            analysis.files
        );
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn a_require_path_resolved_from_the_working_directory_is_left_alone() {
        // Control for the rooted case: `path.resolve('cli/entry.js')` is relative to
        // the process working directory, which packing does not know.
        let fs = MemoryFs::new(&[
            (
                "/app/lib/cli.js",
                "const path = require('node:path');\nrequire(path.resolve('cli/entry.js'));\n",
            ),
            ("/app/lib/cli/entry.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/lib/cli.js"), &fs).unwrap();
        assert!(
            !analysis
                .files
                .contains(&PathBuf::from("/app/lib/cli/entry.js")),
            "{:?}",
            analysis.files
        );
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
    }

    #[test]
    fn a_direct_template_module_load_records_its_candidate_directory() {
        let fs = MemoryFs::new(&[
            (
                "/app/lib/npm.js",
                "const command = process.argv[2];\nmodule.exports = () => require(`./commands/${command}.js`);\n",
            ),
            ("/app/lib/commands/pkg.js", "module.exports = 1;\n"),
            ("/app/lib/commands/README.md", "not a command\n"),
        ]);
        let analysis = analyze(Path::new("/app/lib/npm.js"), &fs).unwrap();
        let filter = &analysis.static_dirs[Path::new("/app/lib/commands")];
        assert!(filter.accepts(Path::new("/app/lib/commands/pkg.js")));
        assert!(!filter.accepts(Path::new("/app/lib/commands/README.md")));
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn a_direct_template_without_a_literal_extension_keeps_its_warning() {
        // Control for the bounded directory: only a literal extension bounds the
        // candidates the template can name.
        let fs = MemoryFs::new(&[
            (
                "/app/lib/npm.js",
                "const command = process.argv[2];\nrequire(`./commands/${command}`);\n",
            ),
            ("/app/lib/commands/pkg.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/lib/npm.js"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
    }

    #[test]
    fn a_resolve_only_direct_template_keeps_its_warning() {
        // `require.resolve` only locates its target, so the candidate directory is
        // not a module subtree to pack.
        let fs = MemoryFs::new(&[
            (
                "/app/lib/npm.js",
                "const command = process.argv[2];\nmodule.exports = require.resolve(`./commands/${command}.js`);\n",
            ),
            ("/app/lib/commands/pkg.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/lib/npm.js"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
    }

    #[test]
    fn a_guarded_direct_template_keeps_its_warning() {
        // A guarded load may be absent at run time; packing the directory as a
        // required include root would promote it to a required subtree.
        let fs = MemoryFs::new(&[
            (
                "/app/lib/npm.js",
                "const command = process.argv[2];\ntry { require(`./commands/${command}.js`); } catch {}\n",
            ),
            ("/app/lib/commands/pkg.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/lib/npm.js"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
    }

    #[test]
    fn a_computed_module_load_without_a_literal_dir_keeps_its_warning() {
        let fs = MemoryFs::new(&[(
            "/app/lib/main.cjs",
            "const path = require('node:path');\n\
             const name = process.argv[2];\n\
             require(path.resolve(process.cwd(), name));\n",
        )]);
        let analysis = analyze(Path::new("/app/lib/main.cjs"), &fs).unwrap();
        assert!(analysis.static_dirs.is_empty());
        assert_eq!(analysis.warnings.len(), 1);
        assert!(analysis.warnings[0].message.contains("non-literal"));
    }

    #[test]
    fn a_dynamic_directory_scan_is_left_alone() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('node:fs');\nfs.readdirSync(__dirname + '/' + process.argv[2]);\n",
            ),
            ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
    }

    #[test]
    fn an_unrelated_readdir_is_left_alone() {
        // Only `fs` enumerates files the payload carries; another object's
        // `readdirSync` returns whatever it likes.
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const scanner = { readdirSync: () => ['plugin.cjs'] };\nscanner.readdirSync(__dirname + '/plugins');\n",
            ),
            ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
    }

    #[test]
    fn an_unrelated_promises_readdir_is_left_alone() {
        // The promise API only counts on the `fs` binding, like `readdirSync`.
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const scanner = { promises: { readdir: () => ['plugin.cjs'] } };\nscanner.promises.readdir(__dirname + '/plugins');\n",
            ),
            ("/app/plugins/plugin.cjs", "module.exports = 42;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.static_dirs.is_empty(),
            "{:?}",
            analysis.static_dirs
        );
    }

    #[test]
    fn detects_websocket_global() {
        let fs = MemoryFs::new(&[("/app/main.js", "new WebSocket('ws://127.0.0.1:1');\n")]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let capabilities = capabilities(&analysis);
        for name in [
            "fetch", "http", "net", "tls", "crypto", "buffer", "stream", "zlib",
        ] {
            assert!(
                capabilities.iter().any(|capability| capability == name),
                "missing {name}: {capabilities:?}"
            );
        }
    }

    #[test]
    fn follows_esbuild_require_wrapper() {
        let source = include_str!("../../../tests/esbuild/require-wrapper.mjs");
        let fs = MemoryFs::new(&[("/app/main.mjs", source)]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
        assert!(analysis.builtins.contains_key("tty"));
        assert!(analysis.builtins.contains_key("constants"));
    }

    #[test]
    fn follows_split_esbuild_require_for_builtin_calls_only() {
        let fs = MemoryFs::new(&[
            (
                "/app/chunks/shim.mjs",
                "import { createRequire } from 'node:module';
                 const require = createRequire(import.meta.url);
                 var r = (x => typeof require < 'u' ? require : x)(null);
                 export { r };
                 export { r as identity } from './identity.mjs';",
            ),
            ("/app/chunks/identity.mjs", "export const r = x => x;"),
            (
                "/app/main.mjs",
                "import { r as load, identity } from './chunks/shim.mjs';
                 load('constants');
                 identity('os');
                 function run(load) { return load('tty'); }
                 run(x => x);",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        assert!(analysis.builtins.contains_key("constants"));
        assert!(!analysis.builtins.contains_key("tty"));
        assert!(!analysis.builtins.contains_key("os"));
    }

    #[test]
    fn follows_type_script_umd_factory_requires() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "(function (factory) {\n\
                   if (typeof module === 'object' && typeof module.exports === 'object') {\n\
                     var v = factory(require, exports);\n\
                     if (v !== undefined) module.exports = v;\n\
                   } else if (typeof define === 'function' && define.amd) {\n\
                     define(['require', 'exports', './impl/format', './impl/edit'], factory);\n\
                   }\n\
                 })(function (require, exports) {\n\
                   'use strict';\n\
                   Object.defineProperty(exports, '__esModule', { value: true });\n\
                   const formatter = require('./impl/format');\n\
                   const edit = require('./impl/edit');\n\
                   exports.format = formatter.format;\n\
                   exports.edit = edit;\n\
                 });\n",
            ),
            (
                "/app/impl/format.js",
                "exports.format = (value) => value;\n",
            ),
            ("/app/impl/edit.js", "exports.edit = () => {};\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        for path in ["/app/impl/format.js", "/app/impl/edit.js"] {
            let path = PathBuf::from(path);
            assert!(
                analysis.files.contains(&path) && analysis.required.contains(&path),
                "missing {path:?}: {analysis:?}"
            );
        }
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn a_umd_factory_require_parameter_must_receive_the_real_require() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.js",
                "(function (factory) {\n\
                   if (typeof module === 'object') module.exports = factory(function () {});\n\
                 })(function (require) {\n\
                   module.exports = require('./only-if-real.cjs');\n\
                 });\n",
            ),
            ("/app/only-if-real.cjs", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            !analysis
                .files
                .contains(&PathBuf::from("/app/only-if-real.cjs"))
        );
    }

    #[test]
    fn follows_require_aliases_and_minified_wrappers() {
        let cases = [
            ("const load = require;\nload('node:tty');\n", "tty"),
            (
                "function startup() { r.resolve('constants'); } var r = (e => typeof require < 'u' ? require : e)(null); startup();",
                "constants",
            ),
            (
                "var r = (function(e) { return typeof require < 'u' ? require : e; })(null); r('tty');",
                "tty",
            ),
        ];
        for (source, expected) in cases {
            let fs = MemoryFs::new(&[("/app/main.js", source)]);
            let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
            let capabilities = capabilities(&analysis);
            assert!(
                capabilities.iter().any(|capability| capability == expected),
                "{source} did not pull {expected}: {capabilities:?}"
            );
        }
    }

    /// Analyze `/app/main.mjs` against the files the direct-load cases name: the
    /// literal `cli-runtime.js` target, a lookalike helper module, and another base.
    fn analyze_importer(source: &str) -> Analysis {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", source),
            (
                "/app/helper.js",
                "module.exports.createRequire = () => () => {};\n",
            ),
            ("/app/other.js", ""),
            ("/app/cli-runtime.js", "module.exports = 1;\n"),
        ]);
        analyze(Path::new("/app/main.mjs"), &fs).unwrap()
    }

    fn followed(analysis: &Analysis) -> bool {
        analysis
            .files
            .contains(&PathBuf::from("/app/cli-runtime.js"))
    }

    #[test]
    fn follows_only_a_proven_direct_create_require_of_the_importer() {
        // The named import, an import alias, and a module that also binds a
        // require from the same import.
        for source in [
            "import { createRequire } from 'node:module';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
            "import { createRequire as cr } from 'module';\ncr(import.meta.url)('./cli-runtime.js');\n",
            "import { createRequire } from 'node:module';\nconst bound = createRequire(import.meta.url);\nconsole.log(bound);\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        ] {
            let analysis = analyze_importer(source);
            assert!(
                followed(&analysis) && analysis.warnings.is_empty(),
                "{source}: {analysis:?}"
            );
        }
        // A local helper, shadowed binding, local re-export, another base, or a
        // computed member is not the named import.
        for source in [
            "function createRequire(name) { return require; }\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
            "import { createRequire } from 'node:module';\nfunction wrap(createRequire) { createRequire(import.meta.url)('./cli-runtime.js'); }\nwrap(() => () => {});\n",
            "import { createRequire } from './helper.js';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
            "import { createRequire } from 'node:module';\ncreateRequire('/app/other.js')('./cli-runtime.js');\n",
            "import { createRequire } from 'node:module';\ncreateRequire(import.meta['url'])('./cli-runtime.js');\n",
        ] {
            assert!(!followed(&analyze_importer(source)), "{source}");
        }
    }

    #[test]
    fn a_changed_importer_url_is_not_followed() {
        // A write or an escape makes every `import.meta.url` read unproven.
        for source in [
            "import { createRequire } from 'node:module';\nimport.meta.url = '/app/other.js';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
            "import { createRequire } from 'node:module';\nconst meta = import.meta;\nmeta.url = '/app/other.js';\ncreateRequire(import.meta.url)('./cli-runtime.js');\n",
        ] {
            let analysis = analyze_importer(source);
            assert!(
                !followed(&analysis)
                    && analysis.warnings.iter().any(|warning| warning.strict
                        && warning.message.contains("changed URL")
                        && warning.message.contains("--include")),
                "{source}: {analysis:?}"
            );
        }
    }

    #[test]
    fn a_computed_direct_create_require_is_a_strict_warning() {
        let analysis = analyze_importer(
            "import { createRequire } from 'node:module';\ncreateRequire(import.meta.url)(process.argv[2]);\n",
        );
        let [warning] = analysis.warnings.as_slice() else {
            panic!("expected one warning, got {:?}", analysis.warnings);
        };
        assert!(
            warning.strict
                && warning
                    .message
                    .contains("`createRequire(import.meta.url)(...)`")
                && warning.message.contains("--include"),
            "{}",
            warning.message
        );
    }

    #[test]
    fn a_local_require_lookalike_is_not_a_loader() {
        for source in [
            "function __require(specifier) { return specifier; }\n__require('node:tty');\n",
            "const __require = (specifier) => [require, specifier]; __require('node:tty');",
            "const __require = require; (__require => __require('node:tty'))(x => x);",
            "function wrap(require) { const load = require; load('node:tty'); } wrap(x => x);",
            "function wrap(require) { const load = (e => typeof require !== 'undefined' ? require : e)(null); load('node:tty'); } wrap(x => x);",
            "let __require = require; __require = x => x; __require('node:tty');",
        ] {
            let fs = MemoryFs::new(&[("/app/main.js", source)]);
            let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
            assert!(
                !analysis.builtins.contains_key("tty"),
                "{source} pulled tty: {:?}",
                analysis.builtins
            );
        }
    }

    #[test]
    fn warns_about_dynamic_wrapper_requests() {
        let source = "var load = (e => typeof require !== 'undefined' ? require : e)(null); load(process.argv[2]);";
        let fs = MemoryFs::new(&[("/app/main.cjs", source)]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let [warning] = analysis.warnings.as_slice() else {
            panic!("expected one warning, got {:?}", analysis.warnings);
        };
        assert!(warning.strict);
        assert!(warning.message.contains("`load(...)`"));
        assert!(warning.message.contains("`--with <module>`"));
    }

    #[test]
    fn detects_fetch_globals() {
        let cases = [
            "fetch('http://127.0.0.1/');\n",
            "globalThis.fetch('http://127.0.0.1/');\n",
            "new Headers();\n",
            "new Request('http://127.0.0.1/');\n",
            "new Response(null);\n",
            "new FormData();\n",
            "Response.json({});\n",
            "globalThis.Response.redirect('/x');\n",
            "const request = fetch;\nrequest('http://127.0.0.1/');\n",
            "const Socket = WebSocket;\nconsole.log(Socket.name);\n",
            "const { fetch: request } = globalThis;\nrequest('http://127.0.0.1/');\n",
        ];
        for source in cases {
            let fs = MemoryFs::new(&[("/app/main.js", source)]);
            let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
            let capabilities = capabilities(&analysis);
            for name in [
                "fetch", "http", "net", "tls", "crypto", "buffer", "stream", "zlib",
            ] {
                assert!(
                    capabilities.iter().any(|capability| capability == name),
                    "{source} did not pull {name}: {capabilities:?}"
                );
            }
            for name in ["http2", "sqlite"] {
                assert!(
                    !capabilities.iter().any(|capability| capability == name),
                    "{source} pulled {name}: {capabilities:?}"
                );
            }
        }
    }

    #[test]
    fn fetch_selects_the_capability_and_its_closure() {
        let fs = MemoryFs::new(&[("/app/main.js", "fetch('http://127.0.0.1/');\n")]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.builtins.contains_key("thinpack/internal/undici"),
            "missing the fetch marker: {:?}",
            analysis.builtins
        );
        // `http2` and `sqlite` stay out: undici guards both, so a fetch app must pack
        // without them (and `--without http2`/`--without sqlite` must keep working).
        for builtin in ["http2", "sqlite"] {
            assert!(
                !analysis.builtins.contains_key(builtin),
                "pulled {builtin}: {:?}",
                analysis.builtins
            );
        }
        let capabilities = capabilities(&analysis);
        assert_eq!(capabilities.len(), 21);
        assert!(capabilities.iter().any(|name| name == "fetch"));
        assert!(capabilities.iter().any(|name| name == "timers"));
    }

    #[test]
    fn an_http_only_app_does_not_pull_fetch() {
        let fs = MemoryFs::new(&[(
            "/app/main.js",
            "const http = require('node:http');\nhttp.createServer();\n",
        )]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        let capabilities = capabilities(&analysis);
        assert!(capabilities.iter().any(|name| name == "http"));
        assert!(!capabilities.iter().any(|name| name == "fetch"));
        assert!(
            !analysis.builtins.contains_key("thinpack/internal/undici"),
            "HTTP pulled Undici: {:?}",
            analysis.builtins
        );
    }

    #[test]
    fn shadowed_fetch_globals_do_not_pull_fetch() {
        let cases = [
            "function fetch() { return 1; }\nfetch();\n",
            "const fetch = () => 1;\nfetch();\n",
            "function connect(WebSocket) { return new WebSocket(); }\nconnect(class {});\n",
            "class Response {};\nnew Response();\n",
            "const globalThis = { fetch() { return 1; } };\nglobalThis.fetch();\n",
            "const globalThis = { fetch: 1 };\nconst { fetch } = globalThis;\nconsole.log(fetch);\n",
        ];
        for source in cases {
            let fs = MemoryFs::new(&[("/app/main.js", source)]);
            let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
            let capabilities = capabilities(&analysis);
            assert!(
                !capabilities.iter().any(|name| name == "fetch"),
                "{source} pulled fetch: {capabilities:?}"
            );
        }
    }

    #[test]
    fn report_error_pulls_no_builtin() {
        let fs = MemoryFs::new(&[("/app/main.js", "reportError(new Error('x'));\n")]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(analysis.builtins.is_empty(), "{:?}", analysis.builtins);
    }

    #[test]
    fn detects_builtins_fetched_by_process_get_builtin_module() {
        let fs = MemoryFs::new(&[(
            "/app/main.js",
            "const sea = process.getBuiltinModule('node:sea');\n",
        )]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.builtins.contains_key("sea"),
            "{:?}",
            analysis.builtins
        );
    }

    #[test]
    fn optional_builtin_is_required_outside_try() {
        let probed =
            MemoryFs::new(&[("/app/main.js", "try { require('node:http2'); } catch {}\n")]);
        let analysis = analyze(Path::new("/app/main.js"), &probed).unwrap();
        assert!(!analysis.builtins.contains_key("http2"));
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.message.contains("optional builtin"))
        );

        let required = MemoryFs::new(&[("/app/main.js", "require('node:http2');\n")]);
        let analysis = analyze(Path::new("/app/main.js"), &required).unwrap();
        assert!(analysis.builtins.contains_key("http2"));
    }

    #[test]
    fn rejects_unknown_builtins() {
        let fs = MemoryFs::new(&[("/app/main.js", "require('node:nope');\n")]);
        let error = analyze(Path::new("/app/main.js"), &fs).unwrap_err();
        assert!(matches!(error, Error::UnknownBuiltin { .. }));
    }

    #[test]
    fn selects_repl_with_or_without_the_node_prefix() {
        let fs = MemoryFs::new(&[(
            "/app/main.js",
            "const repl = require('repl');\nrequire('node:repl');\n",
        )]);
        let analysis = analyze(Path::new("/app/main.js"), &fs).unwrap();
        assert!(
            analysis.builtins.contains_key("repl"),
            "{:?}",
            analysis.builtins
        );
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn bare_unsupported_node_builtins_are_not_reported_as_missing_packages() {
        let fs = MemoryFs::new(&[("/app/main.js", "require('wasi');\n")]);
        let error = analyze(Path::new("/app/main.js"), &fs).unwrap_err();
        assert!(
            matches!(&error, Error::UnknownBuiltin { specifier, .. } if specifier == "wasi"),
            "{error:?}"
        );
        let message = error.to_string();
        assert!(
            message.contains("unsupported Node.js builtin `wasi`"),
            "{message}"
        );
        assert!(!message.contains("--allow-missing"), "{message}");

        let guarded = MemoryFs::new(&[("/app/main.js", "try { require('wasi'); } catch {}\n")]);
        let analysis = analyze(Path::new("/app/main.js"), &guarded).unwrap();
        assert!(!analysis.builtins.contains_key("wasi"));
        assert!(
            analysis.warnings.iter().any(|warning| !warning.strict
                && warning
                    .message
                    .contains("unsupported Node.js builtin `wasi`")),
            "{:?}",
            analysis.warnings
        );
    }

    /// Analyze `/app/main.mjs` with a worker that imports a helper.
    fn analyze_worker(source: &str) -> Analysis {
        let fs = MemoryFs::new(&[
            ("/app/main.mjs", source),
            (
                "/app/worker.mjs",
                "import { helper } from './helper.mjs';\nexport const value = helper;\n",
            ),
            ("/app/helper.mjs", "export const helper = 1;\n"),
            (
                "/app/lookalike.mjs",
                "export function Worker() {}\nexport class URL {}\n",
            ),
        ]);
        analyze(Path::new("/app/main.mjs"), &fs).unwrap()
    }

    fn worker_followed(analysis: &Analysis) -> bool {
        ["/app/worker.mjs", "/app/helper.mjs"].iter().all(|path| {
            let path = PathBuf::from(path);
            analysis.files.contains(&path) && analysis.required.contains(&path)
        })
    }

    #[test]
    fn a_named_worker_url_follows_the_worker_and_its_imports() {
        for source in [
            "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
            "import { Worker as W } from 'worker_threads';\nimport { URL as U } from 'url';\nnew W(new U(`./sub/../worker.mjs`, import.meta.url), { eval: false, type: 'module' });\n",
        ] {
            let analysis = analyze_worker(source);
            assert!(
                worker_followed(&analysis) && analysis.warnings.is_empty(),
                "{source}: {analysis:?}"
            );
        }
    }

    #[test]
    fn a_writable_url_or_an_unproved_worker_is_not_followed() {
        for source in [
            // The overridden global URL returns the already packed main module,
            // not the literal path. `globalThis.URL` is writable, so a bare
            // `URL` proves nothing.
            "import { Worker } from 'node:worker_threads';\nconst OriginalURL = globalThis.URL;\nglobalThis.URL = function (_, base) { return new OriginalURL(base); };\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
            "import { Worker } from 'node:worker_threads';\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
            "import { Worker } from 'node:worker_threads';\nimport { URL } from './lookalike.mjs';\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
            "import { URL } from 'node:url';\nconst { Worker } = require('worker_threads');\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
            "import * as workerThreads from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew workerThreads.Worker(new URL('./worker.mjs', import.meta.url));\n",
            "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew Worker('./worker.mjs');\n",
            "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew Worker(new URL('./worker.mjs', '/app/lookalike.mjs'));\n",
            "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nnew Worker(new URL('./worker.mjs'));\n",
        ] {
            let analysis = analyze_worker(source);
            assert!(!worker_followed(&analysis), "{source}: {analysis:?}");
            assert!(
                analysis.warnings.is_empty(),
                "{source}: {:?}",
                analysis.warnings
            );
        }
    }

    #[test]
    fn a_worker_path_returned_by_a_this_method_is_followed() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.mjs",
                "import { dirname, extname } from 'node:path';\nimport { Worker } from 'node:worker_threads';\nclass Service {\n  getWorkerPath() {\n    const actualFilePath = import.meta.url;\n    const dirPath = dirname(actualFilePath);\n    const extension = extname(actualFilePath);\n    const workerName = 'files.worker';\n    return new URL(`${dirPath}/${workerName}${extension}`);\n  }\n  start() { new Worker(this.getWorkerPath()); }\n}\nnew Service().start();\n",
            ),
            (
                "/app/files.worker.mjs",
                "import { helper } from './worker-helper.mjs';\nexport const worker = helper;\n",
            ),
            ("/app/worker-helper.mjs", "export const helper = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        for path in ["/app/files.worker.mjs", "/app/worker-helper.mjs"] {
            let path = PathBuf::from(path);
            assert!(analysis.files.contains(&path), "{analysis:?}");
            assert!(analysis.required.contains(&path), "{analysis:?}");
        }
    }

    #[test]
    fn a_worker_path_computed_for_worker_threads_is_a_module() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const path = require('path');\nconst workerThreads = require('worker_threads');\nconst options = { workerScriptPath: path.join(__dirname, 'worker.js') };\nnew workerThreads.Worker(options.workerScriptPath, { eval: false });\n",
            ),
            (
                "/app/worker.js",
                "const helper = require('./worker-helper.js');\nconsole.log(helper);\n",
            ),
            ("/app/worker-helper.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        for path in ["/app/worker.js", "/app/worker-helper.js"] {
            let path = PathBuf::from(path);
            assert!(analysis.files.contains(&path), "{analysis:?}");
            assert!(analysis.required.contains(&path), "{analysis:?}");
        }

        let without_worker_threads = MemoryFs::new(&[(
            "/app/main.cjs",
            "const path = require('path');\nconst options = { workerScriptPath: path.join(__dirname, 'worker.js') };\nconsole.log(options);\n",
        )]);
        let analysis = analyze(Path::new("/app/main.cjs"), &without_worker_threads).unwrap();
        assert!(
            !analysis
                .files
                .iter()
                .any(|path| path == Path::new("/app/worker.js"))
        );
    }

    #[test]
    fn a_module_specifier_passed_through_a_same_file_call_is_followed() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "function load(module) { return require(module); }\nload('./plugin.js');\n",
            ),
            ("/app/plugin.js", "require('./plugin-helper.js');\n"),
            ("/app/plugin-helper.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        for path in ["/app/plugin.js", "/app/plugin-helper.js"] {
            assert!(
                analysis
                    .files
                    .iter()
                    .any(|candidate| candidate == Path::new(path)),
                "{path}: {analysis:?}"
            );
        }
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);

        let class = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "class Loader {\n  load(module) { return require(module); }\n  run() { return this.load('./plugin.js'); }\n}\nnew Loader().run();\n",
            ),
            ("/app/plugin.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &class).unwrap();
        assert!(
            analysis
                .files
                .iter()
                .any(|path| path == Path::new("/app/plugin.js"))
        );
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    }

    #[test]
    fn an_escaping_wrapper_keeps_the_diagnostic() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "function load(module) { return require(module); }\nmodule.exports = load;\nload('./plugin.js');\n",
            ),
            ("/app/plugin.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .files
                .iter()
                .any(|path| path == Path::new("/app/plugin.js")),
            "{analysis:?}"
        );
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.strict && warning.message.contains("`require(...)`")),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn a_direct_worker_path_is_a_module() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const path = require('path');\nconst workerThreads = require('worker_threads');\nnew workerThreads.Worker(path.join(__dirname, 'worker.js'));\n",
            ),
            ("/app/worker.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .files
                .iter()
                .any(|path| path == Path::new("/app/worker.js")),
            "{analysis:?}"
        );
    }

    #[test]
    fn a_lazy_worker_namespace_wrapper_is_followed() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const path = require('path');\nfunction _worker_threads() {\n  const data = require('worker_threads');\n  _worker_threads = function () { return data; };\n  return data;\n}\nnew (_worker_threads().Worker)(path.resolve(__dirname, './thread-child.js'));\n",
            ),
            ("/app/thread-child.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .files
                .iter()
                .any(|path| path == Path::new("/app/thread-child.js")),
            "{analysis:?}"
        );
    }

    #[test]
    fn an_unrelated_worker_class_is_not_a_worker_thread() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const path = require('path');\nrequire('worker_threads');\nclass Worker { constructor(script) { this.script = script; } }\nnew Worker(path.join(__dirname, 'not-a-worker.js'));\n",
            ),
            ("/app/not-a-worker.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .files
                .iter()
                .all(|path| path != Path::new("/app/not-a-worker.js")),
            "{analysis:?}"
        );
    }

    #[test]
    fn a_missing_constant_path_does_not_fail_the_pack() {
        let fs = MemoryFs::new(&[(
            "/app/main.cjs",
            "const path = require('path');\nconst constants = { entry: './missing.js' };\nrequire(path.join(__dirname, constants.entry));\n",
        )]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .files
                .iter()
                .all(|path| path != Path::new("/app/missing.js")),
            "{analysis:?}"
        );
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.strict && warning.message.contains("`require(...)`")),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn direct_eval_does_not_approve_a_constant_asset() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('fs');\nconst path = require('path');\nconst opts = { BANNER: './lib/motd' };\neval(\"opts.BANNER = './lib/evil'\");\nfs.readFileSync(path.join(__dirname, opts.BANNER));\n",
            ),
            ("/app/lib/motd", "banner\n"),
            ("/app/lib/evil", "evil\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            !analysis.data_files.contains(Path::new("/app/lib/motd")),
            "{analysis:?}"
        );
    }

    #[test]
    fn an_existing_dependency_manifest_is_still_required() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const pkg = require('dep/package.json');\nconsole.log(pkg.version);\n",
            ),
            (
                "/app/node_modules/dep/package.json",
                "{\"name\":\"dep\",\"version\":\"1.0.0\"}\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .files
                .contains(&PathBuf::from("/app/node_modules/dep/package.json")),
            "{analysis:?}"
        );
    }

    #[test]
    fn a_global_capability_does_not_arm_the_worker_rule() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const path = require('path');\nconst options = { workerScriptPath: path.join(__dirname, 'worker.js') };\nfetch('http://127.0.0.1/');\nconsole.log(options);\n",
            ),
            ("/app/worker.js", "module.exports = 1;\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .files
                .iter()
                .all(|path| path != Path::new("/app/worker.js")),
            "{analysis:?}"
        );
    }

    #[test]
    fn a_specifier_read_from_a_plain_object_is_followed() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const defaults = { testEnvironment: 'jest-environment-node', description: 'The test environment to use' };\nmodule.exports = defaults;\nrequire.resolve(defaults.testEnvironment);\n",
            ),
            (
                "/app/node_modules/jest-environment-node/package.json",
                "{\"name\":\"jest-environment-node\",\"main\":\"build/index.js\"}\n",
            ),
            (
                "/app/node_modules/jest-environment-node/build/index.js",
                "module.exports = 1;\n",
            ),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        let entry = PathBuf::from("/app/node_modules/jest-environment-node/build/index.js");
        // A resolved JavaScript module can be loaded later (Jest loads its runner
        // and environment this way), so its dependency graph joins the payload.
        assert!(analysis.files.contains(&entry), "{analysis:?}");
        assert!(!analysis.data_files.contains(&entry), "{analysis:?}");
        assert!(
            !analysis
                .files
                .iter()
                .chain(&analysis.data_files)
                .any(|path| path.ends_with("jest-environment-node")),
            "{analysis:?}"
        );
    }

    #[test]
    fn a_path_read_from_a_plain_object_is_an_asset() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('fs');\nconst path = require('path');\nconst constants = { BANNER: './lib/motd' };\nfs.readFileSync(path.join(__dirname, constants.BANNER));\n",
            ),
            ("/app/lib/motd", "banner\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.data_files.contains(Path::new("/app/lib/motd")),
            "{analysis:?}"
        );
    }

    #[test]
    fn a_path_read_from_a_relative_dependency_constant_is_an_asset() {
        let fs = MemoryFs::new(&[
            (
                "/app/main.cjs",
                "const fs = require('fs');\nconst path = require('path');\nconst options = require('./options.js');\nfs.readFileSync(path.join(__dirname, options.BANNER));\n",
            ),
            (
                "/app/options.js",
                "module.exports = { BANNER: './lib/motd' };\n",
            ),
            ("/app/lib/motd", "banner\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis.data_files.contains(Path::new("/app/lib/motd")),
            "{analysis:?}"
        );
    }

    #[test]
    fn shared_constants_reuse_sources_for_analysis_and_payload() {
        let importer = "import { readFileSync } from 'node:fs';\n\
                        import { join } from 'node:path';\n\
                        import { text } from './options.ts';\n\
                        import { json } from './options.js';\n\
                        readFileSync(join(__dirname, text.TXT));\n\
                        readFileSync(join(__dirname, json.JSON));\n";
        let fs = MemoryFs::new(&[
            ("/app/package.json", "{}\n"),
            (
                "/app/main.mjs",
                "import './a.mjs';\nimport './b.mjs';\nimport './options.js';\n",
            ),
            ("/app/a.mjs", importer),
            ("/app/b.mjs", importer),
            (
                "/app/options.ts",
                "export const text: object = { TXT: 'data.txt' };\n",
            ),
            (
                "/app/options.js",
                "export const json = { JSON: 'data.json' };\n",
            ),
            ("/app/data.txt", "text\n"),
            ("/app/data.json", "{}\n"),
        ]);
        let analysis = analyze(Path::new("/app/main.mjs"), &fs).unwrap();
        let files = analysis
            .payload_files(Path::new("/app"), &fs, |_| {})
            .unwrap();
        let source = |path| &files.iter().find(|file| file.path == path).unwrap().source;
        assert!(matches!(
            source("/app/package.json"),
            PayloadSource::Bytes(b"{}\n")
        ));
        assert!(
            matches!(source("/app/a.mjs"), PayloadSource::Bytes(bytes) if *bytes == importer.as_bytes())
        );
        assert!(
            matches!(source("/app/options.ts"), PayloadSource::JavaScript(js) if !js.contains(": object"))
        );
        assert!(matches!(source("/app/options.js"), PayloadSource::Bytes(_)));
        assert!(matches!(source("/app/data.txt"), PayloadSource::Host(_)));
        assert!(matches!(source("/app/data.json"), PayloadSource::Host(_)));
        for path in ["/app/options.ts", "/app/options.js", "/app/package.json"] {
            assert_eq!(
                fs.reads.lock().unwrap().get(Path::new(path)),
                Some(&1),
                "{path}"
            );
        }
        for path in ["/app/options.ts", "/app/options.js"] {
            assert_eq!(
                fs.format_checks.lock().unwrap().get(Path::new(path)),
                Some(&1),
                "{path}"
            );
        }
    }

    #[test]
    fn a_dynamic_call_keeps_the_parameter_diagnostic() {
        let fs = MemoryFs::new(&[(
            "/app/main.cjs",
            "function load(module) { return require(module); }\nload(process.argv[2]);\n",
        )]);
        let analysis = analyze(Path::new("/app/main.cjs"), &fs).unwrap();
        assert!(
            analysis
                .warnings
                .iter()
                .any(|warning| warning.strict && warning.message.contains("`require(...)`")),
            "{:?}",
            analysis.warnings
        );
    }

    #[test]
    fn worker_options_must_leave_the_target_a_filename() {
        let prefix = "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nconst options = { eval: true };\n";
        for source in [
            "{ eval: true }",
            "{ type: 'module', ...options }",
            "{ ['eval']: false }",
            "{ get eval() { return false; } }",
            "{ __proto__: { eval: true } }",
            "{ eval: 0 }",
            "options",
            "true",
        ] {
            let analysis = analyze_worker(&format!(
                "{prefix}new Worker(new URL('./worker.mjs', import.meta.url), {source});\n"
            ));
            assert!(!worker_followed(&analysis), "{source}: {analysis:?}");
        }
        for source in [
            "{}",
            "{ eval: false }",
            "{ eval: false, type: 'module' }",
            "{ workerData: { count: 1 } }",
        ] {
            let analysis = analyze_worker(&format!(
                "{prefix}new Worker(new URL('./worker.mjs', import.meta.url), {source});\n"
            ));
            assert!(worker_followed(&analysis), "{source}: {analysis:?}");
        }
    }

    #[test]
    fn a_rewritten_importer_url_leaves_no_worker_proof() {
        for source in [
            "import.meta.url = '/app/lookalike.mjs';",
            "const meta = import.meta;\nmeta.url = '/app/lookalike.mjs';",
        ] {
            let analysis = analyze_worker(&format!(
                "import {{ Worker }} from 'node:worker_threads';\nimport {{ URL }} from 'node:url';\n{source}\nnew Worker(new URL('./worker.mjs', import.meta.url));\n"
            ));
            assert!(!worker_followed(&analysis), "{source}: {analysis:?}");
            assert!(analysis.warnings.is_empty(), "{source}: {analysis:?}");
        }
        // A copy into an argument is not a write.
        let analysis = analyze_worker(
            "import { Worker } from 'node:worker_threads';\nimport { URL } from 'node:url';\nimport { fileURLToPath } from 'node:url';\nconsole.log(fileURLToPath(import.meta.url));\nnew Worker(new URL('./worker.mjs', import.meta.url));\n",
        );
        assert!(worker_followed(&analysis), "{analysis:?}");
    }

    fn add_fixture_file(
        files: &mut Vec<(String, String)>,
        path: impl Into<String>,
        source: impl Into<String>,
    ) {
        files.push((path.into(), source.into()));
    }

    fn add_tree_wave_files(files: &mut Vec<(String, String)>) {
        for index in 0..31 {
            let mut source = format!(
                "export const declaration = 'types-{index:02}.d.ts';\nexport const value = {index};\n"
            );
            for child in [index * 2 + 1, index * 2 + 2] {
                if child < 31 {
                    writeln!(
                        source,
                        "export {{ value as child_{child} }} from './w{child:02}.mjs';"
                    )
                    .expect("writing to a String cannot fail");
                }
            }
            add_fixture_file(files, format!("/app/tree/w{index:02}.mjs"), source);
            add_fixture_file(
                files,
                format!("/app/tree/types-{index:02}.d.ts"),
                format!("export interface Tree{index} {{}}\n"),
            );
        }
    }

    fn add_multi_tier_files(files: &mut Vec<(String, String)>) {
        for (path, source) in [
            (
                "/app/tier1/entry.mjs",
                "import './direct.cjs';\nimport './globals.cjs';\nimport './shadow.cjs';\nawait import('./dynamic.cjs');\nexport const tier = 1;\n",
            ),
            (
                "/app/tier1/direct.cjs",
                "const path = require('node:path');\nprocess.getBuiltinModule('node:os');\nrequire('./direct-leaf.cjs');\nmodule.exports = path.sep;\n",
            ),
            (
                "/app/tier1/direct-leaf.cjs",
                "require('node:events');\nmodule.exports = 1;\n",
            ),
            (
                "/app/tier1/globals.cjs",
                "Buffer.from('x');\ncrypto.randomUUID();\nmodule.exports = 1;\n",
            ),
            (
                "/app/tier1/shadow.cjs",
                "function local(require, crypto) { return [require('./must-not-follow.cjs'), crypto.randomBytes(1)]; }\nlocal(() => {}, {});\nmodule.exports = 1;\n",
            ),
            (
                "/app/tier1/dynamic.cjs",
                "module.exports = import('./dynamic-leaf.cjs');\n",
            ),
            ("/app/tier1/dynamic-leaf.cjs", "module.exports = 1;\n"),
            (
                "/app/tier2/alias.cjs",
                "const r = require;\nr('./alias-target.cjs');\nmodule.exports = 1;\n",
            ),
            ("/app/tier2/alias-target.cjs", "module.exports = 1;\n"),
            (
                "/app/tier2/read-assets.cjs",
                "const fs = require('node:fs');\nconst path = require('node:path');\nconst cfg = require('./config.cjs');\nfs.readFileSync(path.join(__dirname, cfg.REL), 'utf8');\nmodule.exports = 1;\n",
            ),
            (
                "/app/tier2/config.cjs",
                "module.exports = { REL: 'assets/from-constants.txt' };\n",
            ),
            (
                "/app/tier2/assets/from-constants.txt",
                "asset through a cross-file constant\n",
            ),
            (
                "/app/tier2/cycle-a.cjs",
                "module.exports = require('./cycle-b.cjs');\n",
            ),
            (
                "/app/tier2/cycle-b.cjs",
                "module.exports = require('./cycle-a.cjs');\n",
            ),
            (
                "/app/tier2/worker-launcher.cjs",
                "const path = require('node:path');\nconst workerThreads = require('node:worker_threads');\nnew workerThreads.Worker(path.join(__dirname, 'worker.js'));\nmodule.exports = 1;\n",
            ),
            (
                "/app/tier2/worker.js",
                "import './worker-helper.mjs';\nexport const worker = true;\n",
            ),
            ("/app/tier2/worker-helper.mjs", "export const helper = 1;\n"),
            (
                "/app/tier2/types.ts",
                "import { helper } from './typed.mts';\nexport const typed: number = helper;\n",
            ),
            ("/app/tier2/typed.mts", "export const helper: number = 7;\n"),
            ("/app/loose/package.json", "{}\n"),
            ("/app/loose/entry.js", "export const detected = true;\n"),
            (
                "/app/optional/promoter.cjs",
                "module.exports = require('./target.cjs');\n",
            ),
            (
                "/app/optional/target.cjs",
                "module.exports = require('./nested.cjs');\n",
            ),
            ("/app/optional/nested.cjs", "module.exports = 1;\n"),
            (
                "/app/optional/warning.cjs",
                "module.exports = require('./warning-nested.cjs');\n",
            ),
            (
                "/app/optional/warning-nested.cjs",
                "try { require('optional-warning-package'); } catch {}\nmodule.exports = 1;\n",
            ),
        ] {
            add_fixture_file(files, path, source);
        }
    }

    fn multi_wave_fixture() -> MemoryFs {
        let mut files = Vec::new();
        add_fixture_file(&mut files, "/app/package.json", r#"{"type":"module"}"#);
        add_fixture_file(
            &mut files,
            "/app/main.mjs",
            "import './tree/w00.mjs';\n\
             import './tier1/entry.mjs';\n\
             import './tier2/alias.cjs';\n\
             import './tier2/read-assets.cjs';\n\
             import './tier2/cycle-a.cjs';\n\
             import './tier2/worker-launcher.cjs';\n\
             import './tier2/types.ts';\n\
             import './loose/entry.js';\n\
             import './optional/promoter.cjs';\n\
             try { await import('./optional/target.cjs'); } catch {}\n\
             try { await import('./optional/warning.cjs'); } catch {}\n\
             export const declaration = 'main.d.ts';\n",
        );
        add_fixture_file(&mut files, "/app/main.d.ts", "export interface Main {}\n");
        add_tree_wave_files(&mut files);
        add_multi_tier_files(&mut files);

        let references: Vec<_> = files
            .iter()
            .map(|(path, source)| (path.as_str(), source.as_str()))
            .collect();
        MemoryFs::new(&references)
    }

    fn assert_same_analysis(expected: &Analysis, actual: &Analysis) {
        assert_eq!(actual.files, expected.files, "files changed");
        assert_eq!(actual.required, expected.required, "required changed");
        assert_eq!(actual.manifests, expected.manifests, "manifests changed");
        assert_eq!(actual.builtins, expected.builtins, "builtins changed");
        assert_eq!(actual.formats, expected.formats, "formats changed");
        assert_eq!(actual.data_files, expected.data_files, "data_files changed");
        assert_eq!(
            actual.static_dirs, expected.static_dirs,
            "static_dirs changed"
        );
        assert_eq!(actual.stripped, expected.stripped, "stripped changed");
        assert_eq!(actual.contents, expected.contents, "contents changed");
        assert_eq!(actual.warnings, expected.warnings, "warnings changed");
    }

    #[test]
    fn parallel_multi_wave_analysis_is_deterministic() {
        let fs = multi_wave_fixture();
        let entry = Path::new("/app/main.mjs");
        let allow_missing = BTreeSet::new();
        let expected = analyze_with(entry, &fs, &allow_missing, &[]).unwrap();

        assert!(
            expected.files.len() >= 40,
            "only {} modules were analyzed",
            expected.files.len()
        );
        for index in 0..31 {
            assert!(
                expected
                    .files
                    .contains(&PathBuf::from(format!("/app/tree/w{index:02}.mjs")))
            );
            assert!(
                expected
                    .data_files
                    .contains(&PathBuf::from(format!("/app/tree/types-{index:02}.d.ts")))
            );
        }
        for path in [
            "/app/tier1/direct.cjs",
            "/app/tier1/direct-leaf.cjs",
            "/app/tier1/globals.cjs",
            "/app/tier1/shadow.cjs",
            "/app/tier1/dynamic.cjs",
            "/app/tier1/dynamic-leaf.cjs",
            "/app/tier2/alias-target.cjs",
            "/app/tier2/cycle-a.cjs",
            "/app/tier2/cycle-b.cjs",
            "/app/tier2/worker.js",
            "/app/tier2/worker-helper.mjs",
            "/app/tier2/types.ts",
            "/app/tier2/typed.mts",
            "/app/optional/target.cjs",
            "/app/optional/nested.cjs",
        ] {
            assert!(
                expected.files.contains(&PathBuf::from(path)),
                "missing {path}"
            );
            assert!(
                expected.required.contains(&PathBuf::from(path)),
                "not required: {path}"
            );
        }
        assert!(
            !expected
                .files
                .contains(&PathBuf::from("/app/tier1/must-not-follow.cjs"))
        );
        assert!(
            !expected
                .required
                .contains(&PathBuf::from("/app/optional/warning.cjs"))
        );
        assert!(
            !expected
                .required
                .contains(&PathBuf::from("/app/optional/warning-nested.cjs"))
        );
        assert!(expected.data_files.contains(Path::new("/app/main.d.ts")));
        assert!(
            expected
                .data_files
                .contains(Path::new("/app/tier2/assets/from-constants.txt"))
        );
        assert!(
            expected
                .stripped
                .contains_key(Path::new("/app/tier2/types.ts"))
        );
        assert!(
            expected
                .stripped
                .contains_key(Path::new("/app/tier2/typed.mts"))
        );
        assert_eq!(
            expected.formats.get(Path::new("/app/loose/entry.js")),
            Some(&Format::Esm)
        );
        assert!(expected.builtins.contains_key("path"));
        assert!(expected.builtins.contains_key("os"));
        assert!(expected.builtins.contains_key("events"));
        assert!(expected.builtins.contains_key("crypto"));
        assert!(expected.builtins.contains_key("worker_threads"));
        assert!(expected.builtins.contains_key("fs"));
        assert!(capabilities(&expected).iter().any(|name| name == "buffer"));
        assert!(expected.builtins["crypto"].contains(Path::new("/app/tier1/globals.cjs")));
        assert!(!expected.builtins["crypto"].contains(Path::new("/app/tier1/shadow.cjs")));
        assert!(!expected.builtins["fs"].contains(Path::new("/app/tier1/shadow.cjs")));
        assert!(expected.warnings.iter().any(|warning| {
            !warning.strict && warning.message.contains("optional-warning-package")
        }));

        for _ in 1..5 {
            let actual = analyze_with(entry, &fs, &allow_missing, &[]).unwrap();
            assert_same_analysis(&expected, &actual);
        }
    }

    fn promotion_fixture(promote: bool) -> MemoryFs {
        let mut files = [
            ("/app/main.cjs".to_owned(), String::new()),
            ("/app/valid/a.cjs".to_owned(), "module.exports = 1;\n".to_owned()),
            ("/app/valid/b.cjs".to_owned(), "module.exports = 2;\n".to_owned()),
            ("/app/valid/c.cjs".to_owned(), "module.exports = 3;\n".to_owned()),
            ("/app/optional/target.cjs".to_owned(), "require('a-promoted-missing-dependency');\nrequire('z-promoted-missing-dependency');\n".to_owned()),
            ("/app/optional/promoter.cjs".to_owned(), "module.exports = require('./target.cjs');\n".to_owned()),
            ("/app/optional/warning.cjs".to_owned(), "module.exports = require('./warning-leaf.cjs');\n".to_owned()),
            ("/app/optional/warning-leaf.cjs".to_owned(), "try { require('optional-subtree-warning'); } catch {}\nmodule.exports = 1;\n".to_owned()),
        ];
        let promotion_edge = if promote {
            "require('./optional/promoter.cjs');\n"
        } else {
            ""
        };
        files[0].1 = format!(
            "require('./valid/a.cjs');\nrequire('./valid/b.cjs');\nrequire('./valid/c.cjs');\ntry {{ require('./optional/target.cjs'); }} catch {{}}\ntry {{ require('./optional/warning.cjs'); }} catch {{}}\n{promotion_edge}"
        );
        let references: Vec<_> = files
            .iter()
            .map(|(path, source)| (path.as_str(), source.as_str()))
            .collect();
        MemoryFs::new(&references)
    }

    #[test]
    fn optional_subtree_warnings_and_promoted_errors_are_deterministic() {
        let optional_only = promotion_fixture(false);
        let optional_analysis = analyze(Path::new("/app/main.cjs"), &optional_only).unwrap();
        assert!(
            !optional_analysis
                .required
                .contains(Path::new("/app/optional/target.cjs"))
        );
        assert!(optional_analysis.warnings.iter().any(|warning| {
            !warning.strict && warning.message.contains("a-promoted-missing-dependency")
        }));
        assert!(optional_analysis.warnings.iter().any(|warning| {
            !warning.strict && warning.message.contains("optional-subtree-warning")
        }));
        for path in ["/app/valid/a.cjs", "/app/valid/b.cjs", "/app/valid/c.cjs"] {
            assert!(
                optional_analysis.required.contains(Path::new(path)),
                "{path}"
            );
        }

        let promoted = promotion_fixture(true);
        let mut first_error = None;
        for _ in 0..5 {
            let error = analyze(Path::new("/app/main.cjs"), &promoted).unwrap_err();
            assert!(
                matches!(
                    &error,
                    Error::Resolve { specifier, from, .. }
                        if specifier == "a-promoted-missing-dependency"
                            && from == Path::new("/app/optional/target.cjs")
                ),
                "unexpected error: {error}"
            );
            let message = error.to_string();
            if let Some(expected) = &first_error {
                assert_eq!(message, *expected, "error reporting changed between runs");
            } else {
                first_error = Some(message);
            }
        }
    }

    fn same_frontier_error_fixture(has_missing_target: bool) -> MemoryFs {
        let error_source = if has_missing_target {
            "require('./missing-required-target.cjs');\n"
        } else {
            "module.exports = 0;\n"
        };
        MemoryFs::new(&[
            (
                "/app/main.cjs",
                "require('./modules/a-error.cjs');\n\
                 require('./modules/b-valid.cjs');\n\
                 require('./modules/c-valid.cjs');\n\
                 require('./modules/d-valid.cjs');\n\
                 try { require('./optional/index.cjs'); } catch {}\n",
            ),
            ("/app/modules/a-error.cjs", error_source),
            ("/app/modules/b-valid.cjs", "module.exports = 1;\n"),
            ("/app/modules/c-valid.cjs", "module.exports = 2;\n"),
            ("/app/modules/d-valid.cjs", "module.exports = 3;\n"),
            (
                "/app/optional/index.cjs",
                "module.exports = require('./leaf.cjs');\n",
            ),
            (
                "/app/optional/leaf.cjs",
                "try { require('optional-frontier-warning'); } catch {}\nmodule.exports = 1;\n",
            ),
        ])
    }

    #[test]
    fn parallel_frontier_error_is_stable_with_valid_siblings_and_optional_warning() {
        let entry = Path::new("/app/main.cjs");
        let warning_graph = same_frontier_error_fixture(false);
        let warning_analysis = analyze(entry, &warning_graph).unwrap();
        for path in [
            "/app/modules/a-error.cjs",
            "/app/modules/b-valid.cjs",
            "/app/modules/c-valid.cjs",
            "/app/modules/d-valid.cjs",
        ] {
            assert!(
                warning_analysis.files.contains(&PathBuf::from(path)),
                "{path}"
            );
        }
        assert!(warning_analysis.warnings.iter().any(|warning| {
            !warning.strict && warning.message.contains("optional-frontier-warning")
        }));

        // These required children are all queued by the entry before the analyzer
        // prepares the next frontier, so the failing module shares its batch with
        // three valid modules. The optional warning remains in a later subtree.
        let error_graph = same_frontier_error_fixture(true);
        let mut first_error = None;
        for _ in 0..5 {
            let error = analyze(entry, &error_graph).unwrap_err();
            assert!(
                matches!(
                    &error,
                    Error::Resolve { specifier, from, .. }
                        if specifier == "./missing-required-target.cjs"
                            && from == Path::new("/app/modules/a-error.cjs")
                ),
                "unexpected error: {error}"
            );
            let message = error.to_string();
            if let Some(expected) = &first_error {
                assert_eq!(message, *expected, "error reporting changed between runs");
            } else {
                first_error = Some(message);
            }
        }
    }
}
