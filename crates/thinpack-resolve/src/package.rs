use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use crate::json::{self, Json};
use crate::{Conditions, Error, FileSystem};

/// The validated `package.json` fields used by resolution and packing.
#[derive(Debug)]
pub(crate) struct PackageJson {
    value: Json,
    module_type: Option<bool>,
}

impl PackageJson {
    fn parse(path: &Path, bytes: &[u8]) -> Result<Self, Error> {
        let text = String::from_utf8_lossy(bytes);
        let value = json::parse(&text, |key| {
            matches!(
                key,
                "name"
                    | "main"
                    | "type"
                    | "exports"
                    | "imports"
                    | "bin"
                    | "dependencies"
                    | "optionalDependencies"
                    | "peerDependencies"
                    | "peerDependenciesMeta"
            )
        })
        .map_err(|message| Error::InvalidPackage {
            path: path.to_path_buf(),
            message,
        })?;
        let module_type = match value.get("type") {
            None => None,
            Some(Json::Str(kind)) if kind == "module" => Some(true),
            Some(Json::Str(kind)) if kind == "commonjs" => Some(false),
            Some(other) => {
                return Err(Error::InvalidPackage {
                    path: path.to_path_buf(),
                    message: format!("`type` must be \"module\" or \"commonjs\", got {other:?}"),
                });
            }
        };
        Ok(Self { value, module_type })
    }

    pub(crate) fn name(&self) -> Option<&str> {
        self.value.get("name").and_then(Json::as_str)
    }

    pub(crate) fn main(&self) -> Option<&str> {
        self.value.get("main").and_then(Json::as_str)
    }

    pub(crate) fn exports(&self) -> Option<&Json> {
        self.value.get("exports")
    }

    pub(crate) fn imports(&self) -> Option<&Json> {
        self.value.get("imports")
    }

    fn declares(&self, specifier: &str) -> bool {
        let name = package_name(specifier);
        ["dependencies", "optionalDependencies", "peerDependencies"]
            .into_iter()
            .any(|field| {
                matches!(
                    self.value.get(field),
                    Some(Json::Object(entries))
                        if entries.iter().any(|(dependency, _)| dependency == name)
                )
            })
    }
}

fn read_manifest<P: Pass + ?Sized>(path: &Path, pass: &P) -> Result<Option<Vec<u8>>, Error> {
    if !pass.is_file(path) {
        return Ok(None);
    }
    pass.fs().read(path).map(Some).map_err(|error| Error::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    })
}

/// One resolution pass: a file system and the package manifests it reads.
///
/// A live pass reads a manifest from the file system whenever traversal asks for
/// one. The analysis resolver keeps the manifests it parsed for one build, so
/// analysis and runtime share the traversal while the live runtime carries no
/// cache code.
pub(crate) trait Pass {
    type Fs: FileSystem + ?Sized;

    /// The file system this pass reads.
    fn fs(&self) -> &Self::Fs;

    fn is_file(&self, path: &Path) -> bool {
        self.fs().is_file(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.fs().is_dir(path)
    }

    /// Calls `read` with the parsed manifest at `path`, if the file exists.
    fn with_package<T>(
        &self,
        path: &Path,
        read: impl FnOnce(Option<&PackageJson>) -> T,
    ) -> Result<T, Error>;
}

/// A pass over the live file system, which re-reads every manifest it needs.
pub(crate) struct Live<'a, F: FileSystem + ?Sized> {
    fs: &'a F,
}

impl<'a, F: FileSystem + ?Sized> Live<'a, F> {
    pub(crate) const fn new(fs: &'a F) -> Self {
        Self { fs }
    }
}

impl<F: FileSystem + ?Sized> Pass for Live<'_, F> {
    type Fs = F;

    fn fs(&self) -> &F {
        self.fs
    }

    fn with_package<T>(
        &self,
        path: &Path,
        read: impl FnOnce(Option<&PackageJson>) -> T,
    ) -> Result<T, Error> {
        let bytes = read_manifest(path, self)?;
        let package = bytes
            .as_deref()
            .map(|bytes| PackageJson::parse(path, bytes))
            .transpose()?;
        Ok(read(package.as_ref()))
    }
}

#[derive(Debug)]
struct CachedManifest {
    bytes: Option<Vec<u8>>,
    package: Result<Option<Arc<PackageJson>>, Error>,
}

