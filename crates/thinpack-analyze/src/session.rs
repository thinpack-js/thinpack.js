//! Graph traversal session, parallel wave parsing, manifest asset/capability
//! integration, provenance tracking, and static directory expansion.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use thinpack_resolve::{Conditions, FileSystem, Format, Resolver};

use crate::adapters::{manifest, native_addons};
use crate::cache::{ModuleCache, ModuleSource, ParseArenas};
use crate::{
    Analysis, AnalyzeOptions, CapabilityReason, CapabilityReasons, DirectoryExpansion, EdgeOrigin,
    Error, FileOutcome, FileProvenance, ParsedModule, Reach, StaticDir, StaticDirOrigin,
    StaticDirPolicy, TargetPlatform, Usage, WalkOutput, Warning, WarningHint, native_addon,
    pkg_util, record_static_dir,
};

pub(crate) struct NoStaticDirs;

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

struct ManifestCollection {
    manifests: BTreeSet<PathBuf>,
    symlinks: BTreeMap<PathBuf, PathBuf>,
    contents: BTreeMap<PathBuf, Vec<u8>>,
}

/// A module first reached through an optional edge. Its resolution warnings are
/// kept aside so a later required edge can replace them with the required ones.
struct OptionalModule {
    parsed: ParsedModule,
    warnings: Vec<Warning>,
}

/// Extensions already expanded for one directory, separated by reach.
#[derive(Default)]
struct ExpandedExtensions {
    required: FxHashSet<String>,
    optional: FxHashSet<String>,
}

/// One graph walk. It owns the frontier, reachability, provenance, diagnostics,
/// and static directory expansion.
pub(crate) struct AnalysisSession<'a> {
    fs: &'a dyn FileSystem,
    is_host_fs: bool,
    resolver: Resolver<'a>,
    modules: ModuleCache,
    entry: PathBuf,
    explicit_roots: Vec<PathBuf>,
    allow_missing: &'a BTreeSet<String>,
    custom_conditions: &'a [String],
    policy: &'a dyn StaticDirPolicy,
    target: TargetPlatform,
    pending_required: VecDeque<PathBuf>,
    pending_optional: VecDeque<PathBuf>,
    visited: FxHashMap<PathBuf, Reach>,
    required: BTreeSet<PathBuf>,
    required_data: BTreeSet<PathBuf>,
    data_roots: FxHashMap<PathBuf, Reach>,
    scanned_data: FxHashSet<PathBuf>,
    expanded_data: FxHashSet<PathBuf>,
    expanded_extensions: FxHashMap<PathBuf, ExpandedExtensions>,
    static_dirs: BTreeMap<PathBuf, StaticDir>,
    skipped: FxHashSet<PathBuf>,
    optional_modules: FxHashMap<PathBuf, OptionalModule>,
    optional_unparsed: FxHashMap<PathBuf, Error>,
    optional_dependencies: FxHashMap<PathBuf, Rc<[String]>>,
    platform_matches: FxHashMap<PathBuf, bool>,
    discovered_packages: FxHashMap<PathBuf, Reach>,
    manifest_roots: FxHashMap<PathBuf, Option<PathBuf>>,
    builtins: BTreeMap<String, BTreeSet<PathBuf>>,
    formats: BTreeMap<PathBuf, Format>,
    direct_edges: BTreeSet<(PathBuf, PathBuf)>,
    file_provenance: BTreeMap<PathBuf, BTreeSet<FileProvenance>>,
    output: WalkOutput,
}

/// Borrows a [`ParseArenas`] from a scoped pool and returns it when dropped.
struct PooledArenas<'p> {
    pool: &'p Mutex<Vec<ParseArenas>>,
    arenas: Option<ParseArenas>,
}

impl<'p> PooledArenas<'p> {
    fn acquire(pool: &'p Mutex<Vec<ParseArenas>>) -> Self {
        let arenas = pool.lock().unwrap().pop().unwrap_or_default();
        Self {
            pool,
            arenas: Some(arenas),
        }
    }

    const fn get_mut(&mut self) -> &mut ParseArenas {
        self.arenas.as_mut().expect("pooled arenas held until drop")
    }
}

impl Drop for PooledArenas<'_> {
    fn drop(&mut self) {
        if let Some(arenas) = self.arenas.take() {
            self.pool.lock().unwrap().push(arenas);
        }
    }
}

