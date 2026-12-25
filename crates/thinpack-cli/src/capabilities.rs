use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::io;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use globset::GlobBuilder;
use thinpack_analyze::{
    Analysis, AnalyzeOptions, DirectoryExpansion, StaticDir, StaticDirPolicy, TargetPlatform,
    Warning, WarningHint, analyze_with, discover_babel_config_packages,
};
use thinpack_caps::Module;
use thinpack_link::Target;
use thinpack_resolve::{HostFs, normalize};
use walkdir::WalkDir;

use crate::config;
use crate::options::{CommonOptions, PackOptions};
use crate::root::project_root;

pub(crate) struct Analyzed {
    pub entry: PathBuf,
    pub root: PathBuf,
    pub target: Option<Target>,
    pub analysis: Analysis,
    pub capabilities: Vec<&'static Module>,
}

pub(crate) fn analyze_entry(
    common: &CommonOptions,
    pack: Option<&PackOptions>,
) -> Result<Analyzed> {
    let raw_entry = common.entry.as_deref().ok_or_else(|| {
        anyhow!(
            "missing entry file; pass `<entry>` or set `\"entry\"` in thinpack.json / package.json"
        )
    })?;
    // `absolute` keeps `..` components; a manifest record built from them would
    // never match the runtime's normalized lookup, so the whole pipeline works
    // on lexically clean paths.
    let mut entry = normalize(&std::path::absolute(raw_entry)?);
    match std::fs::metadata(&entry) {
        Ok(metadata) if metadata.is_dir() => {
            entry = config::resolve_directory_entry(&entry, raw_entry, common.no_config)?;
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            bail!("entry file not found: {}", raw_entry.display());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("cannot read entry file {}", raw_entry.display()));
        }
    }
    let root = project_root(&entry, common.root.as_deref())?;
    let allow_missing: BTreeSet<String> = common.allow_missing.iter().cloned().collect();
    let mut include_roots = pack.map(|pack| pack.include.clone()).unwrap_or_default();
    include_roots.extend(discover_babel_config_packages(&root));
    let included = expand_includes(&root, &include_roots)?;
    let directories = ProjectDirectories { root: &root };
    let (target, platform) = if let Some(pack) = pack {
        let target = crate::link_kit::resolve_target(pack.target, pack.link_kit.as_deref())?;
        let platform = TargetPlatform::new(
            target.node_platform(),
            target.node_arch(),
            target.node_libc(),
        );
        (Some(target), platform)
    } else {
        (None, TargetPlatform::host())
    };
    let analyze_options = AnalyzeOptions::new()
        .with_roots(&included)
        .with_allow_missing(&allow_missing)
        .with_conditions(&common.conditions)
        .with_static_dirs(&directories)
        .with_target(platform);
    let mut analysis = analyze_with(&entry, &HostFs, &analyze_options)
        .map_err(|error| anyhow!(format_analysis_error(&error)))?;
    if pack.is_some() {
        // A module outside the root cannot be reached from the payload. Pack leaves
        // optional ones out; the warning belongs with the other optional warnings so
        // `--strict` and `--list-capabilities` treat it like the rest.
        for path in &analysis.files {
            if !path.starts_with(&root) && !analysis.required.contains(path) {
                analysis.warnings.push(Warning {
                    message: format!(
                        "{}: optional module resolves outside the project root {}; it is left out of the payload and the app must handle its absence (pass --root <path> to include it)",
                        path.display(),
                        root.display()
                    ),
                    strict: false,
                    hint: None,
                });
            }
        }
    }
    for warning in &analysis.warnings {
        let message = format_warning(warning);
        report_warning(&message, common.strict && warning.strict)?;
    }
    let capabilities = apply_overrides(&analysis, common)?;
    Ok(Analyzed {
        entry,
        root,
        target,
        analysis,
        capabilities,
    })
}

pub(crate) fn format_analysis_error(error: &thinpack_analyze::Error) -> String {
    match error {
        thinpack_analyze::Error::OutsideRoot { .. } => format!(
            "{error}. Copy it into the project, install the dependency inside the root, or pass --root <path> to choose a project root that contains both"
        ),
        _ => error.missing_package().map_or_else(
            || error.to_string(),
            |package| {
                format!(
                    "{error}\nInstall `{package}` (for example `npm install {package}`). If `{package}` is intentionally unused, retry with `--allow-missing {package}` to exclude it."
                )
            },
        ),
    }
}

pub(crate) fn with_analysis_error_hint(error: anyhow::Error) -> anyhow::Error {
    let rendered = error
        .downcast_ref::<thinpack_analyze::Error>()
        .map(format_analysis_error);
    rendered.map_or(error, |message| anyhow!(message))
}

