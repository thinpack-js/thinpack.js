use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use rustc_hash::{FxHashMap, FxHashSet};
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use crate::{Conditions, EntryKind, Error, FileSystem};

/// A JSON value inside `package.json`'s `exports` or `imports` field, preserving
/// object key order because Node evaluates conditional exports in declaration order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ExportValue {
    Null,
    Str(String),
    Array(Vec<Self>),
    Object(Vec<(String, Self)>),
}

impl ExportValue {
    pub(crate) const fn object_map(&self) -> Option<&[(String, Self)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    pub(crate) fn subpath_map(&self) -> Option<&[(String, Self)]> {
        match self {
            Self::Object(entries) if entries.iter().all(|(key, _)| key.starts_with('.')) => {
                Some(entries.as_slice())
            }
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for ExportValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ExportVisitor;

        impl<'de> Visitor<'de> for ExportVisitor {
            type Value = ExportValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON value")
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ExportValue::Null)
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ExportValue::Null)
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ExportValue::Null)
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ExportValue::Null)
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ExportValue::Null)
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(ExportValue::Str(value.to_owned()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(ExportValue::Str(value))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(ExportValue::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries: Vec<(String, ExportValue)> =
                    Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((key, value)) = map.next_entry::<String, ExportValue>()? {
                    // Match JS `JSON.parse`: keep first-seen key order while taking the last value.
                    if let Some((_, existing)) = entries
                        .iter_mut()
                        .find(|(existing_key, _)| *existing_key == key)
                    {
                        *existing = value;
                    } else {
                        entries.push((key, value));
                    }
                }
                Ok(ExportValue::Object(entries))
            }
        }

        deserializer.deserialize_any(ExportVisitor)
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum MaybeString {
    Str(String),
    Other(IgnoredAny),
}

impl MaybeString {
    fn into_option(self) -> Option<String> {
        match self {
            Self::Str(value) => Some(value),
            Self::Other(_) => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(value) => Some(value),
            Self::Other(_) => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum MaybeBool {
    Bool(bool),
    Other(IgnoredAny),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum BinField {
    Single(String),
    Map(FxHashMap<String, MaybeString>),
    Other(IgnoredAny),
}

struct PeerMeta {
    optional: bool,
}

impl<'de> Deserialize<'de> for PeerMeta {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PeerMetaVisitor;

        impl<'de> Visitor<'de> for PeerMetaVisitor {
            type Value = PeerMeta;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a peerDependenciesMeta entry")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut optional = false;
                while let Some(key) = map.next_key::<String>()? {
                    if key == "optional" {
                        optional = matches!(map.next_value::<MaybeBool>()?, MaybeBool::Bool(true));
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(PeerMeta { optional })
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(PeerMeta { optional: false })
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(PeerMeta { optional: false })
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(PeerMeta { optional: false })
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(PeerMeta { optional: false })
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(PeerMeta { optional: false })
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(PeerMeta { optional: false })
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(PeerMeta { optional: false })
            }
        }

        deserializer.deserialize_any(PeerMetaVisitor)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PeerMetaMap {
    Map(BTreeMap<String, PeerMeta>),
    Other(IgnoredAny),
}

impl PeerMetaMap {
    fn into_optional_names(self) -> Vec<String> {
        match self {
            Self::Map(entries) => entries
                .into_iter()
                .filter_map(|(name, meta)| meta.optional.then_some(name))
                .collect(),
            Self::Other(_) => Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPackageType {
    Str(String),
    Other(serde_json::Value),
}

/// Extracts only the keys of a JSON dependency object, skipping version values
/// with [`IgnoredAny`] and tolerating non-object values.
struct ObjectKeys(Vec<String>);

impl<'de> Deserialize<'de> for ObjectKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectKeysVisitor;

        impl<'de> Visitor<'de> for ObjectKeysVisitor {
            type Value = ObjectKeys;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a dependency map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut keys = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((key, _)) = map.next_entry::<String, IgnoredAny>()? {
                    keys.push(key);
                }
                Ok(ObjectKeys(keys))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(ObjectKeys(Vec::new()))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(ObjectKeys(Vec::new()))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(ObjectKeys(Vec::new()))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(ObjectKeys(Vec::new()))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(ObjectKeys(Vec::new()))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(ObjectKeys(Vec::new()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(ObjectKeys(Vec::new()))
            }
        }

        deserializer.deserialize_any(ObjectKeysVisitor)
    }
}

enum PackageField {
    Name,
    Main,
    Type,
    Exports,
    Imports,
    Bin,
    Dependencies,
    OptionalDependencies,
    PeerDependencies,
    PeerDependenciesMeta,
    Ignore,
}

impl<'de> Deserialize<'de> for PackageField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct FieldVisitor;

        impl Visitor<'_> for FieldVisitor {
            type Value = PackageField;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a package.json field name")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(match value {
                    "name" => PackageField::Name,
                    "main" => PackageField::Main,
                    "type" => PackageField::Type,
                    "exports" => PackageField::Exports,
                    "imports" => PackageField::Imports,
                    "bin" => PackageField::Bin,
                    "dependencies" => PackageField::Dependencies,
                    "optionalDependencies" => PackageField::OptionalDependencies,
                    "peerDependencies" => PackageField::PeerDependencies,
                    "peerDependenciesMeta" => PackageField::PeerDependenciesMeta,
                    _ => PackageField::Ignore,
                })
            }
        }

        deserializer.deserialize_identifier(FieldVisitor)
    }
}

struct RawPackageJson {
    name: Option<String>,
    main: Option<String>,
    package_type: Option<RawPackageType>,
    exports: Option<ExportValue>,
    imports: Option<ExportValue>,
    bin: Option<BinField>,
    declared_deps: FxHashSet<String>,
    optional_deps: Vec<String>,
}

impl<'de> Deserialize<'de> for RawPackageJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PackageVisitor;

        impl<'de> Visitor<'de> for PackageVisitor {
            type Value = RawPackageJson;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a package.json object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name = None;
                let mut main = None;
                let mut package_type = None;
                let mut exports = None;
                let mut imports = None;
                let mut bin = None;
                let mut dependencies = Vec::new();
                let mut optional_dependencies = Vec::new();
                let mut peer_dependencies = Vec::new();
                let mut optional_peers = Vec::new();

                while let Some(field) = map.next_key::<PackageField>()? {
                    match field {
                        PackageField::Name => name = map.next_value::<MaybeString>()?.into_option(),
                        PackageField::Main => main = map.next_value::<MaybeString>()?.into_option(),
                        PackageField::Type => {
                            package_type = Some(map.next_value::<RawPackageType>()?);
                        }
                        PackageField::Exports => {
                            exports = map.next_value::<Option<ExportValue>>()?;
                        }
                        PackageField::Imports => {
                            imports = Some(map.next_value::<ExportValue>()?);
                        }
                        PackageField::Bin => bin = Some(map.next_value::<BinField>()?),
                        PackageField::Dependencies => {
                            dependencies = map.next_value::<ObjectKeys>()?.0;
                        }
                        PackageField::OptionalDependencies => {
                            optional_dependencies = map.next_value::<ObjectKeys>()?.0;
                        }
                        PackageField::PeerDependencies => {
                            peer_dependencies = map.next_value::<ObjectKeys>()?.0;
                        }
                        PackageField::PeerDependenciesMeta => {
                            optional_peers = map.next_value::<PeerMetaMap>()?.into_optional_names();
                        }
                        PackageField::Ignore => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }

                let mut declared_deps = FxHashSet::default();
                declared_deps.extend(dependencies);
                declared_deps.extend(peer_dependencies);
                declared_deps.extend(optional_dependencies.iter().cloned());

                let mut optional_deps = optional_dependencies;
                optional_deps.extend(optional_peers);

                Ok(RawPackageJson {
                    name,
                    main,
                    package_type,
                    exports,
                    imports,
                    bin,
                    declared_deps,
                    optional_deps,
                })
            }
        }

        deserializer.deserialize_map(PackageVisitor)
    }
}

/// The validated `package.json` fields used by resolution and packing.
#[derive(Debug)]
pub(crate) struct PackageJson {
    name: Option<String>,
    main: Option<String>,
    module_type: Option<bool>,
    exports: Option<ExportValue>,
    imports: Option<ExportValue>,
    bin: Option<BinField>,
    declared_deps: FxHashSet<String>,
    optional_deps: Vec<String>,
}

impl PackageJson {
    fn parse(path: &Path, bytes: &[u8]) -> Result<Self, Error> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let raw: RawPackageJson =
            serde_json::from_slice(bytes).map_err(|error| Error::InvalidPackage {
                path: path.to_path_buf(),
                message: error.to_string(),
            })?;
        let module_type = match raw.package_type {
            None => None,
            Some(RawPackageType::Str(kind)) if kind == "module" => Some(true),
            Some(RawPackageType::Str(kind)) if kind == "commonjs" => Some(false),
            Some(RawPackageType::Str(other)) => {
                return Err(Error::InvalidPackage {
                    path: path.to_path_buf(),
                    message: format!("`type` must be \"module\" or \"commonjs\", got {other:?}"),
                });
            }
            Some(RawPackageType::Other(other)) => {
                return Err(Error::InvalidPackage {
                    path: path.to_path_buf(),
                    message: format!("`type` must be \"module\" or \"commonjs\", got {other}"),
                });
            }
        };
        Ok(Self {
            name: raw.name,
            main: raw.main,
            module_type,
            exports: raw.exports,
            imports: raw.imports,
            bin: raw.bin,
            declared_deps: raw.declared_deps,
            optional_deps: raw.optional_deps,
        })
    }

    pub(crate) fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub(crate) fn main(&self) -> Option<&str> {
        self.main.as_deref()
    }

    pub(crate) const fn exports(&self) -> Option<&ExportValue> {
        self.exports.as_ref()
    }

    pub(crate) const fn imports(&self) -> Option<&ExportValue> {
        self.imports.as_ref()
    }

    fn declares(&self, specifier: &str) -> bool {
        self.declared_deps.contains(package_name(specifier))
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

/// Whether a `package.json` exists at a given directory and, if so, what its
/// `type` field declares (`Some(true)` for `"module"`, `Some(false)` for
/// `"commonjs"`, `None` when omitted).
#[derive(Clone, Copy)]
pub(crate) enum ManifestType {
    Missing,
    Present(Option<bool>),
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

    fn entry_kind(&self, path: &Path) -> EntryKind {
        self.fs().entry_kind(path)
    }

    /// Calls `read` with the parsed manifest at `path`, if the file exists.
    fn with_package<T>(
        &self,
        path: &Path,
        read: impl FnOnce(Option<&PackageJson>) -> T,
    ) -> Result<T, Error>;

    /// Reads only the `type` field of `manifest`, if the file exists.
    fn package_type(&self, manifest: &Path) -> Result<ManifestType, Error> {
        self.with_package(manifest, |package| {
            package.map_or(ManifestType::Missing, |package| {
                ManifestType::Present(package.module_type)
            })
        })
    }
}

/// A pass over the live file system, which re-reads every manifest it needs
/// across calls while reusing the last parsed `package.json` `type` within a
/// single `resolve` + `format_of` call.
pub(crate) struct Live<'a, F: FileSystem + ?Sized> {
    fs: &'a F,
    last_type: RefCell<Option<(PathBuf, Option<bool>)>>,
}

impl<'a, F: FileSystem + ?Sized> Live<'a, F> {
    pub(crate) const fn new(fs: &'a F) -> Self {
        Self {
            fs,
            last_type: RefCell::new(None),
        }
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
        if let Some(package) = &package {
            self.last_type
                .replace(Some((path.to_path_buf(), package.module_type)));
        }
        Ok(read(package.as_ref()))
    }

    fn package_type(&self, manifest: &Path) -> Result<ManifestType, Error> {
        let cached = self
            .last_type
            .borrow()
            .as_ref()
            .filter(|(cached_path, _)| cached_path == manifest)
            .map(|(_, module_type)| *module_type);
        if let Some(module_type) = cached {
            return Ok(ManifestType::Present(module_type));
        }
        self.with_package(manifest, |package| {
            package.map_or(ManifestType::Missing, |package| {
                ManifestType::Present(package.module_type)
            })
        })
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
    packages: RwLock<FxHashMap<PathBuf, CachedManifest>>,
}

struct LoadedManifest {
    bytes: Option<Vec<u8>>,
    package: Result<Option<Arc<PackageJson>>, Error>,
}

impl ManifestCache {
    fn load<P: Pass + ?Sized>(&self, path: &Path, pass: &P) -> Result<LoadedManifest, Error> {
        // Own the entry so a callback can resolve through this cache again,
        // and never hold the map lock across file I/O or JSON parsing.
        if let Some(cached) = self.packages.read().unwrap().get(path) {
            return Ok(LoadedManifest {
                bytes: cached.bytes.clone(),
                package: cached.package.clone(),
            });
        }
        let bytes = read_manifest(path, pass)?;
        let package = bytes
            .as_deref()
            .map(|bytes| PackageJson::parse(path, bytes).map(Arc::new))
            .transpose();
        let cached = CachedManifest {
            bytes: bytes.clone(),
            package,
        };
        let loaded = LoadedManifest {
            bytes,
            package: cached.package.clone(),
        };
        self.packages
            .write()
            .unwrap()
            .entry(path.to_path_buf())
            .or_insert(cached);
        Ok(loaded)
    }

    fn with_package<T, P: Pass + ?Sized>(
        &self,
        path: &Path,
        pass: &P,
        read: impl FnOnce(Option<&PackageJson>) -> T,
    ) -> Result<T, Error> {
        let package = self.load(path, pass)?.package?;
        Ok(read(package.as_deref()))
    }

    pub(crate) fn bytes<P: Pass + ?Sized>(
        &self,
        path: &Path,
        pass: &P,
    ) -> Result<Option<Vec<u8>>, Error> {
        Ok(self.load(path, pass)?.bytes)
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

    fn entry_kind(&self, path: &Path) -> EntryKind {
        crate::Resolver::entry_kind(self, path)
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
    let target = match package.bin.as_ref()? {
        BinField::Single(target) if package.name() == Some(name) => target.as_str(),
        BinField::Map(entries) => entries.get(name)?.as_str()?,
        BinField::Single(_) | BinField::Other(_) => return None,
    };
    let path = crate::normalize(&directory.join(target));
    path.starts_with(directory).then_some(path)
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

pub(crate) fn optional_dependencies_in<P: Pass + ?Sized>(path: &Path, pass: &P) -> Vec<String> {
    path.parent()
        .and_then(|directory| {
            with_package_scope(directory, pass, |_, package| package.optional_deps.clone())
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
    exports: &ExportValue,
    subpath: &str,
    conditions: Conditions<'_>,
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

fn lookup_exact<'a>(map: &'a [(String, ExportValue)], key: &str) -> Option<&'a ExportValue> {
    map.iter()
        .find(|(pattern, _)| pattern == key)
        .map(|(_, target)| target)
}

fn lookup_pattern(
    map: &[(String, ExportValue)],
    key: &str,
    conditions: Conditions<'_>,
) -> Option<String> {
    lookup_star(map, key, &|target| {
        resolve_target(target, conditions, strip_relative)
    })
}

fn lookup_star(
    map: &[(String, ExportValue)],
    key: &str,
    resolve: &dyn Fn(&ExportValue) -> Option<String>,
) -> Option<String> {
    let mut best: Option<(&str, &str, &ExportValue)> = None;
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
    value: &ExportValue,
    conditions: Conditions<'_>,
    parse_path: impl Fn(&str) -> Option<String> + Copy,
) -> Option<String> {
    match value {
        ExportValue::Str(target) => parse_path(target),
        ExportValue::Array(targets) => targets
            .iter()
            .find_map(|target| resolve_target(target, conditions, parse_path)),
        ExportValue::Object(entries) => entries.iter().find_map(|(condition, target)| {
            conditions
                .accepts(condition)
                .then(|| resolve_target(target, conditions, parse_path))
                .flatten()
        }),
        ExportValue::Null => None,
    }
}

pub(crate) fn resolve_import(
    imports: &ExportValue,
    specifier: &str,
    conditions: Conditions<'_>,
) -> Option<String> {
    let map = imports.object_map()?;
    let resolve = |target: &ExportValue| resolve_target(target, conditions, parse_import_target);
    if let Some(target) = lookup_exact(map, specifier) {
        return resolve(target);
    }
    // Revalidate the expanded target: a pattern's `*` must not smuggle `..`
    // segments past the target check.
    lookup_star(map, specifier, &resolve).and_then(|target| parse_import_target(&target))
}

fn parse_import_target(target: &str) -> Option<String> {
    if target.starts_with("./") {
        return strip_relative(target).map(|_| target.to_owned());
    }
    valid_external_import_target(target).then(|| target.to_owned())
}

fn valid_external_import_target(target: &str) -> bool {
    !target.is_empty()
        && !matches!(
            target.as_bytes().first(),
            Some(b'/' | b'\\' | b'.' | b'#' | b'%')
        )
        && !target.contains('\\')
        && !has_url_scheme(target)
        && !has_parent_segment(target)
}

fn has_url_scheme(target: &str) -> bool {
    let Some((scheme, _)) = target.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|byte| byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
}

fn strip_relative(target: &str) -> Option<String> {
    let relative = target.strip_prefix("./")?;
    if has_parent_segment(relative) {
        return None;
    }
    Some(relative.to_owned())
}

fn has_parent_segment(path: &str) -> bool {
    path.split(['/', '\\']).any(is_parent_segment)
}

fn is_parent_segment(segment: &str) -> bool {
    ["..", ".%2e", "%2e.", "%2e%2e"]
        .iter()
        .any(|parent| segment.eq_ignore_ascii_case(parent))
}

pub(crate) fn package_type_in<P: Pass + ?Sized>(
    directory: &Path,
    pass: &P,
) -> Result<Option<bool>, Error> {
    for ancestor in directory.ancestors() {
        if ancestor.file_name().is_some_and(crate::is_node_modules) {
            break;
        }
        let manifest = ancestor.join("package.json");
        if let ManifestType::Present(module_type) = pass.package_type(&manifest)? {
            return Ok(module_type);
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exports(source: &str) -> ExportValue {
        serde_json::from_str(source).unwrap()
    }

    #[test]
    fn resolves_root_string() {
        let value = exports(r#""./index.js""#);
        assert_eq!(
            resolve_subpath(&value, "", Conditions::require()).as_deref(),
            Some("index.js")
        );
        assert_eq!(resolve_subpath(&value, "sub", Conditions::require()), None);
    }

    #[test]
    fn follows_condition_order() {
        let value = exports(r#"{"import": "./esm.js", "default": "./cjs.js"}"#);
        assert_eq!(
            resolve_subpath(&value, "", Conditions::require()).as_deref(),
            Some("cjs.js")
        );
    }

    #[test]
    fn resolves_root_conditional_exports_with_module_sync() {
        let value = exports(
            r#"{
                "node": {
                    "import": "./index.js",
                    "module-sync": "./index.js",
                    "types": "./index.d.ts"
                },
                "default": {
                    "import": "./core.js",
                    "module-sync": "./core.js",
                    "types": "./core.d.ts"
                }
            }"#,
        );
        for conditions in [Conditions::require(), Conditions::import()] {
            assert_eq!(
                resolve_subpath(&value, "", conditions).as_deref(),
                Some("index.js")
            );
        }
        assert_eq!(resolve_subpath(&value, "sub", Conditions::require()), None);
    }

    #[test]
    fn keeps_object_key_order_and_overwrites_duplicates_last_wins() {
        let value = exports(r#"{"require": "./a.js", "default": "./b.js", "require": "./c.js"}"#);
        let ExportValue::Object(entries) = &value else {
            panic!("expected object");
        };
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, "require");
        assert_eq!(entries[0].1, ExportValue::Str("./c.js".to_owned()));
        assert_eq!(entries[1].0, "default");
        assert_eq!(
            resolve_subpath(&value, "", Conditions::require()).as_deref(),
            Some("c.js")
        );
    }

    #[test]
    fn parses_nested_values_and_escapes() {
        let value =
            exports(r#"{"exports": {".": ["./a\u00e9.js", {"default": "./\ud83d\ude00.js"}]}}"#);
        let ExportValue::Object(root) = value else {
            panic!("expected object");
        };
        let ExportValue::Object(exports) = &root[0].1 else {
            panic!("expected exports object");
        };
        let ExportValue::Array(targets) = &exports[0].1 else {
            panic!("expected array");
        };
        assert_eq!(targets[0], ExportValue::Str("./aé.js".to_owned()));
        assert_eq!(
            targets[1],
            ExportValue::Object(vec![(
                "default".to_owned(),
                ExportValue::Str("./😀.js".to_owned())
            )])
        );
    }

    #[test]
    fn package_json_ignores_unknown_fields_and_keeps_unicode() {
        let pkg = PackageJson::parse(
            Path::new("/app/package.json"),
            r#"{"description": {"nested": [1, 2, 3]}, "main": "entrée.js", "scripts": {"test": "echo"}}"#
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(pkg.main(), Some("entrée.js"));
        assert!(PackageJson::parse(Path::new("/app/package.json"), b"{} {}").is_err());
    }

    #[test]
    fn resolves_subpath_map_and_patterns() {
        let value = exports(r#"{"./a": "./a.js", "./lib/*": "./src/*.js"}"#);
        assert_eq!(
            resolve_subpath(&value, "a", Conditions::require()).as_deref(),
            Some("a.js")
        );
        assert_eq!(
            resolve_subpath(&value, "lib/x", Conditions::require()).as_deref(),
            Some("src/x.js")
        );
        assert_eq!(
            resolve_subpath(&value, "other", Conditions::require()),
            None
        );
    }

    #[test]
    fn prefers_the_longer_pattern_when_prefixes_match() {
        let value = exports(r#"{"./x/*": "./old/*.js", "./x/*.js": "./new/*.js"}"#);
        assert_eq!(
            resolve_subpath(&value, "x/a.js", Conditions::require()).as_deref(),
            Some("new/a.js")
        );
    }

    #[test]
    fn rejects_escaping_targets() {
        let value = exports(r#""../outside.js""#);
        assert_eq!(resolve_subpath(&value, "", Conditions::require()), None);
    }

    #[test]
    fn rejects_escaping_imports_targets() {
        let value = exports(
            r##"{
                "#abs": "/etc/hostname",
                "#rel": "./../outside.js",
                "#backslash": "./sub\\..\\outside.js",
                "#up": "../outside.js",
                "#drive": "C:\\outside.js",
                "#unc": "\\\\server\\share\\outside.js",
                "#url": "file:///etc/hostname",
                "#alias": "#other",
                "#ok": "./ok.js",
                "#dep": "dep/sub"
            }"##,
        );
        for specifier in [
            "#abs",
            "#rel",
            "#backslash",
            "#up",
            "#drive",
            "#unc",
            "#url",
            "#alias",
        ] {
            assert_eq!(
                resolve_import(&value, specifier, Conditions::require()),
                None,
                "{specifier}"
            );
        }
        assert_eq!(
            resolve_import(&value, "#ok", Conditions::require()).as_deref(),
            Some("./ok.js")
        );
        assert_eq!(
            resolve_import(&value, "#dep", Conditions::require()).as_deref(),
            Some("dep/sub")
        );
    }

    #[test]
    fn top_level_exports_null_is_absent_while_nested_null_blocks_subpath() {
        let pkg = PackageJson::parse(
            Path::new("/app/package.json"),
            br#"{"name": "demo", "main": "./main.js", "exports": null}"#,
        )
        .unwrap();
        assert_eq!(pkg.exports(), None);
        assert_eq!(pkg.main(), Some("./main.js"));

        let nested = PackageJson::parse(
            Path::new("/app/package.json"),
            br#"{"exports": {".": "./index.js", "./internal": null}}"#,
        )
        .unwrap();
        let value = nested.exports().expect("nested exports kept");
        assert_eq!(
            resolve_subpath(value, "", Conditions::require()).as_deref(),
            Some("index.js")
        );
        assert_eq!(
            resolve_subpath(value, "internal", Conditions::require()),
            None
        );
    }

    #[test]
    fn peer_dependencies_meta_duplicate_optional_uses_last_wins() {
        let pkg = PackageJson::parse(
            Path::new("/app/package.json"),
            br#"{
                "peerDependencies": {"a": "*", "b": "*", "c": "*"},
                "peerDependenciesMeta": {
                    "a": {"optional": false, "optional": true},
                    "b": {"optional": true, "optional": false},
                    "c": {"optional": true, "optional": "nope"}
                }
            }"#,
        )
        .unwrap();
        assert_eq!(pkg.optional_deps, vec!["a".to_owned()]);
    }

    #[test]
    fn package_json_strips_leading_utf8_bom() {
        let mut bytes = b"\xEF\xBB\xBF".to_vec();
        bytes.extend_from_slice(br#"{"name": "bom-pkg", "main": "./entry.js"}"#);
        let pkg = PackageJson::parse(Path::new("/app/package.json"), &bytes).unwrap();
        assert_eq!(pkg.name(), Some("bom-pkg"));
        assert_eq!(pkg.main(), Some("./entry.js"));
    }
}
