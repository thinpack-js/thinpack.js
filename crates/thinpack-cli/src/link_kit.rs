use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow, bail};
use thinpack_caps::Module;
#[cfg(unix)]
use thinpack_link::Platform;
use thinpack_link::{KitManifest, Linker, Target};
use thinpack_pack::{Backend, TEMPLATE_API};

use crate::templates::{
    ResolvedTemplate, TemplateInfo, TemplateMetadata, inspect, inspect_cached, runtime_binary,
};

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Kit {
    root: PathBuf,
    target: Target,
    manifest: KitManifest,
    backend: Backend,
}

pub(crate) struct Selection {
    root: PathBuf,
    target: Target,
    kit_id: String,
    linker: Linker,
    modules: Vec<&'static Module>,
    pub(crate) info: TemplateInfo,
}

impl Kit {
    fn load(backend: Option<Backend>) -> Result<Self> {
        let target = Target::current()
            .ok_or_else(|| anyhow!("link kits do not support this executable target"))?;
        let directory = std::env::current_exe()?
            .canonicalize()?
            .with_file_name("link-kit");
        let root = directory
            .canonicalize()
            .with_context(|| format!("{}: cannot open link kit", directory.display()))?;
        let path = root.join("kit.json");
        let manifest = KitManifest::load(&path).map_err(anyhow::Error::msg)?;
        let backend = manifest
            .validate(target, backend, VERSION, TEMPLATE_API)
            .map_err(anyhow::Error::msg)
            .with_context(|| path.display().to_string())?;

        Ok(Self {
            root,
            target,
            manifest,
            backend,
        })
    }

    fn select(self, required: &[&'static Module]) -> Result<Selection> {
        self.manifest
            .check_modules(required)
            .map_err(anyhow::Error::msg)?;
        let mut modules = required.to_vec();
        modules.sort_unstable_by_key(|module| module.registration_order);
        let names: Vec<_> = modules.iter().map(|module| module.name).collect();
        let info = TemplateInfo {
            version: self.manifest.version,
            backend: self.backend,
            capabilities_hash: thinpack_caps::capabilities_hash(&names),
            capabilities: names.into_iter().map(str::to_owned).collect(),
        };
        Ok(Selection {
            root: self.root,
            target: self.target,
            kit_id: self.manifest.id,
            linker: self.manifest.linker,
            modules,
            info,
        })
    }
}

impl Selection {
    fn link(&self, payload: Option<&Path>, output: &Path, cache_miss: bool) -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let selection = scratch.path().canonicalize()?.join("selection.o");
        fs::write(
            &selection,
            thinpack_link::selection(self.target, &self.modules)?,
        )?;
        let mut command = self
            .linker
            .command(
                &self.root,
                self.target,
                scratch.path(),
                &selection,
                payload,
                output,
            )
            .map_err(anyhow::Error::msg)?;
        let artifact = if payload.is_some() {
            "executable"
        } else {
            "runtime"
        };
        if cache_miss {
            let _ = writeln!(
                io::stderr(),
                "thinpack: runtime cache miss for {}-capability closure; linking {artifact} for {}...",
                self.modules.len(),
                self.target.triple
            );
        } else {
            let _ = writeln!(
                io::stderr(),
                "thinpack: linking {artifact} for {}...",
                self.target.triple
            );
        }
        let started = Instant::now();
        let result = command.output().with_context(|| {
            format!(
                "{}: cannot run kit linker",
                Path::new(command.get_program()).display()
            )
        })?;
        if !result.status.success() {
            bail!(
                "{}: link kit failed ({}): {}{}",
                self.root.display(),
                result.status,
                String::from_utf8_lossy(&result.stderr).trim(),
                String::from_utf8_lossy(&result.stdout).trim()
            );
        }
        let _ = writeln!(
            io::stderr(),
            "thinpack: linked {artifact} for {} in {:.1}s",
            self.target.triple,
            started.elapsed().as_secs_f64()
        );
        Ok(())
    }

