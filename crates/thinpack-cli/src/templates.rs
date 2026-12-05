use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use thinpack_caps::Module;
use thinpack_pack::Backend;

use crate::options::{DEFAULT_BACKEND, Options};

/// The template binary: the CLI looks for it next to itself, and a cache entry is a copy of it.
/// Windows binaries carry an extension, POSIX ones do not.
fn runtime_binary() -> String {
    format!("thinpack-rt{}", std::env::consts::EXE_SUFFIX)
}

#[derive(Clone, Debug)]
pub(crate) struct TemplateInfo {
    pub version: String,
    pub backend: Backend,
    pub capabilities_hash: u64,
    pub capabilities: Vec<String>,
}

impl TemplateInfo {
    fn missing(&self, required: &[&'static Module]) -> Vec<&'static str> {
        required
            .iter()
            .map(|module| module.name)
            .filter(|name| !self.capabilities.iter().any(|have| have == *name))
            .collect()
    }

    fn matches_target(&self, target: &thinpack_pack::Template) -> bool {
        self.version == target.version
            && self.backend == target.backend
            && self.capabilities_hash == target.capabilities_hash
    }

    fn validate_target(
        &self,
        binary: &Path,
        target: &thinpack_pack::Template,
        required: &[String],
    ) -> Result<(), Box<dyn Error>> {
        if !self.matches_target(target) {
            return Err(format!(
                "{} is template {}/{}#{:016x}, but the artifact was packed for {}/{}#{:016x}; \
                 pass --template with the matching runtime",
                binary.display(),
                self.version,
                self.backend,
                self.capabilities_hash,
                target.version,
                target.backend,
                target.capabilities_hash,
            )
            .into());
        }
        let missing: Vec<&str> = required
            .iter()
            .map(String::as_str)
            .filter(|name| !self.capabilities.iter().any(|have| have == *name))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "{} is missing capabilities required by the artifact: {}",
                binary.display(),
                missing.join(", ")
            )
            .into());
        }
        Ok(())
    }

    fn validate(
        &self,
        binary: &Path,
        required: &[&'static Module],
        backend: Option<Backend>,
    ) -> Result<(), Box<dyn Error>> {
        if let Some(backend) = backend
            && backend != self.backend
        {
            return Err(format!(
                "{} uses the {} backend, but --backend {backend} was requested",
                binary.display(),
                self.backend
            )
            .into());
        }
        let missing = self.missing(required);
        if !missing.is_empty() {
            return Err(format!(
                "{} is missing capabilities: {}\npass --template with a runtime that provides them",
                binary.display(),
                missing.join(", ")
            )
            .into());
        }
        Ok(())
    }
}

pub(crate) struct ResolvedTemplate {
    pub path: PathBuf,
    pub info: TemplateInfo,
}

impl ResolvedTemplate {
    fn discover(
        path: PathBuf,
        required: &[&'static Module],
        backend: Option<Backend>,
    ) -> Option<Self> {
        let info = inspect(&path).ok()?;
        if info.version != env!("CARGO_PKG_VERSION")
            || info.validate(&path, required, backend).is_err()
        {
            return None;
        }
        Some(Self { path, info })
    }
}

pub(crate) fn inspect(binary: &Path) -> Result<TemplateInfo, Box<dyn Error>> {
    let info = run(binary, "--template-info")?;
    let mut version = None;
    let mut backend = None;
    let mut template_api = None;
    let mut capabilities_hash = None;
    for line in info.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key {
            "version" => version = Some(value.to_owned()),
            "backend" => {
                backend = Some(Backend::parse(value).ok_or_else(|| {
                    format!("{} reports unknown backend `{value}`", binary.display())
                })?);
            }
            "template-api" => template_api = Some(value),
            "capabilities-hash" => {
                capabilities_hash = Some(
                    u64::from_str_radix(value.trim_start_matches("0x"), 16)
                        .map_err(|error| format!("template capabilities-hash: {error}"))?,
                );
            }
            _ => {}
        }
    }

    if template_api != Some(thinpack_pack::TEMPLATE_API) {
        return Err(format!(
            "{} reports template API {}; expected {}. Use a runtime from a matching release.",
            binary.display(),
            template_api.unwrap_or("(unreported)"),
            thinpack_pack::TEMPLATE_API,
        )
        .into());
    }

    let capabilities = run(binary, "--capabilities")?
        .lines()
        .filter_map(|line| line.strip_prefix("module "))
        .map(str::to_owned)
        .collect();