pub(crate) fn format_warning(warning: &Warning) -> Cow<'_, str> {
    match &warning.hint {
        None => Cow::Borrowed(&warning.message),
        Some(WarningHint::IncludePath) => Cow::Owned(format!(
            "{}; add it with `--include <path>` (relative to the project root)",
            warning.message
        )),
        Some(WarningHint::IncludeSpecificPath(path)) => Cow::Owned(format!(
            "{}; add {} with `--include <path>` (relative to the project root)",
            warning.message,
            path.display()
        )),
        Some(WarningHint::IncludeDynamicFiles) => Cow::Owned(format!(
            "{}; add computed local files with `--include <path>` (relative to the project root)",
            warning.message
        )),
        Some(WarningHint::IncludeOrAsset) => Cow::Owned(format!(
            "{}; add it with `--include <path>` or `--asset <key>=<path>`",
            warning.message
        )),
        Some(WarningHint::IncludeOrAssetPath(path)) => Cow::Owned(format!(
            "{}; add {} with `--include <path>` or `--asset <key>=<path>`",
            warning.message,
            path.display()
        )),
        Some(WarningHint::WithBuiltinAndInclude) => Cow::Owned(format!(
            "{}; add required built-ins with `--with <module>`, and computed local files with `--include <path>` (relative to the project root)",
            warning.message
        )),
        Some(WarningHint::InstallOrInclude) => Cow::Owned(format!(
            "{}; install it or add it with `--include <path>`",
            warning.message
        )),
        Some(WarningHint::ExcludedMissing) => {
            Cow::Owned(format!("{}; excluded by --allow-missing", warning.message))
        }
    }
}

pub(crate) fn report_warning(message: &str, strict: bool) -> Result<()> {
    if strict {
        bail!("{message}\n(--strict turns this warning into an error)");
    }
    eprintln!("warning: {message}");
    Ok(())
}

/// The project's policy for directories the graph discovers. The payload is
/// rooted at the project, so a directory outside it or above a bounded scan
/// boundary stays with the host. An implicit scan never follows a link.
struct ProjectDirectories<'a> {
    root: &'a Path,
}

impl StaticDirPolicy for ProjectDirectories<'_> {
    fn expand(
        &self,
        directory: &Path,
        filter: &StaticDir,
        data: bool,
        modules: bool,
    ) -> io::Result<DirectoryExpansion> {
        let directory = normalize(directory);
        // The payload is rooted at the project, so a directory above it cannot
        // be reached from `/__thinpack__`. Leave it to the host.
        if !directory.starts_with(self.root) {
            return Ok(DirectoryExpansion::skipped("is outside the project root"));
        }
        if !expandable_scan(self.root, &directory) {
            return Ok(DirectoryExpansion::skipped(
                "is the project root, a package root, node_modules, or a symlink",
            ));
        }
        let mut expansion = DirectoryExpansion::default();
        if data || modules {
            let entry_filter = filter.is_runtime_package().then_some(filter);
            walk_files(&directory, false, entry_filter, |path| {
                if data && modules {
                    if filter.accepts(&path) {
                        expansion.modules.push(path.clone());
                    }
                    expansion.data.push(path);
                } else if data {
                    expansion.data.push(path);
                } else if filter.accepts(&path) {
                    expansion.modules.push(path);
                }
            })?;
        }
        Ok(expansion)
    }
}

/// Whether the graph's scan of `directory` can stand in for `--include`. The
/// directory is already known to be inside `root`; it also has to stay a bounded
/// part of the project instead of sweeping the project root, a package root,
/// `node_modules`, or a symlinked copy of one of those.
fn expandable_scan(root: &Path, directory: &Path) -> bool {
    let Ok(relative) = directory.strip_prefix(root) else {
        return false;
    };
    if relative.as_os_str().is_empty() || relative.ends_with("node_modules") {
        return false;
    }
    let mut path = root.to_path_buf();
    let mut inside_node_modules = false;
    for part in relative {
        if part == "node_modules" {
            inside_node_modules = true;
        }
        path.push(part);
        if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_dir()) {
            return false;
        }
    }
    // A dependency package root inside node_modules is a bounded directory a
    // program can resolve and scan for runtime assets (Node-RED's nodes package).
    // Project package roots and arbitrary directories with manifests still need
    // an explicit --include.
    inside_node_modules || !directory.join("package.json").is_file()
}

fn has_glob_metachar(text: &str) -> bool {
    text.contains(['*', '?', '[', '{'])
}