    pub(crate) fn open(backend: Option<Backend>, required: &[&'static Module]) -> Result<Self> {
        Kit::load(backend)
            .map_err(|error| anyhow!("{error:#}\nInstall the matching Thinpack distribution."))?
            .select(required)
    }

    #[cfg(unix)]
    pub(crate) const fn packs_macho(&self) -> bool {
        matches!(self.target.platform, Platform::Darwin)
    }

    /// The WAMR shared library bundled with this kit, or an explicit override.
    pub(crate) fn wasm_library(&self) -> Option<PathBuf> {
        let names: &[&str] = match self.target.platform {
            Platform::Gnu => &["libiwasm.so"],
            Platform::Darwin => &["libiwasm.dylib"],
            Platform::GnuPe => &["iwasm.dll", "libiwasm.dll"],
            Platform::Musl => return None,
        };
        if let Some(path) = std::env::var_os("THINPACK_WAMR_LIB")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
        {
            return Some(path);
        }
        names
            .iter()
            .map(|name| self.root.join("lib").join(name))
            .chain(names.iter().map(|name| self.root.join(name)))
            .find(|path| path.is_file())
    }

    fn cached_runtime(&self, runtime: &Path) -> Option<ResolvedTemplate> {
        if !runtime.is_file() {
            return None;
        }
        let info = inspect_cached(runtime, Some(&self.info)).ok()?;
        (info == self.info).then(|| ResolvedTemplate {
            path: runtime.to_owned(),
            info,
        })
    }

    pub(crate) fn resolve(&self, root: &Path) -> Result<ResolvedTemplate> {
        let cache = self.cache_dir(root);
        let runtime = cache.join(runtime_binary());
        if let Some(cached) = self.cached_runtime(&runtime) {
            return Ok(cached);
        }

        fs::create_dir_all(&cache)?;
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(cache.join("runtime.lock"))?;
        lock.lock()?;
        if let Some(cached) = self.cached_runtime(&runtime) {
            return Ok(cached);
        }

        let staging = tempfile::tempdir_in(cache.canonicalize()?)?;
        let output = staging.path().join(runtime_binary());
        self.link(None, &output, true)?;
        let info = inspect(&output)?;
        if info != self.info {
            bail!(
                "{}: linked runtime metadata does not match the selected {} closure ({})",
                self.root.display(),
                self.info.backend,
                self.info.capabilities.join(", ")
            );
        }
        let metadata = TemplateMetadata::new(&output, &info)?;
        fs::rename(output, &runtime)?;
        metadata.write(&runtime)?;
        Ok(ResolvedTemplate {
            path: runtime,
            info,
        })
    }

    #[cfg(unix)]
    pub(crate) fn link_macho(&self, payload: &Path, output: &Path) -> Result<()> {
        self.link(Some(payload), output, false)
    }

    fn cache_dir(&self, root: &Path) -> PathBuf {
        cache_root(root)
            .join(&self.kit_id)
            .join(format!("{:016x}", self.info.capabilities_hash))
    }
}

fn cache_root(root: &Path) -> PathBuf {
    root.join("link-kits")
}

pub(crate) fn cached_runtimes(root: &Path, hash: Option<u64>) -> impl Iterator<Item = PathBuf> {
    cached_selections(root, hash)
        .map(|path| path.join(runtime_binary()))
        .filter(|path| path.is_file())
}

pub(crate) fn resolve_artifact(
    packed: &Path,
    manifest: &thinpack_pack::Manifest,
) -> Result<ResolvedTemplate> {
    let target = &manifest.template;
    if target.version != VERSION {
        bail!(
            "{} was packed by thinpack {}; use the matching thinpack CLI instead of {VERSION}",
            packed.display(),
            target.version
        );
    }
    let root = thinpack_pack::cache_root()?;
    for path in cached_runtimes(&root, Some(target.capabilities_hash)) {
        if let Ok(info) = inspect_cached(&path, None)
            && info.matches_target(target)
            && manifest
                .capabilities
                .iter()
                .all(|name| info.capabilities.contains(name))
        {
            return Ok(ResolvedTemplate { path, info });
        }
    }
    let modules = manifest
        .capabilities
        .iter()
        .map(|name| {
            thinpack_caps::module(name)
                .ok_or_else(|| anyhow!("artifact requires unknown capability `{name}`"))
        })
        .collect::<Result<Vec<_>>>()?;
    let selection = Selection::open(Some(target.backend), &modules)?;
    if !selection.info.matches_target(target) {
        bail!(
            "link kit selection has capabilities hash {:016x}; the artifact requires {:016x}",
            selection.info.capabilities_hash,
            target.capabilities_hash,
        );
    }
    selection.resolve(&root)
}

fn cached_selections(root: &Path, hash: Option<u64>) -> impl Iterator<Item = PathBuf> {
    let hash = hash.map(|hash| format!("{hash:016x}"));
    fs::read_dir(cache_root(root))
        .into_iter()
        .flatten()
        .flatten()
        .flat_map(move |kit| {
            let hash = hash.clone();
            fs::read_dir(kit.path())
                .into_iter()
                .flatten()
                .flatten()
                .filter(move |entry| {
                    hash.as_ref()
                        .is_none_or(|hash| entry.file_name() == hash.as_str())
                })
                .map(|entry| entry.path())
        })
}