/// Parsed manifests and the paths read from them during one build pass.
///
/// The cache belongs to one [`crate::Resolver`] and is dropped with it; a
/// [`Live`] pass never allocates one.
#[derive(Debug, Default)]
pub(crate) struct ManifestCache {
    packages: RwLock<BTreeMap<PathBuf, CachedManifest>>,
}

impl ManifestCache {
    fn with_package<T, P: Pass + ?Sized>(
        &self,
        path: &Path,
        pass: &P,
        read: impl FnOnce(Option<&PackageJson>) -> T,
    ) -> Result<T, Error> {
        // Own the handle so the callback can resolve through this cache again.
        let cached = self
            .packages
            .read()
            .unwrap()
            .get(path)
            .map(|manifest| manifest.package.clone());
        let package = if let Some(package) = cached {
            package
        } else {
            let mut packages = self.packages.write().unwrap();
            if let Some(manifest) = packages.get(path) {
                manifest.package.clone()
            } else {
                let bytes = read_manifest(path, pass)?;
                let package = bytes
                    .as_deref()
                    .map(|bytes| PackageJson::parse(path, bytes).map(Arc::new))
                    .transpose();
                packages.insert(
                    path.to_path_buf(),
                    CachedManifest {
                        bytes,
                        package: package.clone(),
                    },
                );
                package
            }
        }?;
        Ok(read(package.as_deref()))
    }

    pub(crate) fn manifests(&self) -> BTreeSet<PathBuf> {
        self.packages
            .read()
            .unwrap()
            .iter()
            .filter(|(_, manifest)| manifest.bytes.is_some())
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub(crate) fn into_contents(self) -> BTreeMap<PathBuf, Vec<u8>> {
        self.packages
            .into_inner()
            .unwrap()
            .into_iter()
            .filter_map(|(path, manifest)| manifest.bytes.map(|bytes| (path, bytes)))
            .collect()
    }
}

impl<'a> Pass for crate::Resolver<'a> {
    type Fs = dyn FileSystem + 'a;

    fn fs(&self) -> &(dyn FileSystem + 'a) {
        self.fs
    }

