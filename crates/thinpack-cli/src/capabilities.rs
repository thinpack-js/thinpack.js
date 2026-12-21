use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Result, anyhow, bail};
use thinpack_analyze::{
    Analysis, DirectoryExpansion, StaticDir, StaticDirPolicy, TargetPlatform,
    analyze_roots_with_directories_for_target,
};
use thinpack_caps::Module;
use thinpack_resolve::{HostFs, Resolver, normalize};
use walkdir::WalkDir;

use crate::options::Options;
use crate::root::project_root;

pub(crate) struct Analyzed {
    pub entry: PathBuf,
    pub root: PathBuf,
    pub analysis: Analysis,
    pub capabilities: Vec<&'static Module>,
}

pub(crate) fn analyze_entry(options: &Options, pack: bool) -> Result<Analyzed> {
    // `absolute` keeps `..` components; a manifest record built from them would
    // never match the runtime's normalized lookup, so the whole pipeline works
    // on lexically clean paths.
    let entry = normalize(&std::path::absolute(&options.entry)?);
    let root = project_root(&entry, options.root.as_deref())?;
    let allow_missing: BTreeSet<String> = options.allow_missing.iter().cloned().collect();
    let mut include_roots = options.include.clone();
    include_roots.extend(discover_babel_config_packages(&root));
    let included = expand_includes(&root, &include_roots)?;
    let directories = ProjectDirectories { root: &root };
    let target = if pack {
        let target = crate::link_kit::resolve_target(options.target, options.link_kit.as_deref())?;
        TargetPlatform::new(
            target.node_platform(),
            target.node_arch(),
            target.node_libc(),
        )
    } else {
        TargetPlatform::host()
    };
    let mut analysis = analyze_roots_with_directories_for_target(
        &entry,
        &included,
        &HostFs,
        &allow_missing,
        &options.conditions,
        &directories,
        target,
    )?;
    if pack {
        // A module outside the root cannot be reached from the payload. Pack leaves
        // optional ones out; the warning belongs with the other optional warnings so
        // `--strict` and `--list-capabilities` treat it like the rest.
        for path in &analysis.files {
            if !path.starts_with(&root) && !analysis.required.contains(path) {
                analysis.warnings.push(thinpack_analyze::Warning {
                    message: format!(
                        "{}: optional module resolves outside the project root {}; it is left out of the payload and the app must handle its absence (pass --root <path> to include it)",
                        path.display(),
                        root.display()
                    ),
                    strict: false,
                });
            }
        }
    }
    for warning in &analysis.warnings {
        if options.strict && warning.strict {
            bail!(
                "{}\n(--strict turns this warning into an error)",
                warning.message
            );
        }
        eprintln!("warning: {}", warning.message);
    }
    let capabilities = apply_overrides(&analysis, options)?;
    Ok(Analyzed {
        entry,
        root,
        analysis,
        capabilities,
    })
}

/// Babel resolves preset and plugin package names written in its JSON config
/// relative to the config directory. A standalone pack has to carry those
/// packages even though no JavaScript module imports them statically.
fn discover_babel_config_packages(root: &Path) -> Vec<PathBuf> {
    let config_path = [".babelrc", ".babelrc.json", "babel.config.json"]
        .into_iter()
        .map(|name| root.join(name))
        .find(|path| path.is_file());
    let Some(config_path) = config_path else {
        return Vec::new();
    };
    let Ok(bytes) = std::fs::read(&config_path) else {
        return Vec::new();
    };
    let Ok(config) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let resolver = Resolver::new(&HostFs);
    let mut packages = Vec::new();
    for (field, kind) in [("presets", "preset"), ("plugins", "plugin")] {
        let Some(entries) = config.get(field).and_then(serde_json::Value::as_array) else {
            continue;
        };
        for entry in entries {
            let name = match entry {
                serde_json::Value::String(name) => name.as_str(),
                serde_json::Value::Array(items) => {
                    let Some(name) = items.first().and_then(serde_json::Value::as_str) else {
                        continue;
                    };
                    name
                }
                _ => continue,
            };
            if name.starts_with('.') || name.starts_with('/') {
                continue;
            }
            let specifier = standardize_babel_package(kind, name);
            let Ok(entry_path) = resolver.resolve_path(&specifier, &config_path) else {
                continue;
            };
            let package_name = thinpack_resolve::package_name(&specifier);
            let package_path = Path::new(package_name);
            let Some(directory) = entry_path.parent().and_then(|parent| {
                parent.ancestors().find(|ancestor| {
                    ancestor.ends_with(package_path) && ancestor.join("package.json").is_file()
                })
            }) else {
                continue;
            };
            let directory = directory.to_path_buf();
            if !packages.contains(&directory) {
                packages.push(directory);
            }
        }
    }
    packages
}

fn standardize_babel_package(kind: &str, name: &str) -> String {
    let name = name.strip_prefix("module:").unwrap_or(name);
    if let Some(rest) = name.strip_prefix("@babel/") {
        if rest.starts_with(&format!("{kind}-")) {
            return name.to_owned();
        }
        return format!("@babel/{kind}-{rest}");
    }
    if name.starts_with('@') {
        let Some((scope, package)) = name.split_once('/') else {
            return format!("{name}/babel-{kind}");
        };
        let marker = format!("babel-{kind}");
        if package.starts_with(&format!("{kind}-")) || package.contains(&marker) {
            return name.to_owned();
        }
        return format!("{scope}/babel-{kind}-{package}");
    }
    let prefix = format!("babel-{kind}-");
    if name.starts_with(&prefix) {
        name.to_owned()
    } else {
        format!("{prefix}{name}")
    }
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

    let capabilities = thinpack_caps::closure(&roots).map_err(anyhow::Error::msg)?;
    for name in &options.without {
        if thinpack_caps::module(name).is_none() {
            return Err(unknown_module(name));
        }
        if !capabilities.iter().any(|module| module.name == name) {
            bail!("module `{name}` is not part of this build");
        }
    }
    if options.without.is_empty() {
        Ok(capabilities)
    } else {
        thinpack_caps::closure_excluding(&roots, &options.without).map_err(anyhow::Error::msg)
    }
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
}