fn expand_includes(root: &Path, includes: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let root = normalize(root);
    let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let mut files = Vec::new();
    for include in includes {
        // Isolate the root-relative portion before inspecting glob metacharacters so
        // directory names in `root` containing `[` or `{` (e.g. `/tmp/proj[1]`)
        // are never misinterpreted as glob syntax.
        let (rel_to_root, joined) = if include.is_absolute() {
            (
                include.strip_prefix(&root).ok().map(Path::to_path_buf),
                include.clone(),
            )
        } else {
            (Some(include.clone()), root.join(include))
        };
        let glob_probe = rel_to_root.as_deref().unwrap_or(include.as_path());
        let is_glob = has_glob_metachar(&glob_probe.to_string_lossy());
        if is_glob {
            // If a literal file/directory with characters like `[id]` exists
            // inside the project root (without escaping via symlink), treat it
            // as an exact path first.
            let literal = normalize(&joined);
            if literal.starts_with(&root)
                && let Ok(metadata) = std::fs::metadata(&literal)
            {
                let canonical = std::fs::canonicalize(&literal).with_context(|| {
                    format!("cannot resolve --include path {}", literal.display())
                })?;
                if !canonical.starts_with(&canonical_root) {
                    bail!(
                        "--include {} resolves to {}, outside the project root {}; \
                         copy the file into the project or pack it as a `node:sea` asset with `--asset <key>=<path>`",
                        include.display(),
                        canonical.display(),
                        root.display()
                    );
                }
                if metadata.is_dir() {
                    collect_files(&literal, true, &mut files)?;
                } else {
                    files.push(literal);
                }
                continue;
            }
            expand_include_glob(
                &root,
                &canonical_root,
                include,
                rel_to_root.as_deref(),
                &joined,
                &mut files,
            )?;
            continue;
        }
        let path = normalize(&joined);
        // A packed executable only sees the virtual `/__thinpack__` tree, so an include
        // outside the project root would ship as unreachable weight.
        if !path.starts_with(&root) {
            bail!(
                "--include {} resolves to {}, outside the project root {}; \
                 copy the file into the project or pack it as a `node:sea` asset with `--asset <key>=<path>`",
                include.display(),
                path.display(),
                root.display()
            );
        }
        let metadata = std::fs::metadata(&path).map_err(|error| {
            anyhow!(
                "{}: {error}\n--include paths are relative to the project root {}",
                path.display(),
                root.display()
            )
        })?;
        if metadata.is_dir() {
            collect_files(&path, true, &mut files)?;
        } else {
            files.push(path);
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn split_include_glob(
    root: &Path,
    include: &Path,
    rel_to_root: Option<&Path>,
    joined: &Path,
) -> Result<(PathBuf, Vec<String>)> {
    let (mut prefix, iter_source) =
        rel_to_root.map_or_else(|| (PathBuf::new(), joined), |rel| (root.to_path_buf(), rel));
    let mut glob_parts: Vec<String> = Vec::new();
    let mut seen_glob = false;

    for component in iter_source.components() {
        if seen_glob {
            match component {
                Component::ParentDir => {
                    bail!(
                        "--include {} cannot use `..` after a glob pattern; \
                         keep patterns confined to the project root {}",
                        include.display(),
                        root.display()
                    );
                }
                Component::CurDir => {}
                other => glob_parts.push(other.as_os_str().to_string_lossy().into_owned()),
            }
        } else {
            let text = component.as_os_str().to_string_lossy();
            if has_glob_metachar(&text) {
                seen_glob = true;
                glob_parts.push(text.into_owned());
            } else {
                prefix.push(component);
            }
        }
    }

    let prefix = normalize(&prefix);
    if !prefix.starts_with(root) {
        bail!(
            "--include {} resolves to {}, outside the project root {}; \
             copy the file into the project or pack it as a `node:sea` asset with `--asset <key>=<path>`",
            include.display(),
            prefix.display(),
            root.display()
        );
    }
    Ok((prefix, glob_parts))
}

fn expand_include_glob(
    root: &Path,
    canonical_root: &Path,
    include: &Path,
    rel_to_root: Option<&Path>,
    joined: &Path,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    let (prefix, glob_parts) = split_include_glob(root, include, rel_to_root, joined)?;
    let rel_pattern = glob_parts.join("/");
    let matcher = GlobBuilder::new(&rel_pattern)
        .literal_separator(true)
        .build()
        .with_context(|| format!("invalid --include glob pattern `{}`", include.display()))?
        .compile_matcher();

    if !prefix.is_dir() {
        bail!(
            "--include pattern `{}` matched no files under project root {}",
            include.display(),
            root.display()
        );
    }

    let canonical_prefix = std::fs::canonicalize(&prefix)
        .with_context(|| format!("cannot resolve --include directory {}", prefix.display()))?;
    if !canonical_prefix.starts_with(canonical_root) {
        bail!(
            "--include {} resolves to {}, outside the project root {}; \
             copy the file into the project or pack it as a `node:sea` asset with `--asset <key>=<path>`",
            include.display(),
            canonical_prefix.display(),
            root.display()
        );
    }

    let allow_node_modules = thinpack_resolve::is_under_node_modules(&prefix)
        || glob_parts.iter().any(|part| part == "node_modules");
    let max_depth =
        (!rel_pattern.contains("**") && !rel_pattern.contains('{')).then_some(glob_parts.len());

    let mut walker = WalkDir::new(&prefix).follow_links(true);
    if let Some(depth) = max_depth {
        walker = walker.max_depth(depth);
    }

    let mut match_count = 0usize;
    for entry in walker.into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.path_is_symlink() {
            // Skip broken symlinks and refuse symlinks escaping the project root
            // before WalkDir can descend into them.
            let Ok(target) = std::fs::canonicalize(entry.path()) else {
                return false;
            };
            if !target.starts_with(canonical_root) {
                return false;
            }
        }
        if !entry.file_type().is_dir() {
            return true;
        }
        let name = entry.file_name();
        name != ".git" && (allow_node_modules || name != "node_modules")
    }) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if is_dangling_symlink_walk_error(&error) => continue,
            Err(error) => return Err(io::Error::from(error).into()),
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(relative) = entry.path().strip_prefix(&prefix) else {
            continue;
        };
        let relative_str = relative
            .components()
            .map(|component| component.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if matcher.is_match(&relative_str) {
            let normalized = normalize(entry.path());
            let Ok(canonical) = std::fs::canonicalize(&normalized) else {
                continue;
            };
            if normalized.starts_with(root) && canonical.starts_with(canonical_root) {
                files.push(normalized);
                match_count += 1;
            }
        }
    }

    if match_count == 0 {
        bail!(
            "--include pattern `{}` matched no files under project root {}",
            include.display(),
            root.display()
        );
    }
    Ok(())
}

fn is_dangling_symlink_walk_error(error: &walkdir::Error) -> bool {
    error.path().is_some_and(|path| {
        std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
    }) && error.io_error().is_some_and(|io_err| {
        matches!(
            io_err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    })
}

/// Collect every regular file under `directory`. An `--include` follows links; an
/// implicitly scanned directory does not, so a link cannot carry host files into
/// the payload.
fn collect_files(directory: &Path, follow_links: bool, files: &mut Vec<PathBuf>) -> io::Result<()> {
    walk_files(directory, follow_links, None, |path| files.push(path))
}

/// Walk every regular file under `directory`, pruning `.git`, implicit
/// `node_modules`, and non-runtime package entries (tests, docs, declarations,
/// source maps) in a single traversal.
fn walk_files(
    directory: &Path,
    follow_links: bool,
    filter: Option<&StaticDir>,
    mut visit: impl FnMut(PathBuf),
) -> io::Result<()> {
    let walker = WalkDir::new(directory)
        .follow_links(follow_links)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let is_dir = entry.file_type().is_dir();
            if let Some(filter) = filter
                && !filter.accepts_runtime_entry(directory, entry.path(), is_dir)
            {
                return false;
            }
            if !is_dir {
                return true;
            }
            let name = entry.file_name();
            name != ".git" && (follow_links || name != "node_modules")
        });
    for entry in walker {
        let entry = entry.map_err(io::Error::from)?;
        if entry.file_type().is_file() {
            visit(entry.into_path());
        }
    }
    Ok(())
}