    fn is_file(&self, path: &Path) -> bool {
        crate::Resolver::is_file(self, path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        crate::Resolver::is_dir(self, path)
    }

    fn with_package<T>(
        &self,
        path: &Path,
        read: impl FnOnce(Option<&PackageJson>) -> T,
    ) -> Result<T, Error> {
        self.manifests.with_package(path, self, read)
    }
}

pub(crate) fn with_package_scope<T, P: Pass + ?Sized>(
    directory: &Path,
    pass: &P,
    read: impl Fn(&Path, &PackageJson) -> T,
) -> Result<Option<T>, Error> {
    for ancestor in directory.ancestors() {
        if ancestor.file_name().is_some_and(crate::is_node_modules) {
            break;
        }
        let manifest = ancestor.join("package.json");
        if let Some(value) = pass.with_package(&manifest, |package| {
            package.map(|package| read(ancestor, package))
        })? {
            return Ok(Some(value));
        }
    }
    Ok(None)
}

fn package_bin(package: &PackageJson, manifest: &Path, name: &str) -> Option<PathBuf> {
    let directory = manifest.parent()?;
    let target = match package.value.get("bin")? {
        Json::Str(target) if package.name() == Some(name) => target,
        Json::Object(entries) => entries
            .iter()
            .rev()
            .filter(|(key, _)| key == name)
            .find_map(|(_, target)| target.as_str())?,
        _ => return None,
    };
    let path = crate::normalize(&directory.join(target));
    path.starts_with(directory).then_some(path)
}

fn optional_names(value: &Json) -> Vec<String> {
    let mut names = Vec::new();
    if let Some(Json::Object(entries)) = value.get("optionalDependencies") {
        names.extend(entries.iter().map(|(name, _)| name.clone()));
    }
    if let Some(Json::Object(entries)) = value.get("peerDependenciesMeta") {
        for (name, meta) in entries {
            if matches!(meta.get("optional"), Some(Json::Bool(true))) {
                names.push(name.clone());
            }
        }
    }
    names
}

/// The executable target declared as `name` by the package manifest at `manifest`.
///
/// The target is resolved against the package directory; a target that leaves the
/// package is ignored. The caller decides whether the target is code or data.
///
/// # Errors
///
/// Returns the manifest read and parse errors.
pub fn declared_bin(
    manifest: &Path,
    name: &str,
    fs: &(impl FileSystem + ?Sized),
) -> Result<Option<PathBuf>, Error> {
    declared_bin_in(manifest, name, &Live::new(fs))
}

pub(crate) fn declared_bin_in<P: Pass + ?Sized>(
    manifest: &Path,
    name: &str,
    pass: &P,
) -> Result<Option<PathBuf>, Error> {
    pass.with_package(manifest, |package| {
        package.and_then(|package| package_bin(package, manifest, name))
    })
}

/// The optional dependency names declared by the nearest package scope above `path`.
///
/// `optionalDependencies` and optional `peerDependenciesMeta` both count. Read once per
/// analyzed file so a resolved package outside the project root can still be classified
/// as optional.
pub fn optional_dependencies(path: &Path, fs: &(impl FileSystem + ?Sized)) -> Vec<String> {
    optional_dependencies_in(path, &Live::new(fs))
}

pub(crate) fn optional_dependencies_in<P: Pass + ?Sized>(path: &Path, pass: &P) -> Vec<String> {
    path.parent()
        .and_then(|directory| {
            with_package_scope(directory, pass, |_, package| optional_names(&package.value))
                .ok()
                .flatten()
        })
        .unwrap_or_default()
}

/// Whether the nearest package scope above `path` declares `specifier` in its
/// runtime dependencies, optional dependencies or peer dependencies.
///
/// Returns `None` when there is no readable package scope above `path`.
pub(crate) fn declared_dependency_in<P: Pass + ?Sized>(
    path: &Path,
    specifier: &str,
    pass: &P,
) -> Option<bool> {
    path.parent().and_then(|directory| {
        with_package_scope(directory, pass, |_, package| package.declares(specifier))
            .ok()
            .flatten()
    })
}

#[must_use]
pub fn is_optional_dependency(specifier: &str, optional: &[String]) -> bool {
    let name = package_name(specifier);
    optional.iter().any(|entry| entry == name)
}

pub fn declares_optional(specifier: &str, path: &Path, fs: &(impl FileSystem + ?Sized)) -> bool {
    is_optional_dependency(specifier, &optional_dependencies(path, fs))
}

#[must_use]
pub fn package_name(specifier: &str) -> &str {
    split_package(specifier).0
}

pub(crate) fn split_package(specifier: &str) -> (&str, &str) {
    let name_end = if specifier.starts_with('@') {
        specifier.find('/').map_or(specifier.len(), |scope| {
            specifier[scope + 1..]
                .find('/')
                .map_or(specifier.len(), |name| scope + 1 + name)
        })
    } else {
        specifier.find('/').unwrap_or(specifier.len())
    };

    (
        &specifier[..name_end],
        specifier[name_end..].trim_start_matches('/'),
    )
}

pub(crate) fn resolve_subpath(
    exports: &Json,
    subpath: &str,
    conditions: &Conditions,
) -> Option<String> {
    if let Some(map) = exports.subpath_map() {
        let key = if subpath.is_empty() {
            ".".to_owned()
        } else {
            format!("./{subpath}")
        };
        if let Some(target) = lookup_exact(map, &key) {
            return resolve_target(target, conditions, strip_relative);
        }
        return lookup_pattern(map, &key, conditions);
    }

    if !subpath.is_empty() {
        return None;
    }
    resolve_target(exports, conditions, strip_relative)
}

fn lookup_exact<'a>(map: &'a [(String, Json)], key: &str) -> Option<&'a Json> {
    map.iter()
        .find(|(pattern, _)| pattern == key)
        .map(|(_, target)| target)
}

fn lookup_pattern(map: &[(String, Json)], key: &str, conditions: &Conditions) -> Option<String> {
    lookup_star(map, key, &|target| {
        resolve_target(target, conditions, strip_relative)
    })
}

