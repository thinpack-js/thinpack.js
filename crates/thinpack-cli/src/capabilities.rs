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
    let canonical_root =
        thinpack_resolve::FileSystem::realpath(&HostFs, &root).unwrap_or_else(|_| root.clone());
    let directories = ProjectDirectories {
        root: &canonical_root,
    };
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
        // A module outside the root (and not reached through an in-root
        // symbolic link) cannot be reached from the payload. Pack leaves
        // optional ones out; the warning belongs with the other optional
        // warnings so `--strict` and `--list-capabilities` treat it like the
        // rest.
        for path in analysis.outside_root_optional_files(&root, &HostFs) {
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
    for warning in &analysis.warnings {
        let message = format_warning(warning);
        report_warning(&message, common.strict && warning.strict)?;
    }
    let full = pack.is_some_and(|pack| pack.full);
    let capabilities = apply_overrides(&analysis, common, full)?;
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
    error
        .downcast_ref::<thinpack_analyze::Error>()
        .map(format_analysis_error)
        .map_or(error, |message| anyhow!(message))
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
        inside_node_modules |= part == "node_modules";
        path.push(part);
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            return false;
        }
    }
    inside_node_modules || !directory.join("package.json").is_file()
}

fn has_glob_metachar(text: &str) -> bool {
    text.contains(['*', '?', '[', '{'])
}

fn outside_root_error(include: &Path, resolved: &Path, root: &Path) -> anyhow::Error {
    anyhow!(
        "--include {} resolves to {}, outside the project root {}; \
         copy the file into the project or pack it as a `node:sea` asset with `--asset <key>=<path>`",
        include.display(),
        resolved.display(),
        root.display()
    )
}

fn no_glob_match_error(include: &Path, root: &Path) -> anyhow::Error {
    anyhow!(
        "--include pattern `{}` matched no files under project root {}",
        include.display(),
        root.display()
    )
}

fn push_path_or_dir(
    path: PathBuf,
    meta: &std::fs::Metadata,
    files: &mut Vec<PathBuf>,
) -> io::Result<()> {
    if meta.is_dir() {
        collect_files(&path, true, files)
    } else {
        files.push(path);
        Ok(())
    }
}

fn expand_includes(root: &Path, includes: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let root = normalize(root);
    let realpath_root =
        thinpack_resolve::FileSystem::realpath(&HostFs, &root).unwrap_or_else(|_| root.clone());
    let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let mut files = Vec::new();
    for include in includes {
        // Isolate the root-relative portion so metachars in `root` (e.g. `/tmp/proj[1]`) stay literal.
        let (rel, joined) = if include.is_absolute() {
            match (
                include.strip_prefix(&root),
                include.strip_prefix(&realpath_root),
            ) {
                (Ok(relative), _) => (Some(relative.to_path_buf()), include.clone()),
                (Err(_), Ok(relative)) => {
                    let relative = relative.to_path_buf();
                    let mapped = root.join(&relative);
                    (Some(relative), mapped)
                }
                (Err(_), Err(_)) => (None, include.clone()),
            }
        } else {
            (Some(include.clone()), root.join(include))
        };
        let probe = rel.as_deref().unwrap_or(include.as_path());
        let mut path = normalize(&joined);
        if has_glob_metachar(&probe.to_string_lossy()) {
            if let Ok(meta) = std::fs::metadata(&path) {
                let canonical = std::fs::canonicalize(&path)
                    .with_context(|| format!("cannot resolve --include path {}", path.display()))?;
                let Ok(relative) = canonical.strip_prefix(&canonical_root) else {
                    return Err(outside_root_error(include, &canonical, &root));
                };
                let resolved = if path.starts_with(&root) {
                    path
                } else {
                    normalize(&root.join(relative))
                };
                push_path_or_dir(resolved, &meta, &mut files)?;
                continue;
            }
            expand_include_glob(
                &root,
                &canonical_root,
                include,
                rel.as_deref(),
                &joined,
                &mut files,
            )?;
            continue;
        }
        if !path.starts_with(&root) {
            if let Ok(canonical) = std::fs::canonicalize(&path)
                && let Ok(relative) = canonical.strip_prefix(&canonical_root)
            {
                path = normalize(&root.join(relative));
            } else {
                return Err(outside_root_error(include, &path, &root));
            }
        }
        let meta = std::fs::metadata(&path).map_err(|err| {
            anyhow!(
                "{}: {err}\n--include paths are relative to the project root {}",
                path.display(),
                root.display()
            )
        })?;
        push_path_or_dir(path, &meta, &mut files)?;
    }
    files.sort();
    files.dedup();
    Ok(files)
}