    Ok(TemplateInfo {
        version: version.ok_or("template reported no version")?,
        backend: backend.ok_or("template reported no backend")?,
        capabilities_hash: capabilities_hash.ok_or("template reported no capabilities hash")?,
        capabilities,
    })
}

fn run(binary: &Path, argument: &str) -> Result<String, Box<dyn Error>> {
    let output = Command::new(binary)
        .arg(argument)
        .output()
        .map_err(|error| format!("{}: {error}", binary.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{} {argument} failed: {}",
            binary.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    String::from_utf8(output.stdout)
        .map_err(|_| format!("{} {argument}: output is not UTF-8", binary.display()).into())
}

pub(crate) struct Cache {
    root: PathBuf,
}

impl Cache {
    pub(crate) fn from_env() -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            root: thinpack_pack::cache_root()?,
        })
    }

    fn template_dir(&self, version: &str, backend: Backend, capabilities_hash: u64) -> PathBuf {
        self.root
            .join("templates")
            .join(version)
            .join(backend.name())
            .join(format!("{capabilities_hash:016x}"))
    }

    fn find_target(
        &self,
        target: &thinpack_pack::Template,
        required: &[String],
    ) -> Result<Option<ResolvedTemplate>, Box<dyn Error>> {
        let binary = self
            .template_dir(&target.version, target.backend, target.capabilities_hash)
            .join(runtime_binary());
        if !binary.is_file() {
            return Ok(None);
        }
        let info = inspect(&binary)?;
        info.validate_target(&binary, target, required)?;
        Ok(Some(ResolvedTemplate { path: binary, info }))
    }

    fn find(
        &self,
        required: &[&'static Module],
        backend: Option<Backend>,
    ) -> Result<Option<ResolvedTemplate>, Box<dyn Error>> {
        let mut candidates = BTreeMap::<_, Vec<_>>::new();
        for entry in self.walk()? {
            // The cache keeps entries from older CLI versions, whose templates
            // predate the current manifest format and cannot serve this pack.
            if entry.version != env!("CARGO_PKG_VERSION") {
                continue;
            }
            if backend.is_some_and(|wanted| wanted != entry.backend) {
                continue;
            }
            let binary = entry.directory.join(runtime_binary());
            if !binary.is_file() {
                continue;
            }
            if required
                .iter()
                .all(|module| entry.capabilities.contains(module.name))
            {
                candidates
                    .entry(entry.backend)
                    .or_default()
                    .push((entry.capabilities.len(), binary));
            }
        }

        let mut matches: Vec<_> = candidates
            .into_iter()
            .filter_map(|(backend, mut binaries)| {
                binaries.sort_unstable();
                binaries.into_iter().find_map(|(_, binary)| {
                    ResolvedTemplate::discover(binary, required, Some(backend))
                })
            })
            .collect();
        if matches.len() > 1 {
            return Err(format!(
                "templates for multiple backends are cached ({}); pass --backend",
                matches
                    .iter()
                    .map(|template| template.info.backend.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
            .into());
        }
        Ok(matches.pop())
    }

    pub(crate) fn entries(&self) -> Result<Vec<CacheEntry>, Box<dyn Error>> {
        let mut entries: Vec<CacheEntry> = self
            .walk()?
            .into_iter()
            .map(|entry| CacheEntry {
                version: entry.version,
                backend: entry.backend,
                capabilities: entry.capabilities.len(),
                path: entry.directory.join(runtime_binary()),
            })
            .collect();
        #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
        entries.extend(
            crate::link_kit::cached_runtimes(&self.root, None).filter_map(|path| {
                let info = inspect(&path).ok()?;
                Some(CacheEntry {
                    version: info.version,
                    backend: info.backend,
                    capabilities: info.capabilities.len(),
                    path,
                })
            }),
        );
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(entries)
    }

    fn walk(&self) -> Result<Vec<CachedTemplate>, Box<dyn Error>> {
        let templates = self.root.join("templates");
        if !templates.is_dir() {
            return Ok(Vec::new());
        }

        let mut found = Vec::new();
        for version in fs::read_dir(&templates)?.flatten() {
            let version_name = version.file_name().to_string_lossy().into_owned();
            for backend in fs::read_dir(version.path())?.flatten() {
                let backend_name = backend.file_name().to_string_lossy().into_owned();
                let Some(backend_kind) = Backend::parse(&backend_name) else {
                    continue;
                };
                for entry in fs::read_dir(backend.path())?.flatten() {
                    let Ok(capabilities) = fs::read_to_string(entry.path().join("capabilities"))
                    else {
                        continue;
                    };
                    found.push(CachedTemplate {
                        version: version_name.clone(),
                        backend: backend_kind,
                        directory: entry.path(),
                        capabilities: capabilities.lines().map(str::to_owned).collect(),
                    });
                }
            }
        }
        Ok(found)
    }
}

struct CachedTemplate {
    version: String,
    backend: Backend,
    directory: PathBuf,
    capabilities: BTreeSet<String>,
}

pub(crate) struct CacheEntry {
    pub version: String,
    pub backend: Backend,
    pub capabilities: usize,
    pub path: PathBuf,
}

fn sibling_template() -> Option<PathBuf> {
    let template = std::env::current_exe()
        .ok()?
        .parent()?
        .join(runtime_binary());
    template.is_file().then_some(template)
}

pub(crate) fn resolve_packed_template(
    packed: &Path,
    template: Option<&Path>,
    target: &thinpack_pack::Template,
    required: &[String],
) -> Result<ResolvedTemplate, Box<dyn Error>> {
    let version = env!("CARGO_PKG_VERSION");
    if target.version != version {
        return Err(format!(
            "{} was packed by thinpack {}; use the matching thinpack CLI instead of {version}",
            packed.display(),
            target.version
        )
        .into());
    }
    if let Some(template) = template {
        let info = inspect(template)?;
        info.validate_target(template, target, required)?;
        return Ok(ResolvedTemplate {
            path: template.to_path_buf(),
            info,
        });
    }

    let cache = Cache::from_env()?;
    if let Some(found) = cache.find_target(target, required)? {
        return Ok(found);
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
    if target.backend == Backend::QuickJs {
        for path in crate::link_kit::cached_runtimes(&cache.root, Some(target.capabilities_hash)) {
            if let Ok(info) = inspect(&path)
                && info.validate_target(&path, target, required).is_ok()
            {
                return Ok(ResolvedTemplate { path, info });
            }
        }
    }
    if let Some(sibling) = sibling_template() {
        let info = inspect(&sibling)?;
        if info.matches_target(target) {
            info.validate_target(&sibling, target, required)?;
            return Ok(ResolvedTemplate {
                path: sibling,
                info,
            });
        }
    }

    Err(format!(
        "no runtime template matches the payload in {} ({}/{}#{:016x}); \
         install a matching release or pass --template <thinpack-rt>",
        packed.display(),
        target.version,
        target.backend,
        target.capabilities_hash,
    )
    .into())
}

pub(crate) fn resolve_pack_template(
    options: &Options,
    required: &[&'static Module],
) -> Result<ResolvedTemplate, Box<dyn Error>> {
    #[cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]
    {
        let installed = if options.template.is_none()
            && options.link_kit.is_none()
            && options.backend.unwrap_or(DEFAULT_BACKEND) == DEFAULT_BACKEND
        {
            crate::link_kit::installed()?
        } else {
            None
        };
        if let Some(kit) = options.link_kit.as_deref().or(installed.as_deref()) {
            return crate::link_kit::resolve(kit, required, options.backend).map_err(|error| {
                format!(
                    "{error}\nUse a matching Linux x86_64 GNU QuickJS link kit or pass --template <thinpack-rt>."
                )
                .into()
            });
        }
    }
    #[cfg(not(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu")))]
    if let Some(kit) = &options.link_kit {
        return Err(format!(
            "{}: link kits require Linux x86_64 GNU and QuickJS; use the prebuilt runtime or pass --template <thinpack-rt>",
            kit.display()
        )
        .into());
    }

    resolve_template(options, required)
}

pub(crate) fn resolve_template(
    options: &Options,
    required: &[&'static Module],
) -> Result<ResolvedTemplate, Box<dyn Error>> {
    if let Some(template) = &options.template {
        let info = inspect(template)?;
        info.validate(template, required, options.backend)?;
        return Ok(ResolvedTemplate {
            path: template.clone(),
            info,
        });
    }

    let cache = Cache::from_env()?;
    let sibling = sibling_template()
        .and_then(|path| ResolvedTemplate::discover(path, required, options.backend));
    let backend = options
        .backend
        .or_else(|| sibling.as_ref().map(|template| template.info.backend));
    if let Some(found) = cache.find(required, backend)? {
        return Ok(found);
    }
    if let Some(sibling) = sibling {
        return Ok(sibling);
    }

    let backend = options.backend.unwrap_or(DEFAULT_BACKEND);
    Err(format!(
        "no {backend} template covers these capabilities: {}\n\
         install a matching release or pass --template <thinpack-rt>",
        required
            .iter()
            .map(|module| module.name)
            .collect::<Vec<_>>()
            .join(", ")
    )
    .into())
}