fn apply_overrides(analysis: &Analysis, options: &CommonOptions) -> Result<Vec<&'static Module>> {
    let mut roots: Vec<String> = analysis
        .builtins
        .keys()
        .filter_map(|builtin| thinpack_caps::module_for_builtin(builtin))
        .map(|module| module.name.to_owned())
        .collect();
    roots.extend(analysis.global_modules.iter().cloned());
    roots.extend(thinpack_caps::baseline().map(|module| module.name.to_owned()));

    for module_name in &options.with {
        if thinpack_caps::module(module_name).is_none() {
            return Err(unknown_module(module_name));
        }
        roots.push(module_name.clone());
    }

    for name in &options.without {
        if thinpack_caps::module(name).is_none() {
            return Err(unknown_module(name));
        }
    }
    thinpack_caps::closure_excluding(&roots, &options.without).map_err(|error| match error {
        thinpack_caps::Error::UnknownModule(name) => unknown_module(&name),
        thinpack_caps::Error::CannotExcludeAmbient { .. } => anyhow!(
            "{error}\nAmbient modules and their dependencies cannot be removed with `--without`."
        ),
        thinpack_caps::Error::RequiredByIncluded {
            excluded,
            ref required_by,
        } => {
            let dependents = required_by.join(",");
            anyhow!(
                "{error}\nTo exclude `{excluded}`, also exclude its dependents (for example `--without {excluded},{dependents}`)."
            )
        }
    })
}