fn split_include_glob(
    root: &Path,
    include: &Path,
    rel: Option<&Path>,
    joined: &Path,
) -> Result<(PathBuf, Vec<String>)> {
    let (mut prefix, source) =
        rel.map_or_else(|| (PathBuf::new(), joined), |r| (root.to_path_buf(), r));
    let mut parts = Vec::new();
    for comp in source.components() {
        if parts.is_empty() {
            let text = comp.as_os_str().to_string_lossy();
            if has_glob_metachar(&text) {
                parts.push(text.into_owned());
            } else {
                prefix.push(comp);
            }
        } else {
            match comp {
                Component::ParentDir => bail!(
                    "--include {} cannot use `..` after a glob pattern; keep patterns confined to the project root {}",
                    include.display(),
                    root.display()
                ),
                Component::CurDir => {}
                other => parts.push(other.as_os_str().to_string_lossy().into_owned()),
            }
        }
    }
    let prefix = normalize(&prefix);
    if !prefix.starts_with(root) {
        return Err(outside_root_error(include, &prefix, root));
    }
    Ok((prefix, parts))
}

fn expand_include_glob(
    root: &Path,
    canonical_root: &Path,
    include: &Path,
    rel: Option<&Path>,
    joined: &Path,
    files: &mut Vec<PathBuf>,
) -> Result<()> {
    let (prefix, parts) = split_include_glob(root, include, rel, joined)?;
    let pattern = parts.join("/");
    let matcher = GlobBuilder::new(&pattern)
        .literal_separator(true)
        .build()
        .with_context(|| format!("invalid --include glob pattern `{}`", include.display()))?
        .compile_matcher();

    if !prefix.is_dir() {
        return Err(no_glob_match_error(include, root));
    }
    let canonical_prefix = std::fs::canonicalize(&prefix)
        .with_context(|| format!("cannot resolve --include directory {}", prefix.display()))?;
    if !canonical_prefix.starts_with(canonical_root) {
        return Err(outside_root_error(include, &canonical_prefix, root));
    }

    let allow_nm = thinpack_resolve::is_under_node_modules(&prefix)
        || parts.iter().any(|p| p == "node_modules");
    let mut walker = WalkDir::new(&prefix).follow_links(true);
    if !pattern.contains("**") && !pattern.contains('{') {
        walker = walker.max_depth(parts.len());
    }

    let mut match_count = 0usize;
    for entry in walker.into_iter().filter_entry(|e| {
        if e.depth() == 0 {
            return true;
        }
        if e.path_is_symlink()
            && !std::fs::canonicalize(e.path()).is_ok_and(|t| t.starts_with(canonical_root))
        {
            return false;
        }
        !e.file_type().is_dir()
            || (e.file_name() != ".git" && (allow_nm || e.file_name() != "node_modules"))
    }) {
        let entry = match entry {
            Ok(e) => e,
            Err(e) if is_dangling_symlink_walk_error(&e) => continue,
            Err(e) => return Err(io::Error::from(e).into()),
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let Ok(rel_path) = entry.path().strip_prefix(&prefix) else {
            continue;
        };
        let rel_str = rel_path
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        if matcher.is_match(&rel_str) {
            let norm = normalize(entry.path());
            if norm.starts_with(root)
                && std::fs::canonicalize(&norm).is_ok_and(|c| c.starts_with(canonical_root))
            {
                files.push(norm);
                match_count += 1;
            }
        }
    }
    if match_count == 0 {
        return Err(no_glob_match_error(include, root));
    }
    Ok(())
}

fn is_dangling_symlink_walk_error(error: &walkdir::Error) -> bool {
    error
        .path()
        .is_some_and(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()))
        && error.io_error().is_some_and(|e| {
            matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        })
}

