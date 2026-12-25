use std::borrow::Cow;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use thinpack_analyze::{
    Analysis, DirectoryExpansion, StaticDir, StaticDirPolicy, TargetPlatform, Warning, WarningHint,
    analyze_roots_with_directories_for_target, discover_babel_config_packages,
};
use thinpack_caps::Module;
use thinpack_link::Target;
use thinpack_resolve::{HostFs, normalize};
use walkdir::WalkDir;

use crate::options::Options;
use crate::root::project_root;

pub(crate) struct Analyzed {
    pub entry: PathBuf,
    pub root: PathBuf,
    pub target: Option<Target>,
    pub analysis: Analysis,
    pub capabilities: Vec<&'static Module>,
}

pub(crate) fn analyze_entry(options: &Options, pack: bool) -> Result<Analyzed> {
    // `absolute` keeps `..` components; a manifest record built from them would
    // never match the runtime's normalized lookup, so the whole pipeline works
    // on lexically clean paths.
    let entry = normalize(&std::path::absolute(&options.entry)?);
    match std::fs::metadata(&entry) {
        Ok(metadata) if metadata.is_dir() => {
            bail!(
                "entry {} is a directory, not a file",
                options.entry.display()
            );
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            bail!("entry file not found: {}", options.entry.display());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("cannot read entry file {}", options.entry.display()));
        }
    }
    let root = project_root(&entry, options.root.as_deref())?;
    let allow_missing: BTreeSet<String> = options.allow_missing.iter().cloned().collect();
    let mut include_roots = options.include.clone();
    include_roots.extend(discover_babel_config_packages(&root));
    let included = expand_includes(&root, &include_roots)?;
    let directories = ProjectDirectories { root: &root };
    let (target, platform) = if pack {
        let target = crate::link_kit::resolve_target(options.target, options.link_kit.as_deref())?;
        let platform = TargetPlatform::new(
            target.node_platform(),
            target.node_arch(),
            target.node_libc(),
        );
        (Some(target), platform)
    } else {
        (None, TargetPlatform::host())
    };
    let mut analysis = analyze_roots_with_directories_for_target(
        &entry,
        &included,
        &HostFs,
        &allow_missing,
        &options.conditions,
        &directories,
        platform,
    )
    .map_err(|error| anyhow!(format_analysis_error(&error)))?;
    if pack {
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
        report_warning(&message, options.strict && warning.strict)?;
    }
    let capabilities = apply_overrides(&analysis, options)?;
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
        Some(WarningHint::IncludeDynamicFiles) => Cow::Owned(format!(
            "{}; add computed local files with `--include <path>` (relative to the project root)",
            warning.message
        )),
        Some(WarningHint::IncludeOrAsset) => Cow::Owned(format!(
            "{}; add it with `--include <path>` or `--asset <path>`",
            warning.message
        )),
        Some(WarningHint::IncludeOrAssetPath(path)) => Cow::Owned(format!(
            "{}; add {} with `--include <path>` or `--asset <path>`",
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
        // be reached from `/app`. Leave it to the host.
        if !directory.starts_with(self.root) {
            return Ok(DirectoryExpansion::skipped("is outside the project root"));
        }
        if !expandable_scan(self.root, &directory) {
            return Ok(DirectoryExpansion::skipped(
                "is the project root, a package root, node_modules, or a symlink",
            ));
        }
        let mut expansion = DirectoryExpansion::default();
        if data {
            let data_filter = filter.is_runtime_package().then_some(filter);
            collect_files(&directory, false, data_filter, false, &mut expansion.data)?;
        }
        if modules {
            collect_files(
                &directory,
                false,
                Some(filter),
                true,
                &mut expansion.modules,
            )?;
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

fn expand_includes(root: &Path, includes: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let root = normalize(root);
    let mut files = Vec::new();
    for include in includes {
        let joined = if include.is_absolute() {
            include.clone()
        } else {
            root.join(include)
        };
        let path = normalize(&joined);
        // A packed executable only sees the virtual `/app` tree, so an include
        // outside the project root would ship as unreachable weight.
        if !path.starts_with(&root) {
            bail!(
                "--include {} resolves to {}, outside the project root {}; \
                 copy the file into the project or pack it with --asset",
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
            collect_files(&path, true, None, false, &mut files)?;
        } else {
            files.push(path);
        }
    }
    files.sort();
    files.dedup();
    Ok(files)
}

/// Collect every regular file under `directory`. An `--include` follows links; an
/// implicitly scanned directory does not, so a link cannot carry host files into
/// the payload. `modules` selects only the filter's module candidates; otherwise
/// every accepted file is data. Package fallback scans also skip tests, docs,
/// declarations, and source maps.
fn collect_files(
    directory: &Path,
    follow_links: bool,
    filter: Option<&StaticDir>,
    modules: bool,
    files: &mut Vec<PathBuf>,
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
        if entry.file_type().is_file()
            && (!modules || filter.is_none_or(|filter| filter.accepts(entry.path())))
        {
            files.push(entry.into_path());
        }
    }
    Ok(())
}

fn apply_overrides(analysis: &Analysis, options: &Options) -> Result<Vec<&'static Module>> {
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
    thinpack_caps::closure_excluding(&roots, &options.without).map_err(anyhow::Error::msg)
}

fn unknown_module(name: &str) -> anyhow::Error {
    anyhow!(
        "unknown module `{name}`\nRun `thinpack capabilities` to see the modules supported by this CLI."
    )
}

pub(crate) fn print_capabilities(
    analysis: &Analysis,
    capabilities: &[&'static Module],
    root: &Path,
) {
    println!("{:<12} {:<28} required by", "module", "builtins");
    for module in capabilities {
        let mut files = BTreeSet::new();
        for builtin in module.builtins {
            if let Some(required_by) = analysis.builtins.get(*builtin) {
                files.extend(required_by);
            }
        }
        let required_by: Vec<String> = files
            .iter()
            .map(|file| {
                file.strip_prefix(root)
                    .unwrap_or(file)
                    .display()
                    .to_string()
            })
            .collect();
        println!(
            "{:<12} {:<28} {}",
            module.name,
            module.builtins.join(", "),
            if required_by.is_empty() {
                if module.ambient {
                    "(ambient)".to_owned()
                } else {
                    "-".to_owned()
                }
            } else {
                required_by.join(", ")
            }
        );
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
        collect_files(root, false, None, false, &mut implicit).unwrap();
        assert_eq!(implicit, vec![root.join("sub/data.txt")]);

        let mut explicit = Vec::new();
        collect_files(root, true, None, false, &mut explicit).unwrap();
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
        let error =
            collect_files(root, true, None, false, &mut files).expect_err("loop must error");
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
        assert!(render(Some(WarningHint::IncludePath)).contains("--include <path>"));
        assert!(render(Some(WarningHint::IncludeDynamicFiles)).contains("--include <path>"));

        let asset = render(Some(WarningHint::IncludeOrAsset));
        assert!(asset.contains("--include <path>") && asset.contains("--asset <path>"));

        let specific = render(Some(WarningHint::IncludeOrAssetPath(PathBuf::from(
            "/pkg/prebuilds/linux-x64",
        ))));
        assert!(
            specific.contains("/pkg/prebuilds/linux-x64")
                && specific.contains("--include <path>")
                && specific.contains("--asset <path>")
        );

        let builtin = render(Some(WarningHint::WithBuiltinAndInclude));
        assert!(builtin.contains("--with <module>") && builtin.contains("--include <path>"));

        let install = render(Some(WarningHint::InstallOrInclude));
        assert!(install.contains("install it") && install.contains("--include <path>"));

        let excluded = render(Some(WarningHint::ExcludedMissing));
        assert!(excluded.contains("excluded by --allow-missing"));
    }
}