impl<'a> AnalysisSession<'a> {
    pub(crate) fn new(
        entry: &Path,
        fs: &'a dyn FileSystem,
        is_host_fs: bool,
        options: &AnalyzeOptions<'a>,
    ) -> Self {
        let resolver = Resolver::new(fs);
        let canonical = |path: &Path| {
            resolver
                .realpath(path)
                .unwrap_or_else(|_| thinpack_resolve::normalize(path))
        };
        let normalized_entry = canonical(entry);
        let mut file_provenance: BTreeMap<PathBuf, BTreeSet<FileProvenance>> = BTreeMap::new();
        file_provenance
            .entry(normalized_entry.clone())
            .or_default()
            .insert(FileProvenance::Entry);

        let mut explicit_roots =
            Vec::with_capacity(options.roots.len() + options.trace_roots.len());
        let mut module_roots = BTreeSet::new();
        let mut data_roots = FxHashMap::default();
        let mut required_data = BTreeSet::new();
        let mut output = WalkOutput::default();

        for root in options.roots {
            let path = canonical(root);
            file_provenance
                .entry(path.clone())
                .or_default()
                .insert(FileProvenance::ExplicitInclude);
            explicit_roots.push(path.clone());
            if thinpack_resolve::is_javascript(&path) {
                module_roots.insert(path);
            } else {
                data_roots.insert(path, Reach::Required);
            }
        }
        for root in options.trace_roots {
            let path = canonical(root);
            file_provenance
                .entry(path.clone())
                .or_default()
                .insert(FileProvenance::TraceManifest);
            explicit_roots.push(path.clone());
            if thinpack_resolve::is_javascript(&path) {
                module_roots.insert(path);
            } else {
                required_data.insert(path.clone());
                output.data_files.insert(path);
            }
        }

        let mut pending_required = VecDeque::with_capacity(module_roots.len() + 1);
        pending_required.push_back(normalized_entry.clone());
        pending_required.extend(module_roots);

        Self {
            fs,
            is_host_fs,
            resolver,
            modules: ModuleCache::default(),
            entry: normalized_entry,
            explicit_roots,
            allow_missing: options.allow_missing,
            custom_conditions: options.custom_conditions,
            policy: options.static_dirs,
            target: options.target,
            pending_required,
            pending_optional: VecDeque::new(),
            visited: FxHashMap::default(),
            required: BTreeSet::new(),
            required_data,
            data_roots,
            scanned_data: FxHashSet::default(),
            expanded_data: FxHashSet::default(),
            expanded_extensions: FxHashMap::default(),
            static_dirs: BTreeMap::new(),
            skipped: FxHashSet::default(),
            optional_modules: FxHashMap::default(),
            optional_unparsed: FxHashMap::default(),
            optional_dependencies: FxHashMap::default(),
            platform_matches: FxHashMap::default(),
            discovered_packages: FxHashMap::default(),
            manifest_roots: FxHashMap::default(),
            builtins: BTreeMap::new(),
            formats: BTreeMap::new(),
            direct_edges: BTreeSet::new(),
            file_provenance,
            output,
        }
    }

    fn record_provenance(&mut self, path: PathBuf, provenance: FileProvenance) {
        self.file_provenance
            .entry(path)
            .or_default()
            .insert(provenance);
    }

    fn canonicalize_path(&self, path: &Path) -> (PathBuf, bool) {
        let normalized = thinpack_resolve::normalize(path);
        match self.resolver.realpath(&normalized) {
            Ok(canonical) => {
                let crossed = canonical != normalized;
                (canonical, crossed)
            }
            Err(_) => (normalized, false),
        }
    }

    fn walk_graph(&mut self) -> Result<(), Error> {
        let mut arenas = ParseArenas::default();
        let arena_pool = Mutex::new(Vec::new());
        let mut outcomes = FxHashMap::default();
        let mut ready_required = VecDeque::new();
        let mut ready_optional = VecDeque::new();
        loop {
            if !self.pending_required.is_empty() {
                self.prepare_wave(
                    &self.pending_required,
                    &mut outcomes,
                    &mut arenas,
                    &arena_pool,
                );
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
                self.prepare_wave(
                    &self.pending_optional,
                    &mut outcomes,
                    &mut arenas,
                    &arena_pool,
                );
                std::mem::swap(&mut ready_optional, &mut self.pending_optional);
            }
            if let Some(path) = ready_optional.pop_front() {
                self.visit(path, Reach::Optional, &mut outcomes)?;
            }
        }
        Ok(())
    }

