//! Per-pass module source, dialect, constant, and path-helper caches.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use oxc_allocator::Allocator;
use oxc_ast::ast::Program;
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{FileSystem, Format, Resolver};

use crate::collector::{CollectContext, collect_specifiers_isolated};
use crate::path_util::PathValue;
use crate::{
    Error, FileOutcome, TargetPlatform, WalkOutput, Warning, constants, manifest, path_calls,
    require, typescript,
};

#[derive(Clone)]
pub(crate) enum ModuleSource {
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

pub(crate) type ModuleSyntax<'a> = (Program<'a>, Option<Format>);
type ParserDialect = (SourceType, Option<Format>);

/// A reusable per-worker arena for auxiliary dependency parses (`constants`,
/// `exports_require_wrapper`, `imported_path_call`) that resets after each
/// parse so memory never grows across a file's dependency lookups.
#[derive(Default)]
pub(crate) struct ScratchAllocator(RefCell<Allocator>);

impl ScratchAllocator {
    pub(crate) fn with<R>(&self, f: impl FnOnce(&Allocator) -> R) -> R {
        let mut allocator = self.0.borrow_mut();
        allocator.reset();
        let result = f(&allocator);
        allocator.reset();
        result
    }
}

/// Per-worker OXC arenas: one for the primary module AST and a separate scratch
/// arena for auxiliary parses performed while that AST is still borrowed.
#[derive(Default)]
pub(crate) struct ParseArenas {
    parse: Allocator,
    scratch: ScratchAllocator,
}

pub(crate) fn may_have_constants(source: &str) -> bool {
    source.contains(':') && source.contains(['\'', '"', '`'])
}

pub(crate) fn may_export_require_wrapper(source: &str) -> bool {
    source.contains("createRequire") || (source.contains("typeof") && source.contains("require"))
}

#[derive(Default)]
pub(crate) struct ModuleCache {
    entries: RwLock<FxHashMap<PathBuf, Arc<CachedModule>>>,
    manifests: RwLock<FxHashMap<PathBuf, Option<Arc<manifest::PackageManifest>>>>,
}

#[derive(Default)]
struct CachedModule {
    source: OnceLock<Result<Arc<ModuleSource>, Error>>,
    dialect: OnceLock<Result<ParserDialect, Error>>,
    constants: OnceLock<Arc<constants::Properties>>,
    require_exports: OnceLock<FxHashSet<String>>,
    path_calls: RwLock<FxHashMap<String, Option<PathValue>>>,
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