fn collect_files(directory: &Path, follow_links: bool, files: &mut Vec<PathBuf>) -> io::Result<()> {
    walk_files(directory, follow_links, None, |path| files.push(path))
}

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
            if filter.is_some_and(|f| !f.accepts_runtime_entry(directory, entry.path(), is_dir)) {
                return false;
            }
            !is_dir
                || (entry.file_name() != ".git"
                    && (follow_links || entry.file_name() != "node_modules"))
        });
    for entry in walker {
        let entry = entry.map_err(io::Error::from)?;
        if entry.file_type().is_file() {
            visit(entry.into_path());
        }
    }
    Ok(())
}

fn apply_overrides(
    analysis: &Analysis,
    options: &CommonOptions,
    full: bool,
) -> Result<Vec<&'static Module>> {
    let mut roots: Vec<String> = analysis
        .builtins
        .keys()
        .filter_map(|b| thinpack_caps::module_for_builtin(b))
        .map(|m| m.name.to_owned())
        .chain(analysis.global_modules.iter().cloned())
        .chain(thinpack_caps::baseline().map(|m| m.name.to_owned()))
        .collect();

    if full {
        roots.extend(thinpack_caps::MODULES.iter().map(|m| m.name.to_owned()));
    }

    for name in &options.with {
        if thinpack_caps::module(name).is_none() {
            return Err(unknown_module(name));
        }
        roots.push(name.clone());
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
        thinpack_caps::Error::RequiredByIncluded { excluded, ref required_by } => anyhow!(
            "{error}\nTo exclude `{excluded}`, also exclude its dependents (for example `--without {excluded},{}`).",
            required_by.join(",")
        ),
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
    full: bool,
    root: &Path,
) {
    print!(
        "{}",
        format_capabilities_table(analysis, capabilities, with_overrides, full, root)
    );
}