    pub(crate) fn analyze(mut self) -> Result<Analysis, Error> {
        self.walk_graph()?;

        let entry_path = self.entry.clone();
        let package_root = self
            .package_manifest_path(&entry_path)
            .and_then(|manifest| manifest.parent().map(thinpack_resolve::normalize));
        let mut files: BTreeSet<PathBuf> = self.visited.into_keys().collect();
        let mut required = self.required;
        for (path, reach) in self.data_roots {
            if reach == Reach::Required {
                required.insert(path.clone());
            }
            files.insert(path);
        }
        let mut required_addons = required.clone();
        required_addons.extend(self.required_data);
        let mut data_files = self.output.data_files;
        data_files.extend(
            self.scanned_data
                .into_iter()
                .filter(|path| !files.contains(path)),
        );
        let mut warnings = self.output.warnings;
        let mut global_modules = self.output.global_modules;
        let mut capability_reasons = self.output.capability_reasons;
        warnings.extend(
            self.optional_modules
                .into_values()
                .flat_map(|module| module.warnings),
        );
        let omitted = Self::check_native_addons(
            self.fs,
            self.is_host_fs,
            &mut files,
            &mut data_files,
            &required_addons,
            &mut warnings,
        )?;
        for path in &omitted {
            self.file_provenance.remove(path);
        }
        Self::record_native_addon_capabilities(
            &files,
            &data_files,
            &mut global_modules,
            &mut capability_reasons,
        );
        let ManifestCollection {
            manifests,
            symlinks,
            mut contents,
        } = Self::collect_manifests_and_symlinks(self.fs, self.resolver, &files, &data_files);
        for manifest in &manifests {
            self.file_provenance
                .entry(manifest.clone())
                .or_default()
                .insert(FileProvenance::PackageMetadata);
        }
        let root_manifest = package_root
            .as_deref()
            .map(|root| root.join("package.json"))
            .filter(|manifest| self.fs.is_file(manifest));
        IncludedPayload {
            entry: &self.entry,
            explicit_roots: &self.explicit_roots,
            package_root: package_root.as_deref(),
            files: &files,
            data_files: &data_files,
            manifests: &manifests,
            root_manifest: root_manifest.as_deref(),
        }
        .warn_missing_assets(self.output.missing_assets, &mut warnings);
        warnings.sort();
        warnings.dedup();
        let stripped = Self::partition_sources(self.modules, &files, &data_files, &mut contents);
        Ok(Analysis {
            entry: self.entry,
            files: files.into_iter().collect(),
            required,
            manifests,
            symlinks,
            direct_edges: self.direct_edges,
            builtins: self.builtins,
            global_modules,
            capability_reasons,
            formats: self.formats,
            data_files,
            static_dirs: self.static_dirs,
            stripped,
            contents,
            file_provenance: self.file_provenance,
            warnings,
        })
    }

    fn partition_sources(
        modules: ModuleCache,
        files: &BTreeSet<PathBuf>,
        data_files: &BTreeSet<PathBuf>,
        contents: &mut BTreeMap<PathBuf, Vec<u8>>,
    ) -> BTreeMap<PathBuf, String> {
        let mut stripped = BTreeMap::new();
        for (path, source) in modules.into_sources() {
            match Arc::unwrap_or_clone(source) {
                ModuleSource::JavaScript(source) => {
                    if files.contains(&path) || data_files.contains(&path) {
                        contents.insert(path, source.into_bytes());
                    }
                }
                ModuleSource::Stripped(source) => {
                    if files.contains(&path) {
                        stripped.insert(path, source);
                    }
                }
            }
        }
        stripped
    }

    fn record_native_addon_capabilities(
        files: &BTreeSet<PathBuf>,
        data_files: &BTreeSet<PathBuf>,
        global_modules: &mut BTreeSet<String>,
        capability_reasons: &mut CapabilityReasons,
    ) {
        for path in files
            .iter()
            .chain(data_files.iter())
            .filter(|path| is_native_addon(path))
        {
            global_modules.insert("napi".to_owned());
            capability_reasons
                .entry("napi".to_owned())
                .or_default()
                .entry(CapabilityReason::NativeAddon)
                .or_default()
                .insert(path.clone());
        }
    }

    fn collect_manifests_and_symlinks(
        fs: &dyn FileSystem,
        resolver: Resolver<'_>,
        files: &BTreeSet<PathBuf>,
        data_files: &BTreeSet<PathBuf>,
    ) -> ManifestCollection {
        let mut manifests = resolver.manifests();
        let mut extra_manifests = Vec::new();
        for path in files.iter().chain(data_files) {
            let Some(manifest) = pkg_util::installed_package_manifest(path) else {
                continue;
            };
            let manifest = resolver
                .realpath(&manifest)
                .unwrap_or_else(|_| thinpack_resolve::normalize(&manifest));
            if manifests.contains(&manifest) {
                continue;
            }
            if let Ok(bytes) = fs.read(&manifest) {
                manifests.insert(manifest.clone());
                extra_manifests.push((manifest, bytes));
            }
        }
        let symlinks = resolver.symlinks();
        let mut contents = resolver.into_manifest_contents();
        for (manifest, bytes) in extra_manifests {
            contents.insert(manifest, bytes);
        }
        ManifestCollection {
            manifests,
            symlinks,
            contents,
        }
    }

    fn check_native_addons(
        fs: &dyn FileSystem,
        is_host_fs: bool,
        files: &mut BTreeSet<PathBuf>,
        data_files: &mut BTreeSet<PathBuf>,
        required: &BTreeSet<PathBuf>,
        warnings: &mut Vec<Warning>,
    ) -> Result<BTreeSet<PathBuf>, Error> {
        let native_addons: BTreeSet<PathBuf> = files
            .iter()
            .chain(data_files.iter())
            .filter(|path| is_native_addon(path))
            .cloned()
            .collect();
        let mut omitted = BTreeSet::new();
        for path in native_addons {
            let marker =
                native_addon::legacy_marker_file(&path, fs, is_host_fs).map_err(|error| {
                    Error::Read {
                        path: path.clone(),
                        message: error.to_string(),
                    }
                })?;
            let Some(symbol) = marker else {
                continue;
            };
            let message = native_addon::diagnostic_message(&symbol);
            if required.contains(&path) {
                return Err(Error::Unsupported { path, message });
            }
            warnings.push(Warning::new(
                format!(
                    "{}: {message}; the optional or guarded addon is omitted from the payload so require() throws a catchable error and the app can use its fallback",
                    path.display()
                ),
                false,
            ));
            omitted.insert(path);
        }
        if !omitted.is_empty() {
            files.retain(|path| !omitted.contains(path));
            data_files.retain(|path| !omitted.contains(path));
        }
        Ok(omitted)
    }