fn lookup_star(
    map: &[(String, Json)],
    key: &str,
    resolve: &dyn Fn(&Json) -> Option<String>,
) -> Option<String> {
    let mut best: Option<(&str, &str, &Json)> = None;
    for (pattern, target) in map {
        let Some((prefix, suffix)) = pattern.split_once('*') else {
            continue;
        };
        if !key.starts_with(prefix) || !key.ends_with(suffix) {
            continue;
        }
        if key.len() < prefix.len() + suffix.len() {
            continue;
        }
        // Node compares the prefix first, then the whole pattern, so
        // `./x/*.js` wins over `./x/*` for `./x/a.js`.
        if best.is_none_or(|(best_prefix, best_suffix, _)| {
            (prefix.len(), suffix.len()) > (best_prefix.len(), best_suffix.len())
        }) {
            best = Some((prefix, suffix, target));
        }
    }
    let (prefix, suffix, target) = best?;
    let star = &key[prefix.len()..key.len() - suffix.len()];
    resolve(target).map(|path| path.replace('*', star))
}

fn resolve_target(
    value: &Json,
    conditions: &Conditions,
    parse_path: impl Fn(&str) -> Option<String> + Copy,
) -> Option<String> {
    match value {
        Json::Str(target) => parse_path(target),
        Json::Array(targets) => targets
            .iter()
            .find_map(|target| resolve_target(target, conditions, parse_path)),
        Json::Object(entries) => entries.iter().find_map(|(condition, target)| {
            conditions
                .accepts(condition)
                .then(|| resolve_target(target, conditions, parse_path))
                .flatten()
        }),
        _ => None,
    }
}

pub(crate) fn resolve_import(
    imports: &Json,
    specifier: &str,
    conditions: &Conditions,
) -> Option<String> {
    let map = imports.object_map()?;
    let resolve = |target: &Json| resolve_target(target, conditions, |path| Some(path.to_owned()));
    if let Some(target) = lookup_exact(map, specifier) {
        return resolve(target);
    }
    lookup_star(map, specifier, &resolve)
}

fn strip_relative(target: &str) -> Option<String> {
    let relative = target.strip_prefix("./")?;
    if relative.split('/').any(|segment| segment == "..") {
        return None;
    }
    Some(relative.to_owned())
}

/// The `type` of the nearest package scope.
///
/// `Some(true)` is `module`, `Some(false)` is `commonjs`, and `None` means the field
/// is absent or there is no package.json. Node's syntax detection only applies to the
/// `None` case.
///
/// # Errors
///
/// Returns the manifest read and parse errors from the package scope walk.
pub fn package_type(path: &Path, fs: &(impl FileSystem + ?Sized)) -> Result<Option<bool>, Error> {
    path.parent().map_or(Ok(None), |directory| {
        package_type_in(directory, &Live::new(fs))
    })
}

pub(crate) fn package_type_in<P: Pass + ?Sized>(
    directory: &Path,
    pass: &P,
) -> Result<Option<bool>, Error> {
    Ok(with_package_scope(directory, pass, |_, package| package.module_type)?.flatten())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exports(source: &str) -> Json {
        json::parse(source, |_| true).unwrap()
    }

    #[test]
    fn resolves_root_string() {
        let value = exports(r#""./index.js""#);
        assert_eq!(
            resolve_subpath(&value, "", &Conditions::require()).as_deref(),
            Some("index.js")
        );
        assert_eq!(resolve_subpath(&value, "sub", &Conditions::require()), None);
    }

    #[test]
    fn follows_condition_order() {
        let value = exports(r#"{"import": "./esm.js", "default": "./cjs.js"}"#);
        assert_eq!(
            resolve_subpath(&value, "", &Conditions::require()).as_deref(),
            Some("cjs.js")
        );
    }

    #[test]
    fn resolves_subpath_map_and_patterns() {
        let value = exports(r#"{"./a": "./a.js", "./lib/*": "./src/*.js"}"#);
        assert_eq!(
            resolve_subpath(&value, "a", &Conditions::require()).as_deref(),
            Some("a.js")
        );
        assert_eq!(
            resolve_subpath(&value, "lib/x", &Conditions::require()).as_deref(),
            Some("src/x.js")
        );
        assert_eq!(
            resolve_subpath(&value, "other", &Conditions::require()),
            None
        );
    }

    #[test]
    fn prefers_the_longer_pattern_when_prefixes_match() {
        let value = exports(r#"{"./x/*": "./old/*.js", "./x/*.js": "./new/*.js"}"#);
        assert_eq!(
            resolve_subpath(&value, "x/a.js", &Conditions::require()).as_deref(),
            Some("new/a.js")
        );
    }

    #[test]
    fn rejects_escaping_targets() {
        let value = exports(r#""../outside.js""#);
        assert_eq!(resolve_subpath(&value, "", &Conditions::require()), None);
    }
}