fn unknown_module(name: &str) -> anyhow::Error {
    anyhow!(
        "unknown module `{name}`\nRun `thinpack capabilities` to see the modules supported by this CLI."
    )
}

pub(crate) fn print_capabilities(
    analysis: &Analysis,
    capabilities: &[&'static Module],
    with_overrides: &[String],
    root: &Path,
) {
    print!(
        "{}",
        format_capabilities_table(analysis, capabilities, with_overrides, root)
    );
}

pub(crate) fn format_capabilities_table(
    analysis: &Analysis,
    capabilities: &[&'static Module],
    with_overrides: &[String],
    root: &Path,
) -> String {
    let mut rows: Vec<(&'static str, String, String)> = Vec::with_capacity(capabilities.len());
    let mut module_width = "module".len();
    let mut builtins_width = "builtins".len();

    for &module in capabilities {
        let builtins = module.builtins.join(", ");
        let provenance = module_provenance(analysis, capabilities, with_overrides, root, module);
        module_width = module_width.max(module.name.len());
        builtins_width = builtins_width.max(builtins.len());
        rows.push((module.name, builtins, provenance));
    }

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<module_width$}  {:<builtins_width$}  required by",
        "module", "builtins"
    );
    for (name, builtins, provenance) in rows {
        let _ = writeln!(
            out,
            "{name:<module_width$}  {builtins:<builtins_width$}  {provenance}"
        );
    }
    out
}

fn module_provenance(
    analysis: &Analysis,
    capabilities: &[&'static Module],
    with_overrides: &[String],
    root: &Path,
    module: &'static Module,
) -> String {
    let mut files = BTreeSet::new();
    for builtin in module.builtins {
        if let Some(required_by) = analysis.builtins.get(*builtin) {
            files.extend(required_by);
        }
    }
    let direct_files: Vec<String> = files
        .iter()
        .map(|file| {
            file.strip_prefix(root)
                .unwrap_or(file)
                .display()
                .to_string()
        })
        .collect();

    let mut reasons = Vec::new();
    let is_global = analysis.global_modules.contains(module.name);
    if is_global {
        match module.name {
            "ts_strip" | "wasm" | "encoding" => {
                reasons.push(format!("analyzer ({})", module.name));
                reasons.extend(direct_files);
            }
            "fetch" => {
                if direct_files.is_empty() {
                    reasons.push("analyzer (fetch)".to_owned());
                } else {
                    reasons.push(format!("analyzer (fetch) ({})", direct_files.join(", ")));
                }
            }
            _ => {
                let global_label = if module.globals.len() == 1 {
                    module.globals[0]
                } else {
                    module.name
                };
                if direct_files.is_empty() {
                    reasons.push(format!("global {global_label}"));
                } else {
                    reasons.push(format!(
                        "global {global_label} ({})",
                        direct_files.join(", ")
                    ));
                }
            }
        }
    } else {
        reasons.extend(direct_files);
    }

    if with_overrides.iter().any(|name| name == module.name) {
        reasons.push("(--with)".to_owned());
    }

    if module.ambient {
        reasons.push("(ambient)".to_owned());
    }

    if reasons.is_empty() {
        let parents: BTreeSet<&str> = capabilities
            .iter()
            .filter(|other| other.name != module.name && other.deps.contains(&module.name))
            .map(|other| other.name)
            .collect();
        if !parents.is_empty() {
            let joined = parents.into_iter().collect::<Vec<_>>().join(", ");
            reasons.push(format!("via {joined}"));
        }
    }

    if reasons.is_empty() {
        "-".to_owned()
    } else {
        reasons.join(", ")
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn collect_files_skips_git_and_conditionally_skips_node_modules() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            root.join("node_modules/pkg/index.js"),
            "module.exports = 1;",
        )
        .unwrap();
        fs::write(root.join("sub/data.txt"), "hello").unwrap();

        let mut implicit = Vec::new();
        collect_files(root, false, &mut implicit).unwrap();
        assert_eq!(implicit, vec![root.join("sub/data.txt")]);

        let mut explicit = Vec::new();
        collect_files(root, true, &mut explicit).unwrap();
        explicit.sort();
        assert_eq!(
            explicit,
            vec![
                root.join("node_modules/pkg/index.js"),
                root.join("sub/data.txt"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn collect_files_detects_cyclic_symlinks_without_stack_overflow() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let sub = root.join("sub");
        fs::create_dir(&sub).unwrap();
        symlink(root, sub.join("loop")).unwrap();

        let mut files = Vec::new();
        let error = collect_files(root, true, &mut files).expect_err("loop must error");
        assert!(error.to_string().contains("loop"), "{error}");
    }

    #[test]
    fn format_analysis_error_adds_cli_hints_for_missing_packages_and_outside_root() {
        let missing = thinpack_analyze::Error::Resolve {
            specifier: "@scope/missing/subpath".to_owned(),
            from: PathBuf::from("/app/main.js"),
            message: "not found".to_owned(),
        };
        let rendered = format_analysis_error(&missing);
        let install = rendered
            .find("npm install @scope/missing")
            .unwrap_or_else(|| panic!("missing install hint: {rendered}"));
        let allow_missing = rendered
            .find("--allow-missing @scope/missing")
            .unwrap_or_else(|| panic!("missing allow-missing hint: {rendered}"));
        assert!(
            install < allow_missing,
            "install hint should come first: {rendered}"
        );

        let relative = thinpack_analyze::Error::Resolve {
            specifier: "./missing.js".to_owned(),
            from: PathBuf::from("/app/main.js"),
            message: "not found".to_owned(),
        };
        let rendered = format_analysis_error(&relative);
        assert!(!rendered.contains("npm install"), "{rendered}");
        assert!(!rendered.contains("--allow-missing"), "{rendered}");

        let outside = thinpack_analyze::Error::OutsideRoot {
            path: PathBuf::from("/outside/dep.js"),
            root: PathBuf::from("/app"),
        };
        let rendered = format_analysis_error(&outside);
        assert!(rendered.contains("--root <path>"), "{rendered}");
        let wrapped = with_analysis_error_hint(anyhow::Error::new(outside));
        assert!(wrapped.to_string().contains("--root <path>"), "{wrapped}");
    }

    #[test]
    fn format_warning_renders_cli_flag_hints() {
        let render = |hint| {
            format_warning(&Warning {
                message: "fact".to_owned(),
                strict: false,
                hint,
            })
            .into_owned()
        };

        assert_eq!(render(None), "fact");

        let include_only = render(Some(WarningHint::IncludePath));
        assert!(
            include_only.contains("--include <path>") && !include_only.contains("--asset"),
            "{include_only}"
        );

        let specific_include = render(Some(WarningHint::IncludeSpecificPath(PathBuf::from(
            "/pkg/prebuilds/linux-x64",
        ))));
        assert!(
            specific_include.contains("/pkg/prebuilds/linux-x64")
                && specific_include.contains("--include <path>")
                && !specific_include.contains("--asset"),
            "{specific_include}"
        );

        let dynamic = render(Some(WarningHint::IncludeDynamicFiles));
        assert!(
            dynamic.contains("--include <path>") && !dynamic.contains("--asset"),
            "{dynamic}"
        );

        let asset = render(Some(WarningHint::IncludeOrAsset));
        assert!(
            asset.contains("--include <path>")
                && asset.contains("--asset <key>=<path>")
                && !asset.contains("--asset <path>"),
            "{asset}"
        );

        let specific_asset = render(Some(WarningHint::IncludeOrAssetPath(PathBuf::from(
            "/pkg/sea-data.bin",
        ))));
        assert!(
            specific_asset.contains("/pkg/sea-data.bin")
                && specific_asset.contains("--include <path>")
                && specific_asset.contains("--asset <key>=<path>")
                && !specific_asset.contains("--asset <path>"),
            "{specific_asset}"
        );

        let builtin = render(Some(WarningHint::WithBuiltinAndInclude));
        assert!(builtin.contains("--with <module>") && builtin.contains("--include <path>"));

        let install = render(Some(WarningHint::InstallOrInclude));
        assert!(install.contains("install it") && install.contains("--include <path>"));

        let excluded = render(Some(WarningHint::ExcludedMissing));
        assert!(excluded.contains("excluded by --allow-missing"));
    }

    #[test]
    fn expand_includes_outside_root_suggests_valid_asset_syntax() {
        let directory = tempfile::tempdir().unwrap();
        let project = directory.path().join("project");
        fs::create_dir(&project).unwrap();
        fs::write(directory.path().join("outside.txt"), "data").unwrap();

        let error = expand_includes(&project, &[PathBuf::from("../outside.txt")])
            .expect_err("include outside project root must fail");
        let rendered = error.to_string();
        assert!(rendered.contains("outside the project root"), "{rendered}");
        assert!(rendered.contains("--asset <key>=<path>"), "{rendered}");
    }

    #[test]
    fn expand_includes_supports_glob_patterns_and_enforces_root_confinement() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("project");
        fs::create_dir_all(root.join("assets/nested")).unwrap();
        fs::create_dir_all(root.join("pages")).unwrap();
        fs::write(directory.path().join("outside.json"), "{}").unwrap();
        fs::write(root.join("assets/a.json"), "{}").unwrap();
        fs::write(root.join("assets/b.json"), "{}").unwrap();
        fs::write(root.join("assets/c.txt"), "text").unwrap();
        fs::write(root.join("assets/nested/deep.json"), "{}").unwrap();
        fs::write(root.join("assets/item1.dat"), "1").unwrap();
        fs::write(root.join("assets/item2.dat"), "2").unwrap();
        fs::write(root.join("pages/[id].js"), "module.exports = 1;\n").unwrap();

        // Single-level `*` glob matches only direct children.
        let top_json = expand_includes(&root, &[PathBuf::from("assets/*.json")]).unwrap();
        assert_eq!(
            top_json,
            vec![
                normalize(&root.join("assets/a.json")),
                normalize(&root.join("assets/b.json")),
            ]
        );

        // Recursive `**` glob matches both direct and nested files.
        let all_json = expand_includes(&root, &[PathBuf::from("assets/**/*.json")]).unwrap();
        assert_eq!(
            all_json,
            vec![
                normalize(&root.join("assets/a.json")),
                normalize(&root.join("assets/b.json")),
                normalize(&root.join("assets/nested/deep.json")),
            ]
        );

        // `?`, `[...]`, and `{...}` metacharacters all work.
        let brace_and_char = expand_includes(
            &root,
            &[
                PathBuf::from("assets/item[12].dat"),
                PathBuf::from("assets/*.{txt,dat}"),
                PathBuf::from("assets/?.json"),
            ],
        )
        .unwrap();
        assert!(brace_and_char.contains(&normalize(&root.join("assets/a.json"))));
        assert!(brace_and_char.contains(&normalize(&root.join("assets/b.json"))));
        assert!(brace_and_char.contains(&normalize(&root.join("assets/c.txt"))));
        assert!(brace_and_char.contains(&normalize(&root.join("assets/item1.dat"))));
        assert!(brace_and_char.contains(&normalize(&root.join("assets/item2.dat"))));

        // Existing literal path containing `[id]` matches literally.
        let literal_bracket = expand_includes(&root, &[PathBuf::from("pages/[id].js")]).unwrap();
        assert_eq!(
            literal_bracket,
            vec![normalize(&root.join("pages/[id].js"))]
        );

        // Zero-match glob returns a clear error.
        let empty_err = expand_includes(&root, &[PathBuf::from("assets/*.yaml")])
            .expect_err("zero-match glob must fail");
        assert!(
            empty_err.to_string().contains("matched no files"),
            "{empty_err}"
        );

        // Root escape before glob (`..`) fails.
        let escape_before = expand_includes(&root, &[PathBuf::from("../*.json")])
            .expect_err("glob escaping root must fail");
        assert!(
            escape_before
                .to_string()
                .contains("outside the project root"),
            "{escape_before}"
        );

        // Traversal `..` after glob fails.
        let escape_after = expand_includes(&root, &[PathBuf::from("assets/*/../../outside.json")])
            .expect_err("glob with `..` after wildcard must fail");
        assert!(
            escape_after.to_string().contains("cannot use `..`"),
            "{escape_after}"
        );
    }

    #[test]
    fn expand_includes_works_when_project_root_contains_glob_metachars() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("proj[1]");
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(root.join("assets/a.json"), "{}").unwrap();
        fs::write(root.join("assets/b.txt"), "hi").unwrap();

        let rel_matches = expand_includes(&root, &[PathBuf::from("assets/*.json")]).unwrap();
        assert_eq!(rel_matches, vec![normalize(&root.join("assets/a.json"))]);

        // Also handles absolute paths under `root` (as produced by `config.rs`).
        let abs_matches = expand_includes(&root, &[root.join("assets/*.json")]).unwrap();
        assert_eq!(abs_matches, vec![normalize(&root.join("assets/a.json"))]);
    }

    #[cfg(unix)]
    #[test]
    fn expand_includes_glob_blocks_symlink_escapes_and_skips_broken_symlinks() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let outside = directory.path().join("outside");
        let root = directory.path().join("project");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(root.join("assets")).unwrap();
        fs::write(outside.join("secret.json"), r#"{"secret":true}"#).unwrap();
        fs::write(root.join("assets/ok.json"), r#"{"ok":true}"#).unwrap();

        // Symlinked file & dir escaping root + unrelated broken symlink.
        symlink(outside.join("secret.json"), root.join("assets/leak.json")).unwrap();
        symlink(&outside, root.join("assets/escape-dir")).unwrap();
        symlink(
            root.join("assets/does-not-exist"),
            root.join("assets/broken-link"),
        )
        .unwrap();
        // In-root symlink stays allowed.
        symlink(root.join("assets/ok.json"), root.join("assets/alias.json")).unwrap();

        let matched = expand_includes(&root, &[PathBuf::from("assets/**/*.json")]).unwrap();
        assert!(matched.contains(&normalize(&root.join("assets/ok.json"))));
        assert!(matched.contains(&normalize(&root.join("assets/alias.json"))));
        assert!(
            !matched.iter().any(|p| p.to_string_lossy().contains("leak")
                || p.to_string_lossy().contains("escape-dir")
                || p.to_string_lossy().contains("secret")),
            "escaped symlink was included: {matched:?}"
        );

        // Escaping prefix symlink itself is rejected.
        symlink(&outside, root.join("linked-out")).unwrap();
        let err = expand_includes(&root, &[PathBuf::from("linked-out/*.json")])
            .expect_err("symlinked prefix outside root must fail");
        assert!(
            err.to_string().contains("outside the project root"),
            "{err}"
        );

        // Escaping literal `[id]` symlink is also rejected.
        fs::create_dir_all(root.join("pages")).unwrap();
        symlink(outside.join("secret.json"), root.join("pages/[id].json")).unwrap();
        let err = expand_includes(&root, &[PathBuf::from("pages/[id].json")])
            .expect_err("symlinked literal bracket file outside root must fail");
        assert!(
            err.to_string().contains("outside the project root"),
            "{err}"
        );
    }

    #[test]
    fn capabilities_table_uses_dynamic_widths_and_full_provenance() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("src")).unwrap();
        let entry = root.join("src/cli.js");
        fs::write(
            &entry,
            "const fs = require('node:fs');\n\
             console.log(typeof fs, typeof performance, typeof fetch, typeof WebAssembly);\n\
             new TextDecoder('shift_jis');\n",
        )
        .unwrap();

        let common = CommonOptions {
            entry: Some(entry),
            with: vec!["dns".to_owned()],
            without: Vec::new(),
            allow_missing: Vec::new(),
            conditions: Vec::new(),
            backend: None,
            strict: false,
            root: Some(root.to_path_buf()),
            config: None,
            no_config: true,
        };
        let analyzed = analyze_entry(&common, None).unwrap();
        let table = format_capabilities_table(
            &analyzed.analysis,
            &analyzed.capabilities,
            &common.with,
            &analyzed.root,
        );

        let lines: Vec<&str> = table.lines().collect();
        assert!(lines.len() > 5, "{table}");
        // Header and every data row align the third column (`required by`) to the same offset.
        let header_col = lines[0].find("required by").expect("required by header");
        for line in &lines[1..] {
            // No module in the closure should fall back to an unknown `-` provenance.
            assert!(
                !line.trim_end().ends_with("  -"),
                "unexpected `-` provenance in row: {line}\n{table}"
            );
            assert!(
                line.len() > header_col,
                "row shorter than column start: {line}\n{table}"
            );
            assert_eq!(
                &line[header_col - 2..header_col],
                "  ",
                "columns drifted in row: {line}\n{table}"
            );
        }

        let row_for = |name: &str| {
            lines
                .iter()
                .copied()
                .find(|line| line.split_whitespace().next() == Some(name))
                .unwrap_or_else(|| panic!("missing row for {name}\n{table}"))
        };

        let expected_cli = Path::new("src").join("cli.js").display().to_string();
        assert!(row_for("fs").contains(&expected_cli), "{table}");
        assert!(row_for("dns").contains("(--with)"), "{table}");
        assert!(row_for("buffer").contains("(ambient)"), "{table}");
        assert!(row_for("wasm").contains("analyzer (wasm)"), "{table}");
        assert!(
            row_for("encoding").contains("analyzer (encoding)"),
            "{table}"
        );
        assert!(
            row_for("fetch").contains("analyzer (fetch)")
                && row_for("fetch").contains(&expected_cli),
            "{table}"
        );
        assert!(
            row_for("perf_hooks").contains("global performance")
                && row_for("perf_hooks").contains(&expected_cli),
            "{table}"
        );
        assert!(row_for("tls").contains("via fetch"), "{table}");
        assert!(row_for("querystring").contains("via "), "{table}");
    }
}