    pub(crate) fn package_manifest(
        &self,
        manifest_path: &Path,
        resolver: &Resolver<'_>,
    ) -> Option<Arc<manifest::PackageManifest>> {
        if let Some(cached) = self.manifests.read().unwrap().get(manifest_path) {
            return cached.clone();
        }
        let parsed = resolver
            .manifest_bytes_arc(manifest_path)
            .ok()
            .flatten()
            .and_then(|bytes| manifest::parse(&bytes))
            .map(Arc::new);
        self.manifests
            .write()
            .unwrap()
            .entry(manifest_path.to_path_buf())
            .or_insert_with(|| parsed)
            .clone()
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "carries the parse arena, host-fs flag, and target context explicitly"
    )]
    pub(crate) fn analyze_file(
        &self,
        path: &Path,
        fs: &dyn FileSystem,
        is_host_fs: bool,
        resolver: &Resolver<'_>,
        custom_conditions: &[String],
        target: TargetPlatform,
        arenas: &mut ParseArenas,
    ) -> Result<FileOutcome, Error> {
        arenas.parse.reset();
        let result = self.analyze_file_with(
            path,
            fs,
            is_host_fs,
            resolver,
            custom_conditions,
            target,
            &arenas.parse,
            &arenas.scratch,
        );
        arenas.parse.reset();
        result
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "carries the parse arena, host-fs flag, and target context explicitly"
    )]
    fn analyze_file_with(
        &self,
        path: &Path,
        fs: &dyn FileSystem,
        is_host_fs: bool,
        resolver: &Resolver<'_>,
        custom_conditions: &[String],
        target: TargetPlatform,
        allocator: &Allocator,
        scratch: &ScratchAllocator,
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
            output.warnings.push(Warning::new(
                format!(
                    "{}: contains ES module syntax in a package without \"type\"; packed as an ES module. Add \"type\": \"module\" to the nearest package.json to make the format explicit",
                    path.display()
                ),
                false,
            ));
        }
        let (parsed, require_exports) = collect_specifiers_isolated(
            syntax,
            path,
            CollectContext {
                fs,
                is_host_fs,
                resolver,
                custom_conditions,
                modules: self,
                target,
            },
            scratch,
            &mut output,
        );
        let _ = module.require_exports.set(require_exports);
        Ok(FileOutcome { parsed, output })
    }

    pub(crate) fn constants(
        &self,
        path: &Path,
        fs: &dyn FileSystem,
        resolver: &Resolver<'_>,
        scratch: &ScratchAllocator,
    ) -> Arc<constants::Properties> {
        let module = self.entry(path);
        Arc::clone(module.constants.get_or_init(|| {
            let values = module.source(path, fs).and_then(|source| {
                let dialect = module.dialect(path, resolver)?;
                let source = source.text();
                if !may_have_constants(source) {
                    return Ok(constants::Properties::default());
                }
                scratch.with(|allocator| {
                    let (program, _) = parse_module(allocator, source, path, resolver, dialect)?;
                    Ok(constants::read(&program))
                })
            });
            Arc::new(values.unwrap_or_default())
        }))
    }

    pub(crate) fn exports_require_wrapper(
        &self,
        path: &Path,
        name: &str,
        fs: &dyn FileSystem,
        resolver: &Resolver<'_>,
        scratch: &ScratchAllocator,
    ) -> bool {
        let module = self.entry(path);
        module
            .require_exports
            .get_or_init(|| {
                let Ok(source) = module.source(path, fs) else {
                    return FxHashSet::default();
                };
                let source = source.text();
                if !may_export_require_wrapper(source) {
                    return FxHashSet::default();
                }
                let Ok(dialect) = module.dialect(path, resolver) else {
                    return FxHashSet::default();
                };
                scratch.with(|allocator| {
                    let Ok((program, _)) = parse_module(allocator, source, path, resolver, dialect)
                    else {
                        return FxHashSet::default();
                    };
                    let semantic = SemanticBuilder::new()
                        .with_build_nodes(true)
                        .build(&program)
                        .semantic;
                    require::exported_require_wrappers(&program, &semantic)
                })
            })
            .contains(name)
    }

    pub(crate) fn imported_path_call(
        &self,
        path: &Path,
        exported: &str,
        fs: &dyn FileSystem,
        resolver: &Resolver<'_>,
        scratch: &ScratchAllocator,
    ) -> Option<PathValue> {
        let module = self.entry(path);
        if let Some(cached) = module.path_calls.read().unwrap().get(exported) {
            return cached.clone();
        }
        let evaluated = (|| {
            let source = module.source(path, fs).ok()?;
            let dialect = module.dialect(path, resolver).ok()?;
            scratch.with(|allocator| {
                let (program, _) =
                    parse_module(allocator, source.text(), path, resolver, dialect).ok()?;
                let semantic = SemanticBuilder::new()
                    .with_build_nodes(true)
                    .build(&program)
                    .semantic;
                path_calls::evaluate_exported(path, &program, &semantic, exported, resolver)
            })
        })();
        module
            .path_calls
            .write()
            .unwrap()
            .entry(exported.to_owned())
            .or_insert_with(|| evaluated)
            .clone()
    }

    pub(crate) fn into_sources(self) -> impl Iterator<Item = (PathBuf, Arc<ModuleSource>)> {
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

/// The parser dialect for a file: the extension supplies the language and
/// [`thinpack_resolve::format_of`] supplies the module kind the loader will read it
/// in. Parsing with the loader's rule — instead of letting a generic `.js` accept
/// both dialects — is what makes packing reject a file whose syntax and format
/// disagree, rather than leaving that failure to the artifact.
///
/// TypeScript reaches this point after [`typescript::strip`], so it parses as
/// JavaScript. `.mts`/`.cts` fix their format like `.mjs`/`.cjs`, and their format
/// is therefore not diagnosed against the manifest; `.ts` follows the `.js` rules.
fn parser_dialect(path: &Path, resolver: &Resolver<'_>) -> Result<ParserDialect, Error> {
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