    fn prepare_wave(
        &self,
        pending: &VecDeque<PathBuf>,
        outcomes: &mut FxHashMap<PathBuf, Result<FileOutcome, Error>>,
        arenas: &mut ParseArenas,
        arena_pool: &Mutex<Vec<ParseArenas>>,
    ) {
        let mut seen = FxHashSet::default();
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
        let results = self.analyze_batch(&batch, arenas, arena_pool);
        outcomes.extend(batch.into_iter().map(Path::to_path_buf).zip(results));
    }

    fn analyze_batch(
        &self,
        batch: &[&Path],
        arenas: &mut ParseArenas,
        arena_pool: &Mutex<Vec<ParseArenas>>,
    ) -> Vec<Result<FileOutcome, Error>> {
        if batch.is_empty() {
            return Vec::new();
        }
        let (modules, fs, is_host_fs, resolver, custom_conditions, target) = (
            &self.modules,
            self.fs,
            self.is_host_fs,
            &self.resolver,
            self.custom_conditions,
            self.target,
        );
        if let [path] = batch {
            return vec![modules.analyze_file(
                path,
                fs,
                is_host_fs,
                resolver,
                custom_conditions,
                target,
                arenas,
            )];
        }
        batch
            .par_iter()
            .map_init(
                || PooledArenas::acquire(arena_pool),
                |worker_arenas, &path| {
                    modules.analyze_file(
                        path,
                        fs,
                        is_host_fs,
                        resolver,
                        custom_conditions,
                        target,
                        worker_arenas.get_mut(),
                    )
                },
            )
            .collect()
    }

