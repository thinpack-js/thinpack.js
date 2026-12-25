//! Shared package-boundary and specifier classification helpers.

use std::path::{Path, PathBuf};

use thinpack_resolve::Resolver;

/// Whether `specifier` names a package rather than a relative, absolute,
/// subpath-import, or builtin module, so `allow_missing` matching and
/// package lookups treat it consistently.
pub(crate) fn is_package_specifier(specifier: &str) -> bool {
    !specifier.is_empty()
        && !specifier.starts_with('.')
        && !specifier.starts_with('/')
        && !specifier.starts_with('\\')
        && !specifier.starts_with('#')
        && !specifier.starts_with("node:")
        && !Path::new(specifier).is_absolute()
}

/// Returns the nearest ancestor directory of `path` (starting at its parent)
/// matching `predicate`, stopping without matching if `stop` holds for an
/// ancestor.
pub(crate) fn find_ancestor_dir(
    path: &Path,
    predicate: impl Fn(&Path) -> bool,
    stop: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    let mut current = path.parent()?;
    loop {
        if predicate(current) {
            return Some(current.to_path_buf());
        }
        if stop(current) {
            return None;
        }
        let parent = current.parent()?;
        if parent == current {
            return None;
        }
        current = parent;
    }
}

/// The installed package directory containing `path`, when `path` lives under
/// `node_modules`.
pub(crate) fn installed_package_root(path: &Path) -> Option<PathBuf> {
    if !thinpack_resolve::is_under_node_modules(path) {
        return None;
    }
    let components: Vec<_> = path.components().collect();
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
    Some(components[..end].iter().collect())
}

/// The root `package.json` of the dependency package containing `path`, when
/// `path` lives under `node_modules`. The resolver reads manifests for bare
/// package resolution, but a package entered through a direct bin/subpath path
/// can still probe its own `package.json` at run time.
pub(crate) fn installed_package_manifest(path: &Path) -> Option<PathBuf> {
    installed_package_root(path).map(|root| root.join("package.json"))
}

/// Whether `dir` is an installed package root under `node_modules` with a
/// `package.json`.
pub(crate) fn is_installed_package_root(dir: &Path, resolver: &Resolver<'_>) -> bool {
    thinpack_resolve::is_under_node_modules(dir)
        && resolver.is_dir(dir)
        && resolver.is_file(&dir.join("package.json"))
}

/// The installed package root of `path` when it lives under `node_modules` and
/// has a `package.json`.
pub(crate) fn package_fallback_root(path: &Path, resolver: &Resolver<'_>) -> Option<PathBuf> {
    let root = installed_package_root(path)?;
    is_installed_package_root(&root, resolver).then_some(root)
}

/// The package root containing `path`, including an application package outside
/// `node_modules`.
pub(crate) fn module_package_root(path: &Path, resolver: &Resolver<'_>) -> Option<PathBuf> {
    if let Some(root) = package_fallback_root(path, resolver) {
        return Some(root);
    }
    find_ancestor_dir(
        path,
        |dir| resolver.is_file(&dir.join("package.json")),
        |_| false,
    )
}

/// The nearest package root containing `path`, falling back to its parent
/// directory when no `package.json` exists.
pub(crate) fn package_boundary(path: &Path, resolver: &Resolver<'_>) -> PathBuf {
    module_package_root(path, resolver).unwrap_or_else(|| {
        path.parent()
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf()
    })
}

/// Resolve an installed dependency package root from `from`.
pub(crate) fn resolve_package_root(
    name: &str,
    from: &Path,
    resolver: &Resolver<'_>,
) -> Option<PathBuf> {
    if !is_package_specifier(name) {
        return None;
    }
    let package = Path::new(name);
    for lookup in thinpack_resolve::node_module_paths(from) {
        let root = lookup.join(package);
        if resolver.is_dir(&root) && resolver.is_file(&root.join("package.json")) {
            return Some(resolver.realpath(&root).unwrap_or(root));
        }
    }
    None
}
