use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};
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

pub(crate) enum ExportsKind<'a> {
    Subpaths(&'a [(String, ExportValue)]),
    Target(&'a ExportValue),
    MixedKeys,
}

impl ExportValue {
    pub(crate) const fn object_map(&self) -> Option<&[(String, Self)]> {
        match self {
            Self::Object(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }

    pub(crate) fn exports_kind(&self) -> ExportsKind<'_> {
        let Self::Object(entries) = self else {
            return ExportsKind::Target(self);
        };
        let mut has_dot = false;
        let mut has_non_dot = false;
        for (key, _) in entries {
            if key.starts_with('.') {
                has_dot = true;
            } else {
                has_non_dot = true;
            }
        }
        match (has_dot, has_non_dot) {
            (true, true) => ExportsKind::MixedKeys,
            (false, true) => ExportsKind::Target(self),
            // Both an all-dot map and an empty `{}` map are subpath maps
            // (an empty `{}` exports nothing, matching Node.js).
            (_, false) => ExportsKind::Subpaths(entries.as_slice()),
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
                const INDEX_THRESHOLD: usize = 16;

                let mut entries: Vec<(String, ExportValue)> =
                    Vec::with_capacity(map.size_hint().unwrap_or(0));
                let mut index: Option<FxHashMap<String, usize>> = None;
                while let Some((key, value)) = map.next_entry::<String, ExportValue>()? {
                    // Match JS `JSON.parse`: keep first-seen key order while taking the last value.
                    if let Some(map_index) = &mut index {
                        if let Some(&slot) = map_index.get(&key) {
                            entries[slot].1 = value;
                        } else {
                            let slot = entries.len();
                            map_index.insert(key.clone(), slot);
                            entries.push((key, value));
                        }
                    } else if let Some((_, existing)) = entries
                        .iter_mut()
                        .find(|(existing_key, _)| *existing_key == key)
                    {
                        *existing = value;
                    } else {
                        entries.push((key, value));
                        if entries.len() == INDEX_THRESHOLD {
                            let mut map_index = FxHashMap::with_capacity_and_hasher(
                                INDEX_THRESHOLD * 2,
                                FxBuildHasher,
                            );
                            for (slot, (existing_key, _)) in entries.iter().enumerate() {
                                map_index.insert(existing_key.clone(), slot);
                            }
                            index = Some(map_index);
                        }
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

struct PeerMeta(bool);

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
                while let Some(key) = map.next_key::<Cow<'de, str>>()? {
                    if key == "optional" {
                        optional = matches!(map.next_value::<MaybeBool>()?, MaybeBool::Bool(true));
                    } else {
                        let _ = map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(PeerMeta(optional))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(PeerMeta(false))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(PeerMeta(false))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(PeerMeta(false))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(PeerMeta(false))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(PeerMeta(false))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(PeerMeta(false))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(PeerMeta(false))
            }
        }

        deserializer.deserialize_any(PeerMetaVisitor)
    }
}

struct PeerMetaMap(Vec<String>);

impl<'de> Deserialize<'de> for PeerMetaMap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PeerMetaMapVisitor;

        impl<'de> Visitor<'de> for PeerMetaMapVisitor {
            type Value = PeerMetaMap;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a peerDependenciesMeta object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries: Vec<(String, bool)> =
                    Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((name, meta)) = map.next_entry::<String, PeerMeta>()? {
                    if let Some((_, existing)) = entries
                        .iter_mut()
                        .find(|(existing_name, _)| *existing_name == name)
                    {
                        *existing = meta.0;
                    } else {
                        entries.push((name, meta.0));
                    }
                }
                let mut names: Vec<String> = entries
                    .into_iter()
                    .filter_map(|(name, optional)| optional.then_some(name))
                    .collect();
                if names.len() > 1 {
                    names.sort_unstable();
                }
                Ok(PeerMetaMap(names))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(PeerMetaMap(Vec::new()))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(PeerMetaMap(Vec::new()))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(PeerMetaMap(Vec::new()))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(PeerMetaMap(Vec::new()))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(PeerMetaMap(Vec::new()))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(PeerMetaMap(Vec::new()))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(PeerMetaMap(Vec::new()))
            }
        }

        deserializer.deserialize_any(PeerMetaMapVisitor)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawPackageType {
    Str(String),
    Other(serde_json::Value),
}

/// Extracts only the keys of a JSON dependency object, tolerating non-object
/// values without allocating an intermediate `BTreeMap`.
struct ObjectKeys(Vec<String>);

impl<'de> Deserialize<'de> for ObjectKeys {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeysVisitor;

        impl<'de> Visitor<'de> for KeysVisitor {
            type Value = ObjectKeys;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object or ignored value")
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

        deserializer.deserialize_any(KeysVisitor)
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

struct RawPackageJson<const FULL: bool> {
    name: Option<String>,
    main: Option<String>,
    package_type: Option<RawPackageType>,
    exports: Option<ExportValue>,
    imports: Option<ExportValue>,
    bin: Option<BinField>,
    declared_deps: FxHashSet<String>,
    optional_deps: Vec<String>,
}

impl<'de, const FULL: bool> Deserialize<'de> for RawPackageJson<FULL> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PackageVisitor<const FULL: bool>;

        impl<'de, const FULL: bool> Visitor<'de> for PackageVisitor<FULL> {
            type Value = RawPackageJson<FULL>;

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
                            exports = match map.next_value::<ExportValue>()? {
                                ExportValue::Null => None,
                                value => Some(value),
                            };
                        }
                        PackageField::Imports => {
                            imports = Some(map.next_value::<ExportValue>()?);
                        }
                        PackageField::Bin if FULL => bin = Some(map.next_value::<BinField>()?),
                        PackageField::Dependencies if FULL => {
                            dependencies = map.next_value::<ObjectKeys>()?.0;
                        }
                        PackageField::OptionalDependencies if FULL => {
                            optional_dependencies = map.next_value::<ObjectKeys>()?.0;
                        }
                        PackageField::PeerDependencies if FULL => {
                            peer_dependencies = map.next_value::<ObjectKeys>()?.0;
                        }
                        PackageField::PeerDependenciesMeta if FULL => {
                            optional_peers = map.next_value::<PeerMetaMap>()?.0;
                        }
                        PackageField::Bin
                        | PackageField::Dependencies
                        | PackageField::OptionalDependencies
                        | PackageField::PeerDependencies
                        | PackageField::PeerDependenciesMeta
                        | PackageField::Ignore => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }

                let (declared_deps, optional_deps) = if FULL {
                    let mut declared_deps = FxHashSet::with_capacity_and_hasher(
                        dependencies.len() + peer_dependencies.len() + optional_dependencies.len(),
                        FxBuildHasher,
                    );
                    declared_deps.extend(dependencies);
                    declared_deps.extend(peer_dependencies);
                    declared_deps.extend(optional_dependencies.iter().cloned());

                    if optional_dependencies.len() > 1 {
                        optional_dependencies.sort_unstable();
                        optional_dependencies.dedup();
                    }
                    optional_dependencies.extend(optional_peers);
                    (declared_deps, optional_dependencies)
                } else {
                    (FxHashSet::default(), Vec::new())
                };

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

        deserializer.deserialize_map(PackageVisitor::<FULL>)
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
    fn parse_mode<const FULL: bool>(path: &Path, bytes: &[u8]) -> Result<Self, Error> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let raw: RawPackageJson<FULL> =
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

    fn parse_runtime(path: &Path, bytes: &[u8]) -> Result<Self, Error> {
        Self::parse_mode::<false>(path, bytes)
    }

    fn parse_full(path: &Path, bytes: &[u8]) -> Result<Self, Error> {
        Self::parse_mode::<true>(path, bytes)
    }

    #[cfg(test)]
    fn parse(path: &Path, bytes: &[u8]) -> Result<Self, Error> {
        Self::parse_full(path, bytes)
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

fn read_manifest_cow<'a, P: Pass + ?Sized>(
    path: &Path,
    pass: &'a P,
) -> Result<Option<Cow<'a, [u8]>>, Error> {
    if !pass.is_file(path) {
        return Ok(None);
    }
    pass.fs()
        .read_cow(path)
        .map(Some)
        .map_err(|error| Error::Io {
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

    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        self.fs().realpath(path)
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
        let bytes = read_manifest_cow(path, self)?;
        let package = bytes
            .as_deref()
            .map(|bytes| PackageJson::parse_runtime(path, bytes))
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
    bytes: Option<Arc<[u8]>>,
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

impl ManifestCache {
    fn canonical_key<P: Pass + ?Sized>(path: &Path, pass: &P) -> Option<PathBuf> {
        if !pass.is_file(path) {
            return None;
        }
        Some(pass.realpath(path).unwrap_or_else(|_| path.to_path_buf()))
    }

    fn read_entry<P: Pass + ?Sized>(path: &Path, pass: &P) -> Result<CachedManifest, Error> {
        let bytes = read_manifest_cow(path, pass)?;
        let package = bytes
            .as_deref()
            .map(|bytes| PackageJson::parse_full(path, bytes).map(Arc::new))
            .transpose();
        let bytes = bytes.map(|bytes| match bytes {
            Cow::Borrowed(slice) => Arc::from(slice),
            Cow::Owned(vec) => Arc::from(vec),
        });
        Ok(CachedManifest { bytes, package })
    }

    fn load_package<P: Pass + ?Sized>(
        &self,
        path: &Path,
        pass: &P,
    ) -> Result<Option<Arc<PackageJson>>, Error> {
        // Clone only the Arc handle so a callback can resolve through this cache
        // again without holding the map lock across file I/O or JSON parsing.
        if let Some(cached) = self.packages.read().unwrap().get(path) {
            return cached.package.clone();
        }
        let Some(key) = Self::canonical_key(path, pass) else {
            return Ok(None);
        };
        if key != path
            && let Some(cached) = self.packages.read().unwrap().get(&key)
        {
            return cached.package.clone();
        }
        let cached = Self::read_entry(&key, pass)?;
        self.packages
            .write()
            .unwrap()
            .entry(key)
            .or_insert(cached)
            .package
            .clone()
    }

    fn with_package<T, P: Pass + ?Sized>(
        &self,
        path: &Path,
        pass: &P,
        read: impl FnOnce(Option<&PackageJson>) -> T,
    ) -> Result<T, Error> {
        let package = self.load_package(path, pass)?;
        Ok(read(package.as_deref()))
    }

    pub(crate) fn bytes_arc<P: Pass + ?Sized>(
        &self,
        path: &Path,
        pass: &P,
    ) -> Result<Option<Arc<[u8]>>, Error> {
        if let Some(cached) = self.packages.read().unwrap().get(path) {
            return Ok(cached.bytes.clone());
        }
        let Some(key) = Self::canonical_key(path, pass) else {
            return Ok(None);
        };
        if key != path
            && let Some(cached) = self.packages.read().unwrap().get(&key)
        {
            return Ok(cached.bytes.clone());
        }
        let cached = Self::read_entry(&key, pass)?;
        Ok(self
            .packages
            .write()
            .unwrap()
            .entry(key)
            .or_insert(cached)
            .bytes
            .clone())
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
            .filter_map(|(path, manifest)| manifest.bytes.map(|bytes| (path, bytes.to_vec())))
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

    fn realpath(&self, path: &Path) -> io::Result<PathBuf> {
        crate::Resolver::realpath(self, path)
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
        if ancestor.file_name().is_some_and(crate::is_scope_boundary) {
            break;
        }
        let manifest = ancestor.join("package.json");
        if let Some(value) = pass.with_package(&manifest, |package| {
            package.map(|package| read(ancestor, package))
        })? {
            return Ok(Some(value));
        }
        if crate::is_virtual_root(ancestor) {
            break;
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

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SubpathResolution {
    Resolved(String),
    NotExported,
    InvalidExports(&'static str),
}

pub(crate) fn resolve_subpath(
    exports: &ExportValue,
    subpath: &str,
    conditions: Conditions<'_>,
) -> SubpathResolution {
    match exports.exports_kind() {
        ExportsKind::MixedKeys => SubpathResolution::InvalidExports(
            "\"exports\" cannot contain some keys starting with '.' and some not",
        ),
        ExportsKind::Subpaths(map) => {
            let exact = if subpath.is_empty() {
                lookup_exact(map, ".")
            } else {
                lookup_exact_subpath(map, subpath)
            };
            let resolved = exact.map_or_else(
                || {
                    if !map.iter().any(|(pattern, _)| pattern.contains('*')) {
                        return None;
                    }
                    if subpath.is_empty() {
                        lookup_pattern(map, ".", conditions)
                    } else {
                        let key = format!("./{subpath}");
                        lookup_pattern(map, &key, conditions)
                    }
                },
                |target| resolve_target(target, conditions, strip_relative).into_option(),
            );
            resolved.map_or(SubpathResolution::NotExported, SubpathResolution::Resolved)
        }
        ExportsKind::Target(target) => {
            if !subpath.is_empty() {
                return SubpathResolution::NotExported;
            }
            resolve_target(target, conditions, strip_relative)
                .into_option()
                .map_or(SubpathResolution::NotExported, SubpathResolution::Resolved)
        }
    }
}

fn lookup_exact<'a>(map: &'a [(String, ExportValue)], key: &str) -> Option<&'a ExportValue> {
    if key.contains('*') {
        return None;
    }
    map.iter()
        .find(|(pattern, _)| pattern == key)
        .map(|(_, target)| target)
}

fn lookup_exact_subpath<'a>(
    map: &'a [(String, ExportValue)],
    subpath: &str,
) -> Option<&'a ExportValue> {
    if subpath.contains('*') {
        return None;
    }
    map.iter()
        .find(|(pattern, _)| pattern.strip_prefix("./") == Some(subpath))
        .map(|(_, target)| target)
}

fn lookup_pattern(
    map: &[(String, ExportValue)],
    key: &str,
    conditions: Conditions<'_>,
) -> Option<String> {
    lookup_star(map, key, &|target| {
        resolve_target(target, conditions, strip_relative).into_option()
    })
    .filter(|path| !has_parent_segment(path))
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
        if suffix.contains('*') {
            continue;
        }
        // Node requires `*` to match at least one character (`pattern.len() <= key.len()`).
        if key.len() <= prefix.len() + suffix.len() {
            continue;
        }
        if !key.starts_with(prefix) || !key.ends_with(suffix) {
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
    if has_parent_segment(star) {
        return None;
    }
    resolve(target).map(|path| path.replace('*', star))
}

/// Outcome of Node's `PACKAGE_TARGET_RESOLVE` algorithm.
///
/// Distinguishes an explicit block (`null`, empty fallback array, or invalid
/// target) from an unmatched condition object (`undefined` in Node):
/// - Condition objects stop on `Resolved` or `Blocked`, and only continue to
///   later keys (like `"default"`) on `Unmatched`.
/// - Fallback arrays stop on `Resolved`, continue past both `Blocked` and
///   `Unmatched`, and return `Blocked` if any entry was `Blocked` (or the array
///   was empty) so an enclosing condition object does not fall through.
#[derive(Debug, PartialEq, Eq)]
enum TargetResolution {
    Resolved(String),
    Blocked,
    Unmatched,
}

impl TargetResolution {
    fn into_option(self) -> Option<String> {
        match self {
            Self::Resolved(target) => Some(target),
            Self::Blocked | Self::Unmatched => None,
        }
    }
}

fn resolve_target(
    value: &ExportValue,
    conditions: Conditions<'_>,
    parse_path: impl Fn(&str) -> Option<String> + Copy,
) -> TargetResolution {
    match value {
        ExportValue::Str(target) => {
            parse_path(target).map_or(TargetResolution::Blocked, TargetResolution::Resolved)
        }
        ExportValue::Null => TargetResolution::Blocked,
        ExportValue::Array(targets) => {
            if targets.is_empty() {
                return TargetResolution::Blocked;
            }
            let mut blocked = false;
            for target in targets {
                match resolve_target(target, conditions, parse_path) {
                    TargetResolution::Resolved(path) => return TargetResolution::Resolved(path),
                    TargetResolution::Blocked => blocked = true,
                    TargetResolution::Unmatched => {}
                }
            }
            if blocked {
                TargetResolution::Blocked
            } else {
                TargetResolution::Unmatched
            }
        }
        ExportValue::Object(entries) => {
            for (condition, target) in entries {
                if !conditions.accepts(condition) {
                    continue;
                }
                match resolve_target(target, conditions, parse_path) {
                    TargetResolution::Unmatched => {}
                    terminal => return terminal,
                }
            }
            TargetResolution::Unmatched
        }
    }
}

pub(crate) fn resolve_import(
    imports: &ExportValue,
    specifier: &str,
    conditions: Conditions<'_>,
) -> Option<String> {
    if matches!(specifier, "#" | "#/") {
        return None;
    }
    let map = imports.object_map()?;
    let resolve = |target: &ExportValue| {
        resolve_target(target, conditions, parse_import_target).into_option()
    };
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
        if ancestor.file_name().is_some_and(crate::is_scope_boundary) {
            break;
        }
        let manifest = ancestor.join("package.json");
        if let ManifestType::Present(module_type) = pass.package_type(&manifest)? {
            return Ok(module_type);
        }
        if crate::is_virtual_root(ancestor) {
            break;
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

    fn resolve_subpath_ok(
        exports: &ExportValue,
        subpath: &str,
        conditions: Conditions<'_>,
    ) -> Option<String> {
        match resolve_subpath(exports, subpath, conditions) {
            SubpathResolution::Resolved(target) => Some(target),
            SubpathResolution::NotExported => None,
            SubpathResolution::InvalidExports(message) => {
                panic!("unexpected invalid exports: {message}")
            }
        }
    }

    #[test]
    fn resolves_root_string() {
        let value = exports(r#""./index.js""#);
        assert_eq!(
            resolve_subpath_ok(&value, "", Conditions::require()).as_deref(),
            Some("index.js")
        );
        assert_eq!(
            resolve_subpath_ok(&value, "sub", Conditions::require()),
            None
        );
    }

    #[test]
    fn follows_condition_order() {
        let value = exports(r#"{"import": "./esm.js", "default": "./cjs.js"}"#);
        assert_eq!(
            resolve_subpath_ok(&value, "", Conditions::require()).as_deref(),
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
                resolve_subpath_ok(&value, "", conditions).as_deref(),
                Some("index.js")
            );
        }
        assert_eq!(
            resolve_subpath_ok(&value, "sub", Conditions::require()),
            None
        );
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
            resolve_subpath_ok(&value, "", Conditions::require()).as_deref(),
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
            resolve_subpath_ok(&value, "a", Conditions::require()).as_deref(),
            Some("a.js")
        );
        assert_eq!(
            resolve_subpath_ok(&value, "lib/x", Conditions::require()).as_deref(),
            Some("src/x.js")
        );
        assert_eq!(
            resolve_subpath_ok(&value, "other", Conditions::require()),
            None
        );
    }

    #[test]
    fn prefers_the_longer_pattern_when_prefixes_match() {
        let value = exports(r#"{"./x/*": "./old/*.js", "./x/*.js": "./new/*.js"}"#);
        assert_eq!(
            resolve_subpath_ok(&value, "x/a.js", Conditions::require()).as_deref(),
            Some("new/a.js")
        );
    }

    #[test]
    fn rejects_escaping_targets() {
        let value = exports(r#""../outside.js""#);
        assert_eq!(resolve_subpath_ok(&value, "", Conditions::require()), None);
    }

    #[test]
    fn rejects_nested_import_alias_target() {
        let value = exports(r##"{"#alias": "#other"}"##);
        assert_eq!(
            resolve_import(&value, "#alias", Conditions::require()),
            None
        );
    }

    #[test]
    fn null_and_invalid_targets_block_later_conditions() {
        let custom = ["custom".to_owned()];
        let with_custom = Conditions::with_custom(false, &custom);

        let direct = exports(r#"{".": {"custom": null, "default": "./fallback.js"}}"#);
        assert_eq!(resolve_subpath_ok(&direct, "", with_custom), None);
        assert_eq!(
            resolve_subpath_ok(&direct, "", Conditions::require()).as_deref(),
            Some("fallback.js")
        );

        let nested = exports(
            r#"{".": {"node": {"custom": null, "default": "./inner.js"}, "default": "./outer.js"}}"#,
        );
        assert_eq!(resolve_subpath_ok(&nested, "", with_custom), None);
        assert_eq!(
            resolve_subpath_ok(&nested, "", Conditions::require()).as_deref(),
            Some("inner.js")
        );

        let nested_no_inner_default =
            exports(r#"{".": {"node": {"custom": null}, "default": "./outer.js"}}"#);
        assert_eq!(
            resolve_subpath_ok(&nested_no_inner_default, "", with_custom),
            None
        );
        // Without `custom`, the inner object returns Unmatched so outer `default` still runs.
        assert_eq!(
            resolve_subpath_ok(&nested_no_inner_default, "", Conditions::require()).as_deref(),
            Some("outer.js")
        );

        // Unmatched nested object and empty object fall through; empty array blocks.
        let unmatched_nested =
            exports(r#"{".": {"node": {"custom": "./b.js"}, "default": "./a.js"}}"#);
        assert_eq!(
            resolve_subpath_ok(&unmatched_nested, "", Conditions::require()).as_deref(),
            Some("a.js")
        );
        let empty_obj = exports(r#"{".": {"node": {}, "default": "./a.js"}}"#);
        assert_eq!(
            resolve_subpath_ok(&empty_obj, "", Conditions::require()).as_deref(),
            Some("a.js")
        );
        let empty_arr = exports(r#"{".": {"node": [], "default": "./a.js"}}"#);
        assert_eq!(
            resolve_subpath_ok(&empty_arr, "", Conditions::require()),
            None
        );

        // Invalid primitive, empty string, and escaping targets also block later conditions.
        for source in [
            r#"{".": {"custom": false, "default": "./a.js"}}"#,
            r#"{".": {"custom": 123, "default": "./a.js"}}"#,
            r#"{".": {"custom": "", "default": "./a.js"}}"#,
            r#"{".": {"custom": "../escape.js", "default": "./a.js"}}"#,
        ] {
            let value = exports(source);
            assert_eq!(
                resolve_subpath_ok(&value, "", with_custom),
                None,
                "{source}"
            );
            assert_eq!(
                resolve_subpath_ok(&value, "", Conditions::require()).as_deref(),
                Some("a.js"),
                "{source}"
            );
        }
    }

    #[test]
    fn fallback_arrays_match_node_package_target_resolve() {
        let custom = ["custom".to_owned()];
        let with_custom = Conditions::with_custom(false, &custom);

        // Null, invalid, and blocked condition objects fall through inside a fallback array.
        for source in [
            r#"{".": [null, "./a.js"]}"#,
            r#"{".": [{"custom": null}, "./a.js"]}"#,
            r#"{".": [{"custom": null, "default": "./b.js"}, "./a.js"]}"#,
            r#"{".": [{"custom": "../escape.js", "default": "./b.js"}, "./a.js"]}"#,
            r#"{".": [false, "./a.js"]}"#,
            r#"{".": ["", "./a.js"]}"#,
            r#"{".": ["../escape.js", "./a.js"]}"#,
            r#"{".": [[null], "./a.js"]}"#,
            r#"{".": {"node": [null, "./a.js"], "default": "./b.js"}}"#,
        ] {
            let value = exports(source);
            assert_eq!(
                resolve_subpath_ok(&value, "", with_custom).as_deref(),
                Some("a.js"),
                "{source}"
            );
        }

        // Without `custom`, `{"custom": null, "default": "./b.js"}` resolves to `./b.js`.
        let arr_cond_default =
            exports(r#"{".": [{"custom": null, "default": "./b.js"}, "./a.js"]}"#);
        assert_eq!(
            resolve_subpath_ok(&arr_cond_default, "", Conditions::require()).as_deref(),
            Some("b.js")
        );

        // Arrays ending in Blocked stop an enclosing condition object from falling through.
        for source in [
            r#"{".": {"node": [null], "default": "./a.js"}}"#,
            r#"{".": {"node": [false], "default": "./a.js"}}"#,
            r#"{".": {"node": ["../escape.js"], "default": "./a.js"}}"#,
            r#"{".": {"node": [null, {"custom": "./b.js"}], "default": "./a.js"}}"#,
            r#"{".": {"node": [{"custom": "./b.js"}, null], "default": "./a.js"}}"#,
            r#"{".": {"node": [[], {"custom": "./b.js"}], "default": "./a.js"}}"#,
            r#"{".": {"node": [[null]], "default": "./a.js"}}"#,
        ] {
            let value = exports(source);
            assert_eq!(
                resolve_subpath_ok(&value, "", Conditions::require()),
                None,
                "{source}"
            );
        }

        // Arrays whose entries are all Unmatched allow the enclosing condition object to continue.
        let nested_cond_null =
            exports(r#"{".": {"node": [{"custom": null}], "default": "./a.js"}}"#);
        assert_eq!(resolve_subpath_ok(&nested_cond_null, "", with_custom), None);
        assert_eq!(
            resolve_subpath_ok(&nested_cond_null, "", Conditions::require()).as_deref(),
            Some("a.js")
        );

        let nested_unmatched =
            exports(r#"{".": {"node": [[{"custom": "./b.js"}]], "default": "./a.js"}}"#);
        assert_eq!(
            resolve_subpath_ok(&nested_unmatched, "", Conditions::require()).as_deref(),
            Some("a.js")
        );
    }

    #[test]
    fn subpath_patterns_handle_null_exclusions_and_wildcard_rules() {
        let custom = ["custom".to_owned()];
        let with_custom = Conditions::with_custom(false, &custom);

        let value = exports(
            r#"{
                "./*": "./src/*.js",
                "./secret": null,
                "./priv/*": null,
                "./special/*": {"custom": null, "default": "./src/*.js"}
            }"#,
        );
        assert_eq!(
            resolve_subpath_ok(&value, "x", Conditions::require()).as_deref(),
            Some("src/x.js")
        );
        assert_eq!(
            resolve_subpath_ok(&value, "secret", Conditions::require()),
            None
        );
        assert_eq!(
            resolve_subpath_ok(&value, "priv/x", Conditions::require()),
            None
        );
        assert_eq!(resolve_subpath_ok(&value, "special/x", with_custom), None);
        assert_eq!(
            resolve_subpath_ok(&value, "special/x", Conditions::require()).as_deref(),
            Some("src/x.js")
        );
        assert_eq!(
            resolve_subpath_ok(&value, "../secret", Conditions::require()),
            None
        );

        // `*` must match at least one character.
        let non_empty = exports(r#"{"./a*": "./a.js", "./b*c": "./b.js"}"#);
        assert_eq!(
            resolve_subpath_ok(&non_empty, "a", Conditions::require()),
            None
        );
        assert_eq!(
            resolve_subpath_ok(&non_empty, "ax", Conditions::require()).as_deref(),
            Some("a.js")
        );
        assert_eq!(
            resolve_subpath_ok(&non_empty, "bc", Conditions::require()),
            None
        );
        assert_eq!(
            resolve_subpath_ok(&non_empty, "bxc", Conditions::require()).as_deref(),
            Some("b.js")
        );

        // Patterns with more than one `*` are ignored, even on literal match.
        let multi_star = exports(r#"{"./a*b*c": "./a.js"}"#);
        assert_eq!(
            resolve_subpath_ok(&multi_star, "a1b*c", Conditions::require()),
            None
        );
        assert_eq!(
            resolve_subpath_ok(&multi_star, "a*b*c", Conditions::require()),
            None
        );

        // Multiple `*` occurrences in the target are all replaced.
        let multi_target = exports(r#"{"./*": "./*/*.js"}"#);
        assert_eq!(
            resolve_subpath_ok(&multi_target, "x", Conditions::require()).as_deref(),
            Some("x/x.js")
        );
    }

    #[test]
    fn mixed_subpath_and_condition_keys_report_invalid_exports() {
        for source in [
            r#"{".": "./a.js", "default": "./b.js"}"#,
            r#"{"default": "./b.js", ".": "./a.js"}"#,
            r#"{"./sub": "./a.js", "node": "./b.js"}"#,
        ] {
            let value = exports(source);
            assert!(
                matches!(
                    resolve_subpath(&value, "", Conditions::require()),
                    SubpathResolution::InvalidExports(_)
                ),
                "{source}"
            );
        }
        // Empty `{}` is valid and exports nothing.
        assert_eq!(
            resolve_subpath(&exports("{}"), "", Conditions::require()),
            SubpathResolution::NotExported
        );
    }

    #[test]
    fn package_imports_block_on_matched_null_and_honor_fallback_arrays() {
        let custom = ["custom".to_owned()];
        let with_custom = Conditions::with_custom(false, &custom);
        let value = exports(
            r##"{
                "#null-cond": {"custom": null, "default": "./a.js"},
                "#null-nested": {"node": {"custom": null}, "default": "./a.js"},
                "#arr-null": [null, "./a.js"],
                "#arr-cond-null": [{"custom": null, "default": "./b.js"}, "./a.js"],
                "#cond-empty-arr": {"node": [], "default": "./a.js"},
                "#cond-only-null": {"node": [null], "default": "./a.js"},
                "#cond-unmatched-arr": {"node": [{"custom": null}], "default": "./a.js"},
                "#pat/*": "./*.js",
                "#pat/blocked": null,
                "#pat/priv/*": null,
                "#": "./a.js",
                "#/": "./a.js",
                "#/ok": "./a.js"
            }"##,
        );

        assert_eq!(resolve_import(&value, "#null-cond", with_custom), None);
        assert_eq!(
            resolve_import(&value, "#null-cond", Conditions::require()).as_deref(),
            Some("./a.js")
        );
        assert_eq!(resolve_import(&value, "#null-nested", with_custom), None);
        assert_eq!(
            resolve_import(&value, "#null-nested", Conditions::require()).as_deref(),
            Some("./a.js")
        );
        assert_eq!(
            resolve_import(&value, "#arr-null", Conditions::require()).as_deref(),
            Some("./a.js")
        );
        assert_eq!(
            resolve_import(&value, "#arr-cond-null", with_custom).as_deref(),
            Some("./a.js")
        );
        assert_eq!(
            resolve_import(&value, "#arr-cond-null", Conditions::require()).as_deref(),
            Some("./b.js")
        );
        assert_eq!(
            resolve_import(&value, "#cond-empty-arr", Conditions::require()),
            None
        );
        assert_eq!(
            resolve_import(&value, "#cond-only-null", Conditions::require()),
            None
        );
        assert_eq!(
            resolve_import(&value, "#cond-unmatched-arr", with_custom),
            None
        );
        assert_eq!(
            resolve_import(&value, "#cond-unmatched-arr", Conditions::require()).as_deref(),
            Some("./a.js")
        );
        assert_eq!(
            resolve_import(&value, "#pat/x", Conditions::require()).as_deref(),
            Some("./x.js")
        );
        assert_eq!(
            resolve_import(&value, "#pat/blocked", Conditions::require()),
            None
        );
        assert_eq!(
            resolve_import(&value, "#pat/priv/x", Conditions::require()),
            None
        );
        assert_eq!(resolve_import(&value, "#", Conditions::require()), None);
        assert_eq!(resolve_import(&value, "#/", Conditions::require()), None);
        assert_eq!(
            resolve_import(&value, "#/ok", Conditions::require()).as_deref(),
            Some("./a.js")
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

    #[test]
    fn runtime_parse_skips_build_only_fields_and_large_export_maps_preserve_order() {
        let bytes = br#"{
            "name": "lean-pkg",
            "main": "./index.js",
            "type": "module",
            "bin": {"cli": "./bin.js"},
            "dependencies": {"a": "1.0.0"},
            "optionalDependencies": {"opt": "1.0.0"},
            "peerDependencies": {"peer": "1.0.0"},
            "peerDependenciesMeta": {"peer": {"optional": true}}
        }"#;
        let runtime_pkg =
            PackageJson::parse_runtime(Path::new("/app/package.json"), bytes).unwrap();
        assert_eq!(runtime_pkg.name(), Some("lean-pkg"));
        assert_eq!(runtime_pkg.main(), Some("./index.js"));
        assert_eq!(runtime_pkg.module_type, Some(true));
        assert!(runtime_pkg.bin.is_none());
        assert!(runtime_pkg.declared_deps.is_empty());
        assert_eq!(runtime_pkg.optional_deps, Vec::<String>::new());

        let mut json = String::from("{");
        for i in 0..24 {
            use std::fmt::Write as _;
            if i > 0 {
                json.push(',');
            }
            let _ = write!(json, "\"./k{i}\": \"./v{i}.js\"");
        }
        // Overwrite an early key and a post-threshold key; first-seen order must stay intact.
        json.push_str(",\"./k2\": \"./v2-new.js\",\"./k20\": \"./v20-new.js\"}");
        let map = exports(&json);
        let ExportValue::Object(entries) = &map else {
            panic!("expected object");
        };
        assert_eq!(entries.len(), 24);
        assert_eq!(entries[2].0, "./k2");
        assert_eq!(
            resolve_subpath_ok(&map, "k2", Conditions::require()).as_deref(),
            Some("v2-new.js")
        );
        assert_eq!(entries[20].0, "./k20");
        assert_eq!(
            resolve_subpath_ok(&map, "k20", Conditions::require()).as_deref(),
            Some("v20-new.js")
        );
    }
}