    fn visit(
        &mut self,
        path: PathBuf,
        reach: Reach,
        outcomes: &mut FxHashMap<PathBuf, Result<FileOutcome, Error>>,
    ) -> Result<(), Error> {
        match self.visited.get(&path).copied() {
            Some(Reach::Optional) if reach == Reach::Required => {
                self.visited.insert(path.clone(), Reach::Required);
                self.required.insert(path.clone());
                if let Some(error) = self.optional_unparsed.remove(&path) {
                    return Err(error);
                }
                self.discover_package_manifest(&path, reach);
                let Some(module) = self.optional_modules.remove(&path) else {
                    return Ok(());
                };
                self.walk_dependencies(&path, &module.parsed, reach)?;
                return self.expand_module_dirs(&path, &module.parsed, reach);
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

        let outcome = outcomes.remove(&path).expect("prepared module");
        let FileOutcome { parsed, output } = match outcome {
            Ok(outcome) => outcome,
            Err(error) if reach == Reach::Optional => {
                self.output.warnings.push(Warning::new(
                    format!(
                        "{}: optional module could not be analyzed ({error}); packed as data",
                        path.display()
                    ),
                    false,
                ));
                self.optional_unparsed.insert(path, error);
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        self.output.warnings.extend(output.warnings);
        self.output.missing_assets.extend(output.missing_assets);
        for (file, apis) in output.data_assets {
            let (canonical, crossed) = self.canonicalize_path(&file);
            if !crossed {
                self.direct_edges.insert((path.clone(), canonical.clone()));
            }
            for api in apis {
                self.record_provenance(
                    canonical.clone(),
                    FileProvenance::StaticAsset {
                        from: path.clone(),
                        api,
                    },
                );
            }
            self.output.data_files.insert(canonical);
        }
        self.output.global_modules.extend(output.global_modules);
        for (module, reasons) in output.capability_reasons {
            let entry = self.output.capability_reasons.entry(module).or_default();
            for (reason, paths) in reasons {
                entry.entry(reason).or_default().extend(paths);
            }
        }
        self.discover_package_manifest(&path, reach);
        let warnings = self.output.warnings.len();
        self.walk_dependencies(&path, &parsed, reach)?;
        let optional_warnings =
            (reach == Reach::Optional).then(|| self.output.warnings.split_off(warnings));
        self.expand_module_dirs(&path, &parsed, reach)?;
        if let Some(warnings) = optional_warnings {
            self.optional_modules
                .insert(path, OptionalModule { parsed, warnings });
        }
        Ok(())
    }

    fn optional_dependencies_for(&mut self, path: &Path) -> Rc<[String]> {
        let Some(directory) = path.parent() else {
            return Rc::from([]);
        };
        if let Some(deps) = self.optional_dependencies.get(directory) {
            return Rc::clone(deps);
        }
        let deps: Rc<[String]> = self.resolver.optional_dependencies(path).into();
        self.optional_dependencies
            .insert(directory.to_path_buf(), Rc::clone(&deps));
        deps
    }

    fn is_excluded_platform_package(&mut self, resolved: &Path) -> bool {
        if !thinpack_resolve::is_under_node_modules(resolved) {
            return false;
        }
        let Some(manifest_path) = pkg_util::installed_package_manifest(resolved) else {
            return false;
        };
        if let Some(&matches) = self.platform_matches.get(&manifest_path) {
            return !matches;
        }
        let matches = self
            .modules
            .package_manifest(&manifest_path, &self.resolver)
            .is_none_or(|parsed| parsed.matches_target(self.target));
        self.platform_matches.insert(manifest_path, matches);
        !matches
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
        let optional_dependencies = self.optional_dependencies_for(path);
        for ((specifier, is_import), entry) in &parsed.specifiers {
            let usage = entry.usage;
            if native_addons::is_native_addon_loader_package(specifier) {
                self.output.global_modules.insert("napi".to_owned());
                self.output
                    .capability_reasons
                    .entry("napi".to_owned())
                    .or_default()
                    .entry(CapabilityReason::NativeAddon)
                    .or_default()
                    .insert(path.to_path_buf());
            }
            let is_optional_dep =
                thinpack_resolve::is_optional_dependency(specifier, &optional_dependencies);
            let direct_optional =
                usage.optional || is_dependency_metadata(specifier, *is_import) || is_optional_dep;
            let optional_edge = optional_subtree || direct_optional;
            if record_builtin(
                specifier,
                optional_edge,
                path,
                &mut self.builtins,
                &mut self.output.warnings,
            )? {
                continue;
            }
            let target_optional =
                optional_edge || (usage.deferred && *is_import && !usage.resolve_only);
            let conditions = Conditions::with_custom(*is_import, self.custom_conditions);
            let skip_missing_other_platform = is_optional_dep
                && manifest::optional_dependency_targets_other_platform(
                    thinpack_resolve::package_name(specifier),
                    self.target,
                );
            let (resolved, crossed_symlink) = match self
                .resolver
                .resolve_path_traced(specifier, path, conditions)
            {
                Ok(resolved) => resolved,
                Err(error)
                    if skip_missing_other_platform
                        && matches!(error, thinpack_resolve::Error::NotFound) =>
                {
                    continue;
                }
                Err(error) => {
                    self.handle_resolve_error(
                        error,
                        specifier,
                        *is_import,
                        usage.with_optional(optional_edge),
                        path,
                    )?;
                    continue;
                }
            };
            if !crossed_symlink {
                self.direct_edges
                    .insert((path.to_path_buf(), resolved.clone()));
            }
            if (optional_edge || usage.conditional) && self.is_excluded_platform_package(&resolved)
            {
                continue;
            }
            for &origin in &entry.origins {
                self.record_provenance(
                    resolved.clone(),
                    provenance_for_edge(origin, path, specifier),
                );
            }
            self.enqueue_resolved_dependency(resolved, usage, optional_edge, target_optional);
        }
        Ok(())
    }

    fn enqueue_resolved_dependency(
        &mut self,
        resolved: PathBuf,
        usage: Usage,
        optional_edge: bool,
        target_optional: bool,
    ) {
        if usage.deferred
            && !usage.resolve_only
            && !thinpack_resolve::is_javascript(&resolved)
            && !is_json(&resolved)
            && !is_native_addon(&resolved)
        {
            self.output.data_files.insert(resolved);
            return;
        }
        if usage.resolve_only {
            if thinpack_resolve::is_javascript(&resolved) {
                self.queue_module(
                    resolved,
                    if optional_edge {
                        Reach::Optional
                    } else {
                        Reach::Required
                    },
                );
            } else {
                if !optional_edge {
                    self.required_data.insert(resolved.clone());
                }
                self.output.data_files.insert(resolved);
            }
        } else if target_optional {
            self.queue_optional(resolved);
        } else {
            self.queue_required(resolved);
        }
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

    fn queue_module(&mut self, path: PathBuf, reach: Reach) {
        match reach {
            Reach::Required => self.queue_required(path),
            Reach::Optional => self.queue_optional(path),
        }
    }

    fn discover_package_manifest(&mut self, path: &Path, reach: Reach) {
        let Some(manifest_path) = self.package_manifest_path(path) else {
            return;
        };
        let previous = self.discovered_packages.get(&manifest_path).copied();
        if previous.is_some_and(|prev| prev >= reach) {
            return;
        }
        self.discovered_packages
            .insert(manifest_path.clone(), reach);
        let first_visit = previous.is_none();

        let Some(parsed) = self
            .modules
            .package_manifest(&manifest_path, &self.resolver)
        else {
            return;
        };
        let Some(package_root) = manifest_path.parent() else {
            return;
        };

        if first_visit && !parsed.pkg_assets.is_empty() {
            for asset in
                manifest::expand_manifest_patterns(self.fs, package_root, &parsed.pkg_assets)
            {
                let (canonical, crossed) = self.canonicalize_path(&asset);
                if !crossed {
                    self.direct_edges
                        .insert((manifest_path.clone(), canonical.clone()));
                }
                self.record_provenance(
                    canonical.clone(),
                    FileProvenance::PackageManifestAssets {
                        manifest: manifest_path.clone(),
                        field: "pkg.assets",
                    },
                );
                self.output.data_files.insert(canonical);
            }
        }

        if thinpack_resolve::is_under_node_modules(&manifest_path)
            && let Some(thinpack) = &parsed.thinpack
        {
            for file in manifest::expand_manifest_patterns(self.fs, package_root, &thinpack.include)
            {
                let (canonical, crossed) = self.canonicalize_path(&file);
                if !crossed {
                    self.direct_edges
                        .insert((manifest_path.clone(), canonical.clone()));
                }
                self.record_provenance(
                    canonical.clone(),
                    FileProvenance::PackageManifestAssets {
                        manifest: manifest_path.clone(),
                        field: "thinpack.include",
                    },
                );
                if thinpack_resolve::is_javascript(&canonical) {
                    self.queue_module(canonical, reach);
                } else {
                    self.output.data_files.insert(canonical);
                }
            }
            if first_visit {
                for capability in &thinpack.with {
                    if let Some(module) = thinpack_caps::module(capability) {
                        self.output.global_modules.insert(module.name.to_owned());
                        self.output
                            .capability_reasons
                            .entry(module.name.to_owned())
                            .or_default()
                            .entry(CapabilityReason::PackageManifest)
                            .or_default()
                            .insert(manifest_path.clone());
                        for builtin in module.builtins {
                            self.builtins
                                .entry((*builtin).to_owned())
                                .or_default()
                                .insert(manifest_path.clone());
                        }
                    } else {
                        self.output.warnings.push(Warning::new(
                            format!(
                                "{}: unknown capability `{capability}` declared in `thinpack.with`",
                                manifest_path.display()
                            ),
                            false,
                        ));
                    }
                }
            }
        }
    }

    fn package_manifest_path(&mut self, path: &Path) -> Option<PathBuf> {
        if thinpack_resolve::is_under_node_modules(path) {
            let manifest = pkg_util::installed_package_manifest(path)?;
            return self.resolver.is_file(&manifest).then_some(manifest);
        }
        let directory = path.parent()?;
        if let Some(cached) = self.manifest_roots.get(directory) {
            return cached.clone();
        }
        let found = pkg_util::find_ancestor_dir(
            path,
            |dir| self.resolver.is_file(&dir.join("package.json")),
            |dir| dir.file_name().is_some_and(|name| name == "node_modules"),
        )
        .map(|dir| dir.join("package.json"));
        self.manifest_roots
            .insert(directory.to_path_buf(), found.clone());
        found
    }

    fn expand_module_dirs(
        &mut self,
        from: &Path,
        parsed: &ParsedModule,
        reach: Reach,
    ) -> Result<(), Error> {
        self.expand_static_dirs(from, &parsed.static_dirs, &parsed.dir_origins, reach)?;
        self.expand_static_dirs(
            from,
            &parsed.guarded_dirs,
            &parsed.dir_origins,
            Reach::Optional,
        )
    }

    fn expand_static_dirs(
        &mut self,
        from: &Path,
        dirs: &BTreeMap<PathBuf, StaticDir>,
        dir_origins: &BTreeMap<PathBuf, BTreeSet<StaticDirOrigin>>,
        reach: Reach,
    ) -> Result<(), Error> {
        for (raw_directory, filter) in dirs {
            let (directory, dir_crossed) = self.canonicalize_path(raw_directory);
            record_static_dir(&mut self.static_dirs, directory.clone(), filter.clone());
            if self.skipped.contains(&directory) {
                continue;
            }
            let collect_data = filter.is_enumerated() && !self.expanded_data.contains(&directory);
            let previously_expanded = self.expanded_extensions.get(directory.as_path());
            let extensions: BTreeSet<_> = filter
                .module_extensions()
                .into_iter()
                .flatten()
                .filter(|extension| {
                    previously_expanded.is_none_or(|expanded| {
                        !expanded.required.contains(*extension)
                            && (reach != Reach::Optional || !expanded.optional.contains(*extension))
                    })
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
                .expand(&directory, &filter, collect_data, collect_modules)
                .map_err(|error| Error::Scan {
                    directory: directory.clone(),
                    message: error.to_string(),
                })?;
            if let Some(reason) = expansion.skipped {
                self.output.warnings.push(Warning::with_hint(
                    format!("static directory {} {reason}", directory.display()),
                    false,
                    WarningHint::IncludePath,
                ));
                self.skipped.insert(directory.clone());
                continue;
            }
            let provenances = dir_provenances(from, &directory, dir_origins.get(raw_directory));
            if collect_data {
                self.expanded_data.insert(directory.clone());
                for file in expansion.data {
                    let (canonical, file_crossed) = self.canonicalize_path(&file);
                    if !dir_crossed && !file_crossed {
                        self.direct_edges
                            .insert((from.to_path_buf(), canonical.clone()));
                    }
                    for provenance in &provenances {
                        self.record_provenance(canonical.clone(), provenance.clone());
                    }
                    self.scanned_data.insert(canonical);
                }
            }
            if collect_modules {
                let entry = self
                    .expanded_extensions
                    .entry(directory.clone())
                    .or_default();
                match reach {
                    Reach::Required => entry.required.extend(extensions),
                    Reach::Optional => entry.optional.extend(extensions),
                }
                let mut modules = expansion.modules;
                modules.sort();
                modules.dedup();
                for path in modules {
                    let (path, file_crossed) = self.canonicalize_path(&path);
                    if !dir_crossed && !file_crossed {
                        self.direct_edges.insert((from.to_path_buf(), path.clone()));
                    }
                    for provenance in &provenances {
                        self.record_provenance(path.clone(), provenance.clone());
                    }
                    if thinpack_resolve::is_javascript(&path) {
                        self.queue_module(path, reach);
                    } else {
                        let current = self.data_roots.entry(path).or_insert(reach);
                        *current = (*current).max(reach);
                    }
                }
            }
        }
        Ok(())
    }

    fn handle_resolve_error(
        &mut self,
        error: thinpack_resolve::Error,
        specifier: &str,
        is_import: bool,
        usage: Usage,
        from: &Path,
    ) -> Result<(), Error> {
        match error {
            error if usage.optional => {
                let status = if matches!(error, thinpack_resolve::Error::NotFound) {
                    "is missing"
                } else {
                    "could not be resolved"
                };
                self.output.warnings.push(Warning::new(
                    format!(
                        "{}: optional dependency `{specifier}` {status} ({error}). The app must handle the error",
                        from.display()
                    ),
                    false,
                ));
                Ok(())
            }
            error if usage.conditional => {
                let status = if matches!(error, thinpack_resolve::Error::NotFound) {
                    "is missing"
                } else {
                    "could not be resolved"
                };
                self.output.warnings.push(Warning::new(
                    format!(
                        "{}: conditional dependency `{specifier}` {status} ({error}). The app must handle the error if this branch runs",
                        from.display()
                    ),
                    false,
                ));
                Ok(())
            }
            error
                if self
                    .allow_missing
                    .contains(thinpack_resolve::package_name(specifier)) =>
            {
                self.output.warnings.push(Warning::with_hint(
                    format!(
                        "{}: dependency `{specifier}` is allowed to be missing ({error})",
                        from.display()
                    ),
                    false,
                    WarningHint::ExcludedMissing,
                ));
                Ok(())
            }
            error
                if matches!(error, thinpack_resolve::Error::NotFound)
                    && usage.deferred
                    && is_undeclared_dependency(specifier, from, &self.resolver) =>
            {
                self.output.warnings.push(Warning::new(
                    format!(
                        "{}: undeclared dependency `{specifier}` is missing ({error}); the package manifest does not declare it and the app must handle the error if that path runs",
                        from.display()
                    ),
                    false,
                ));
                Ok(())
            }
            error if usage.resolve_only && matches!(error, thinpack_resolve::Error::NotFound) => {
                self.output.warnings.push(Warning::new(
                    format!(
                        "{}: resolve-only target `{specifier}` is missing ({error}); the reference is kept and fails at run time if reached",
                        from.display()
                    ),
                    false,
                ));
                Ok(())
            }
            error if matches!(error, thinpack_resolve::Error::NotFound) && usage.deferred => {
                self.output.warnings.push(Warning::new(
                    format!(
                        "{}: deferred dependency `{specifier}` is missing ({error}); it is only resolved if that code path runs",
                        from.display()
                    ),
                    false,
                ));
                Ok(())
            }
            error => {
                let mut message = error.to_string();
                if matches!(error, thinpack_resolve::Error::NotFound)
                    && let Some(hint) = crate::typescript::relative_import_hint(
                        specifier,
                        from,
                        is_import,
                        &self.resolver,
                    )
                {
                    message.push_str(". ");
                    message.push_str(&hint);
                }
                Err(Error::Resolve {
                    specifier: specifier.to_owned(),
                    from: from.to_path_buf(),
                    message,
                })
            }
        }
    }
}

fn provenance_for_edge(origin: EdgeOrigin, from: &Path, specifier: &str) -> FileProvenance {
    match origin {
        EdgeOrigin::StaticImport => FileProvenance::StaticImport {
            from: from.to_path_buf(),
            specifier: specifier.to_owned(),
        },
        EdgeOrigin::StaticRequire => FileProvenance::StaticRequire {
            from: from.to_path_buf(),
            specifier: specifier.to_owned(),
        },
        EdgeOrigin::DynamicImport => FileProvenance::DynamicImport {
            from: from.to_path_buf(),
            specifier: specifier.to_owned(),
        },
        EdgeOrigin::ResolveOnly => FileProvenance::ResolveOnly {
            from: from.to_path_buf(),
            specifier: specifier.to_owned(),
        },
        EdgeOrigin::Worker => FileProvenance::Worker {
            from: from.to_path_buf(),
        },
        EdgeOrigin::NativeAddon(loader) => FileProvenance::NativeAddon {
            from: from.to_path_buf(),
            loader,
        },
    }
}

fn dir_provenances(
    from: &Path,
    directory: &Path,
    origins: Option<&BTreeSet<StaticDirOrigin>>,
) -> Vec<FileProvenance> {
    let Some(origins) = origins.filter(|set| !set.is_empty()) else {
        return vec![FileProvenance::StaticDir {
            from: from.to_path_buf(),
            dir: directory.to_path_buf(),
        }];
    };
    origins
        .iter()
        .map(|origin| match origin {
            StaticDirOrigin::Directory => FileProvenance::StaticDir {
                from: from.to_path_buf(),
                dir: directory.to_path_buf(),
            },
            StaticDirOrigin::PackageFallback(package_root) => FileProvenance::PackageFallback {
                from: from.to_path_buf(),
                package_root: package_root.clone(),
            },
            StaticDirOrigin::PlatformOptional(package) => FileProvenance::PlatformOptionalPackage {
                from: from.to_path_buf(),
                package: package.clone(),
            },
        })
        .collect()
}

fn is_dependency_metadata(specifier: &str, is_import: bool) -> bool {
    !is_import && specifier.ends_with("/package.json") && pkg_util::is_package_specifier(specifier)
}

fn is_undeclared_dependency(specifier: &str, from: &Path, resolver: &Resolver<'_>) -> bool {
    pkg_util::is_package_specifier(specifier)
        && thinpack_resolve::is_under_node_modules(from)
        && resolver.declared_dependency(from, specifier) == Some(false)
}

fn record_builtin(
    specifier: &str,
    optional: bool,
    from: &Path,
    builtins: &mut BTreeMap<String, BTreeSet<PathBuf>>,
    warnings: &mut Vec<Warning>,
) -> Result<bool, Error> {
    let Some(module) = thinpack_caps::module_for_specifier(specifier) else {
        if !specifier.starts_with("node:") && !thinpack_caps::is_node_builtin(specifier) {
            return Ok(false);
        }
        if optional {
            warnings.push(Warning::new(
                format!(
                    "{}: unsupported Node.js builtin `{specifier}` may be absent; the app must handle ERR_UNKNOWN_BUILTIN_MODULE",
                    from.display()
                ),
                false,
            ));
            return Ok(true);
        }
        return Err(Error::UnknownBuiltin {
            specifier: specifier.to_owned(),
            from: from.to_path_buf(),
        });
    };
    if module.optional && optional {
        warnings.push(Warning::new(
            format!(
                "{}: optional builtin `{specifier}` may be absent; the app must handle ERR_UNKNOWN_BUILTIN_MODULE",
                from.display()
            ),
            false,
        ));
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

fn is_json(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "json")
}

fn is_native_addon(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "node")
}

struct IncludedPayload<'a> {
    entry: &'a Path,
    explicit_roots: &'a [PathBuf],
    package_root: Option<&'a Path>,
    files: &'a BTreeSet<PathBuf>,
    data_files: &'a BTreeSet<PathBuf>,
    manifests: &'a BTreeSet<PathBuf>,
    root_manifest: Option<&'a Path>,
}

impl IncludedPayload<'_> {
    fn warn_missing_assets(
        &self,
        missing_assets: Vec<(PathBuf, PathBuf)>,
        warnings: &mut Vec<Warning>,
    ) {
        if missing_assets.is_empty() {
            return;
        }
        let common_root = self.common_valid_root();
        let included: FxHashSet<PathBuf> = self
            .files
            .iter()
            .chain(self.data_files)
            .chain(self.manifests)
            .map(PathBuf::as_path)
            .chain(self.root_manifest)
            .map(thinpack_resolve::normalize)
            .collect();
        for (from, asset) in missing_assets {
            if !Self::contains_virtual(&common_root, &included, &asset) {
                warnings.push(Warning::with_hint(
                    format!(
                        "{}: static asset {} is missing",
                        from.display(),
                        asset.display()
                    ),
                    false,
                    WarningHint::IncludePath,
                ));
            }
        }
    }

    fn common_valid_root(&self) -> PathBuf {
        let mut common = self.entry.to_path_buf();
        for root in self
            .explicit_roots
            .iter()
            .map(PathBuf::as_path)
            .chain(self.package_root)
        {
            common = common_path_prefix(&common, root);
        }
        common
    }

    fn contains_virtual(common_root: &Path, included: &FxHashSet<PathBuf>, asset: &Path) -> bool {
        let Some(relative) = crate::payload::strip_virtual_root(asset) else {
            return false;
        };
        common_root.ancestors().any(|candidate_root| {
            !candidate_root.as_os_str().is_empty()
                && included.contains(&thinpack_resolve::normalize(
                    &candidate_root.join(&relative),
                ))
        })
    }
}

fn common_path_prefix(left: &Path, right: &Path) -> PathBuf {
    left.components()
        .zip(right.components())
        .take_while(|(left, right)| left == right)
        .map(|(component, _)| component)
        .collect()
}