fn format_capabilities_table(
    analysis: &Analysis,
    capabilities: &[&'static Module],
    with_overrides: &[String],
    full: bool,
    root: &Path,
) -> String {
    let canonical_root = thinpack_resolve::FileSystem::realpath(&HostFs, root)
        .unwrap_or_else(|_| root.to_path_buf());
    let rows: Vec<_> = capabilities
        .iter()
        .map(|&m| {
            (
                m.name,
                m.builtins.join(", "),
                module_provenance(
                    analysis,
                    capabilities,
                    with_overrides,
                    full,
                    root,
                    &canonical_root,
                    m,
                ),
            )
        })
        .collect();
    let mw = rows.iter().fold("module".len(), |w, r| w.max(r.0.len()));
    let bw = rows.iter().fold("builtins".len(), |w, r| w.max(r.1.len()));

    let mut out = String::new();
    let _ = writeln!(out, "{:<mw$}  {:<bw$}  required by", "module", "builtins");
    for (name, builtins, prov) in rows {
        let _ = writeln!(out, "{name:<mw$}  {builtins:<bw$}  {prov}");
    }
    out
}

fn relative_display(path: &Path, root: &Path, canonical_root: &Path) -> String {
    path.strip_prefix(root)
        .or_else(|_| path.strip_prefix(canonical_root))
        .unwrap_or(path)
        .display()
        .to_string()
}

fn module_provenance(
    analysis: &Analysis,
    capabilities: &[&'static Module],
    with_overrides: &[String],
    full: bool,
    root: &Path,
    canonical_root: &Path,
    module: &'static Module,
) -> String {
    let mut reasons = Vec::new();
    let mut attributed_files = BTreeSet::new();

    if let Some(module_reasons) = analysis.capability_reasons.get(module.name) {
        for (reason, files) in module_reasons {
            let formatted: Vec<String> = files
                .iter()
                .map(|path| relative_display(path, root, canonical_root))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            attributed_files.extend(formatted.iter().cloned());
            if formatted.is_empty() {
                reasons.push(reason.to_string());
            } else {
                reasons.push(format!("{reason} ({})", formatted.join(", ")));
            }
        }
    }

    let direct: BTreeSet<String> = module
        .builtins
        .iter()
        .filter_map(|b| analysis.builtins.get(*b))
        .flatten()
        .map(|path| relative_display(path, root, canonical_root))
        .filter(|path| !attributed_files.contains(path))
        .collect();
    reasons.extend(direct);
    if with_overrides.iter().any(|n| n == module.name) {
        reasons.push("(--with)".to_owned());
    }
    if module.ambient {
        reasons.push("(ambient)".to_owned());
    }
    if reasons.is_empty() && full {
        reasons.push("(--full)".to_owned());
    }
    if reasons.is_empty() {
        let parents: BTreeSet<&str> = capabilities
            .iter()
            .filter(|o| o.name != module.name && o.deps.contains(&module.name))
            .map(|o| o.name)
            .collect();
        if !parents.is_empty() {
            reasons.push(format!(
                "via {}",
                parents.into_iter().collect::<Vec<_>>().join(", ")
            ));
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

    fn write(path: &Path, content: &str) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn expand(root: &Path, patterns: &[&str]) -> Result<Vec<PathBuf>> {
        let paths: Vec<PathBuf> = patterns.iter().map(PathBuf::from).collect();
        expand_includes(root, &paths)
    }

    #[test]
    fn collect_files_skips_git_and_conditionally_skips_node_modules() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        write(&r.join(".git/HEAD"), "ref: refs/heads/main\n");
        write(&r.join("node_modules/pkg/index.js"), "module.exports = 1;");
        write(&r.join("sub/data.txt"), "hello");

        let (mut implicit, mut explicit) = (Vec::new(), Vec::new());
        collect_files(r, false, &mut implicit).unwrap();
        assert_eq!(implicit, vec![r.join("sub/data.txt")]);
        collect_files(r, true, &mut explicit).unwrap();
        explicit.sort();
        assert_eq!(
            explicit,
            vec![r.join("node_modules/pkg/index.js"), r.join("sub/data.txt")]
        );
    }

    #[cfg(unix)]
    #[test]
    fn collect_files_detects_cyclic_symlinks_without_stack_overflow() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        symlink(dir.path(), sub.join("loop")).unwrap();
        let err = collect_files(dir.path(), true, &mut Vec::new()).expect_err("loop");
        assert!(err.to_string().contains("loop"), "{err}");
    }

    #[test]
    fn format_analysis_error_adds_cli_hints_for_missing_packages_and_outside_root() {
        let missing = thinpack_analyze::Error::Resolve {
            specifier: "@scope/missing/subpath".into(),
            from: PathBuf::from("/app/main.js"),
            message: "not found".into(),
        };
        let rendered = format_analysis_error(&missing);
        let install = rendered
            .find("npm install @scope/missing")
            .expect("install hint");
        let allow = rendered
            .find("--allow-missing @scope/missing")
            .expect("allow hint");
        assert!(install < allow, "{rendered}");

        let rel = thinpack_analyze::Error::Resolve {
            specifier: "./missing.js".into(),
            from: PathBuf::from("/app/main.js"),
            message: "not found".into(),
        };
        let rendered = format_analysis_error(&rel);
        assert!(!rendered.contains("npm install") && !rendered.contains("--allow-missing"));

        let out = thinpack_analyze::Error::OutsideRoot {
            path: PathBuf::from("/outside/dep.js"),
            root: PathBuf::from("/app"),
        };
        assert!(format_analysis_error(&out).contains("--root <path>"));
        assert!(
            with_analysis_error_hint(anyhow::Error::new(out))
                .to_string()
                .contains("--root <path>")
        );
    }

    #[test]
    fn format_warning_renders_cli_flag_hints() {
        let check = |hint, yes: &[&str], no: &[&str]| {
            let s = format_warning(&Warning {
                message: "fact".into(),
                strict: false,
                hint,
            })
            .into_owned();
            for n in yes {
                assert!(s.contains(n), "missing {n:?} in {s}");
            }
            for n in no {
                assert!(!s.contains(n), "unexpected {n:?} in {s}");
            }
        };
        assert_eq!(
            format_warning(&Warning {
                message: "fact".into(),
                strict: false,
                hint: None
            }),
            "fact"
        );
        check(
            Some(WarningHint::IncludePath),
            &["--include <path>"],
            &["--asset"],
        );
        check(
            Some(WarningHint::IncludeSpecificPath(
                "/pkg/prebuilds/linux-x64".into(),
            )),
            &["/pkg/prebuilds/linux-x64", "--include <path>"],
            &["--asset"],
        );
        check(
            Some(WarningHint::IncludeDynamicFiles),
            &["--include <path>"],
            &["--asset"],
        );
        check(
            Some(WarningHint::IncludeOrAsset),
            &["--include <path>", "--asset <key>=<path>"],
            &["--asset <path>"],
        );
        check(
            Some(WarningHint::IncludeOrAssetPath("/pkg/sea-data.bin".into())),
            &[
                "/pkg/sea-data.bin",
                "--include <path>",
                "--asset <key>=<path>",
            ],
            &["--asset <path>"],
        );
        check(
            Some(WarningHint::WithBuiltinAndInclude),
            &["--with <module>", "--include <path>"],
            &[],
        );
        check(
            Some(WarningHint::InstallOrInclude),
            &["install it", "--include <path>"],
            &[],
        );
        check(
            Some(WarningHint::ExcludedMissing),
            &["excluded by --allow-missing"],
            &[],
        );
    }

    #[test]
    fn expand_includes_outside_root_suggests_valid_asset_syntax() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("project");
        fs::create_dir(&proj).unwrap();
        write(&dir.path().join("outside.txt"), "data");
        let msg = expand(&proj, &["../outside.txt"])
            .expect_err("outside")
            .to_string();
        assert!(
            msg.contains("outside the project root") && msg.contains("--asset <key>=<path>"),
            "{msg}"
        );
    }

    #[test]
    fn expand_includes_supports_glob_patterns_and_enforces_root_confinement() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path().join("project");
        let norm = |rel: &str| normalize(&r.join(rel));
        write(&dir.path().join("outside.json"), "{}");
        for (rel, body) in [
            ("assets/a.json", "{}"),
            ("assets/b.json", "{}"),
            ("assets/c.txt", "text"),
            ("assets/nested/deep.json", "{}"),
            ("assets/item1.dat", "1"),
            ("assets/item2.dat", "2"),
            ("pages/[id].js", "module.exports = 1;\n"),
        ] {
            write(&r.join(rel), body);
        }

        assert_eq!(
            expand(&r, &["assets/*.json"]).unwrap(),
            vec![norm("assets/a.json"), norm("assets/b.json")]
        );
        assert_eq!(
            expand(&r, &["assets/**/*.json"]).unwrap(),
            vec![
                norm("assets/a.json"),
                norm("assets/b.json"),
                norm("assets/nested/deep.json")
            ]
        );
        let mixed = expand(
            &r,
            &["assets/item[12].dat", "assets/*.{txt,dat}", "assets/?.json"],
        )
        .unwrap();
        for rel in [
            "assets/a.json",
            "assets/b.json",
            "assets/c.txt",
            "assets/item1.dat",
            "assets/item2.dat",
        ] {
            assert!(mixed.contains(&norm(rel)), "missing {rel}");
        }
        assert_eq!(
            expand(&r, &["pages/[id].js"]).unwrap(),
            vec![norm("pages/[id].js")]
        );

        for (pat, needle) in [
            ("assets/*.yaml", "matched no files"),
            ("../*.json", "outside the project root"),
            ("assets/*/../../outside.json", "cannot use `..`"),
        ] {
            let err = expand(&r, &[pat]).expect_err(pat);
            assert!(err.to_string().contains(needle), "{pat}: {err}");
        }
    }

    #[test]
    fn expand_includes_works_when_project_root_contains_glob_metachars() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path().join("proj[1]");
        write(&r.join("assets/a.json"), "{}");
        write(&r.join("assets/b.txt"), "hi");
        let want = vec![normalize(&r.join("assets/a.json"))];
        assert_eq!(expand(&r, &["assets/*.json"]).unwrap(), want);
        assert_eq!(
            expand_includes(&r, &[r.join("assets/*.json")]).unwrap(),
            want
        );
    }

    #[cfg(unix)]
    #[test]
    fn expand_includes_glob_blocks_symlink_escapes_and_skips_broken_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let (out, r) = (dir.path().join("outside"), dir.path().join("project"));
        write(&out.join("secret.json"), r#"{"secret":true}"#);
        write(&r.join("assets/ok.json"), r#"{"ok":true}"#);
        symlink(out.join("secret.json"), r.join("assets/leak.json")).unwrap();
        symlink(&out, r.join("assets/escape-dir")).unwrap();
        symlink(
            r.join("assets/does-not-exist"),
            r.join("assets/broken-link"),
        )
        .unwrap();
        symlink(r.join("assets/ok.json"), r.join("assets/alias.json")).unwrap();

        let matched = expand(&r, &["assets/**/*.json"]).unwrap();
        assert!(matched.contains(&normalize(&r.join("assets/ok.json"))));
        assert!(matched.contains(&normalize(&r.join("assets/alias.json"))));
        assert!(!matched.iter().any(|p| {
            ["leak", "escape-dir", "secret"]
                .iter()
                .any(|k| p.to_string_lossy().contains(k))
        }));

        symlink(&out, r.join("linked-out")).unwrap();
        fs::create_dir_all(r.join("pages")).unwrap();
        symlink(out.join("secret.json"), r.join("pages/[id].json")).unwrap();
        for pat in ["linked-out/*.json", "pages/[id].json"] {
            assert!(
                expand(&r, &[pat])
                    .expect_err(pat)
                    .to_string()
                    .contains("outside the project root")
            );
        }
    }

    #[test]
    fn capabilities_table_uses_dynamic_widths_and_full_provenance() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let entry = r.join("src/cli.js");
        write(
            &entry,
            "const fs = require('node:fs');\n\
             console.log(typeof fs, typeof performance, typeof fetch, typeof WebAssembly);\n\
             new TextDecoder('shift_jis');\n",
        );
        let common = CommonOptions {
            entry: Some(entry),
            with: vec!["dns".into()],
            root: Some(r.to_path_buf()),
            no_config: true,
            ..Default::default()
        };
        let a = analyze_entry(&common, None).unwrap();
        let table =
            format_capabilities_table(&a.analysis, &a.capabilities, &common.with, false, &a.root);
        let lines: Vec<&str> = table.lines().collect();
        let col = lines[0].find("required by").expect("header");
        for line in &lines[1..] {
            assert!(
                !line.trim_end().ends_with("  -"),
                "unknown `-` in {line}\n{table}"
            );
            assert!(
                line.len() > col && &line[col - 2..col] == "  ",
                "drifted: {line}\n{table}"
            );
        }
        let cli = Path::new("src").join("cli.js").display().to_string();
        let wasm_reason = format!("global WebAssembly ({cli})");
        let encoding_reason = format!("TextDecoder(encoding) ({cli})");
        let fetch_reason = format!("global fetch ({cli})");
        let perf_reason = format!("global performance ({cli})");
        for (m, needles) in [
            ("fs", vec![cli.as_str()]),
            ("dns", vec!["(--with)"]),
            ("buffer", vec!["(ambient)"]),
            ("wasm", vec![wasm_reason.as_str()]),
            ("encoding", vec![encoding_reason.as_str()]),
            ("fetch", vec![fetch_reason.as_str()]),
            ("perf_hooks", vec![perf_reason.as_str()]),
            ("stream", vec!["via fetch"]),
            ("querystring", vec!["via "]),
        ] {
            let row = lines
                .iter()
                .find(|l| l.split_whitespace().next() == Some(m))
                .expect(m);
            for n in needles {
                assert!(row.contains(n), "missing {n:?} in {row}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn expand_includes_and_provenance_work_under_a_symlinked_project_root() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let real_parent = dir.path().join("private/var");
        let real_proj = real_parent.join("proj[1]");
        write(&real_parent.join("outside.txt"), "secret");
        write(
            &real_proj.join("node_modules/@babel/preset-typescript/lib/index.js"),
            "module.exports = 1;\n",
        );
        write(&real_proj.join("assets/a.json"), "{}");
        write(
            &real_proj.join("src/cli.js"),
            "const fs = require('node:fs');\nconsole.log(typeof fs);\n",
        );

        let link_parent = dir.path().join("var");
        symlink(&real_parent, &link_parent).unwrap();
        let link_proj = link_parent.join("proj[1]");
        let canonical_proj = thinpack_resolve::FileSystem::realpath(&HostFs, &real_proj).unwrap();

        // Canonicalized absolute paths (like Babel config discovery on macOS) and globs succeed.
        let preset_files = expand_includes(
            &link_proj,
            &[canonical_proj.join("node_modules/@babel/preset-typescript")],
        )
        .unwrap();
        assert_eq!(
            preset_files,
            vec![normalize(
                &link_proj.join("node_modules/@babel/preset-typescript/lib/index.js")
            )]
        );
        let glob_files =
            expand_includes(&link_proj, &[canonical_proj.join("assets/*.json")]).unwrap();
        assert_eq!(
            glob_files,
            vec![normalize(&link_proj.join("assets/a.json"))]
        );
        // Non-canonical include under a canonical root also succeeds.
        let alias_files =
            expand_includes(&canonical_proj, &[link_proj.join("assets/a.json")]).unwrap();
        assert_eq!(
            alias_files,
            vec![normalize(&canonical_proj.join("assets/a.json"))]
        );
        // Escapes outside the canonical root remain rejected.
        let err = expand_includes(&link_proj, &[canonical_proj.join("../outside.txt")])
            .expect_err("outside path must be rejected");
        assert!(
            err.to_string().contains("outside the project root"),
            "{err}"
        );

        // Provenance strips canonicalized paths cleanly against the symlinked root.
        let common = CommonOptions {
            entry: Some(link_proj.join("src/cli.js")),
            root: Some(link_proj),
            no_config: true,
            ..Default::default()
        };
        let analyzed = analyze_entry(&common, None).unwrap();
        let table = format_capabilities_table(
            &analyzed.analysis,
            &analyzed.capabilities,
            &[],
            false,
            &analyzed.root,
        );
        let fs_row = table
            .lines()
            .find(|line| line.split_whitespace().next() == Some("fs"))
            .expect("fs capability row");
        assert!(fs_row.ends_with("src/cli.js"), "{fs_row}");
        assert!(!fs_row.contains("private/var"), "{fs_row}");
    }
}
