use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use thinpack_caps::Module;
use thinpack_link::{KIT_FORMAT, Platform, Target};
use thinpack_pack::Backend;

use crate::templates::{ResolvedTemplate, TemplateInfo, inspect};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Deserialize)]
struct Manifest {
    format: u32,
    target: String,
    abi: String,
    backend: String,
    version: String,
    template_api: String,
    id: String,
    modules: Vec<String>,
    linker: Linker,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Linker {
    Lld,
    GnuLd,
}

struct Kit {
    root: PathBuf,
    target: Target,
    manifest: Manifest,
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
    fn load(directory: Option<&Path>, backend: Option<Backend>) -> Result<Self, Box<dyn Error>> {
        let target = Target::current().ok_or("link kits do not support this executable target")?;
        let directory = match directory {
            Some(path) => path.to_path_buf(),
            None => std::env::current_exe()?
                .canonicalize()?
                .with_file_name("link-kit"),
        };
        let root = directory
            .canonicalize()
            .map_err(|error| format!("{}: cannot open link kit: {error}", directory.display()))?;
        let path = root.join("kit.json");
        let bytes = fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{}: invalid link kit manifest: {error}", path.display()))?;
        let backend = manifest
            .validate(target, backend)
            .map_err(|error| format!("{}: {error}", path.display()))?;

        Ok(Self {
            root,
            target,
            manifest,
            backend,
        })
    }

    fn select(self, required: &[&'static Module]) -> Result<Selection, Box<dyn Error>> {
        self.manifest.check_modules(required)?;
        let mut modules = required.to_vec();
        modules.sort_unstable_by_key(|module| module.registration_order);
        let names: Vec<_> = modules.iter().map(|module| module.name).collect();
        let info = TemplateInfo {
            version: self.manifest.version.clone(),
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
    fn link(&self, payload: Option<&Path>, output: &Path) -> Result<(), Box<dyn Error>> {
        let scratch = tempfile::tempdir()?;
        let selection = scratch.path().canonicalize()?.join("selection.o");
        fs::write(
            &selection,
            thinpack_link::selection(self.target, &self.modules)?,
        )?;
        let args = fs::read_to_string(self.root.join("link.args"))
            .map_err(|error| format!("{}: cannot read link.args: {error}", self.root.display()))?;
        let suffix = std::env::consts::EXE_SUFFIX;
        let linker = match self.linker {
            Linker::Lld if self.target.platform == Platform::GnuPe => {
                self.root.join("bin/ld.lld.exe")
            }
            Linker::Lld => self.root.join(format!("bin/rust-lld{suffix}")),
            Linker::GnuLd => self.root.join("bin/ld"),
        };
        let mut command = Command::new(&linker);
        command.current_dir(&self.root).env_clear();
        let flavor = match (self.linker, self.target.platform) {
            (Linker::Lld, Platform::Gnu | Platform::Musl) => Some("gnu"),
            (Linker::Lld, Platform::Darwin) => Some("darwin"),
            (Linker::Lld, Platform::Msvc) => Some("link"),
            (Linker::Lld, Platform::GnuPe) | (Linker::GnuLd, _) => None,
        };
        if let Some(flavor) = flavor {
            command.args(["-flavor", flavor]);
        }
        match self.target.platform {
            Platform::Gnu => {
                command.env("LD_LIBRARY_PATH", self.root.join("lib"));
            }
            Platform::Darwin => {
                command.env("DYLD_LIBRARY_PATH", self.root.join("lib"));
            }
            Platform::Msvc | Platform::GnuPe => {
                if let Some(root) = std::env::var_os("SystemRoot") {
                    command.env("SystemRoot", root);
                }
            }
            Platform::Musl => {}
        }
        if self.target.platform == Platform::GnuPe {
            command
                .env("TEMP", scratch.path())
                .env("TMP", scratch.path());
        }
        command.arg(selection).args(args.lines());
        if let Some(payload) = payload {
            command
                .args(["-sectcreate", "__DATA_CONST", "__thinpack"])
                .arg(payload);
        }
        if self.target.platform == Platform::Darwin {
            command.arg("-adhoc_codesign");
        }
        if self.target.platform == Platform::Msvc {
            let mut arg = std::ffi::OsString::from("/OUT:");
            arg.push(output);
            command.arg(arg);
        } else {
            command.arg("-o").arg(output);
        }
        let result = command
            .output()
            .map_err(|error| format!("{}: cannot run kit linker: {error}", linker.display()))?;
        if !result.status.success() {
            return Err(format!(
                "{}: link kit failed ({}): {}{}",
                self.root.display(),
                result.status,
                String::from_utf8_lossy(&result.stderr).trim(),
                String::from_utf8_lossy(&result.stdout).trim()
            )
            .into());
        }
        Ok(())
    }
    pub(crate) fn open(
        directory: Option<&Path>,
        backend: Option<Backend>,
        required: &[&'static Module],
    ) -> Result<Self, Box<dyn Error>> {
        Kit::load(directory, backend)
            .map_err(|error| {
                format!(
                    "{error}\nInstall the matching Thinpack distribution, or pass --link-kit <dir> or --template <thinpack-rt>."
                )
            })?
            .select(required)
    }

    #[cfg(unix)]
    pub(crate) const fn packs_macho(&self) -> bool {
        matches!(self.target.platform, Platform::Darwin)
    }

    pub(crate) fn resolve(&self, root: &Path) -> Result<ResolvedTemplate, Box<dyn Error>> {
        let cache = self.cache_dir(root);
        let runtime = cache.join(runtime_file_name());
        if runtime.is_file()
            && let Ok(info) = inspect(&runtime)
            && info == self.info
        {
            return Ok(ResolvedTemplate {
                path: runtime,
                info,
            });
        }

        fs::create_dir_all(&cache)?;
        let staging = tempfile::tempdir_in(cache.canonicalize()?)?;
        let output = staging.path().join(runtime_file_name());
        self.link(None, &output)?;
        let info = inspect(&output)?;
        if info != self.info {
            return Err(format!(
                "{}: linked runtime metadata does not match the selected {} closure ({})",
                self.root.display(),
                self.info.backend,
                self.info.capabilities.join(", ")
            )
            .into());
        }
        fs::rename(output, &runtime)?;
        Ok(ResolvedTemplate {
            path: runtime,
            info,
        })
    }

    #[cfg(unix)]
    pub(crate) fn link_macho(&self, payload: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
        self.link(Some(payload), output)?;
        if self.info.backend == Backend::QuickJs {
            self.remember_kit(&self.cache_dir(&thinpack_pack::cache_root()?))?;
        }
        Ok(())
    }

    #[cfg(unix)]
    fn remember_kit(&self, cache: &Path) -> std::io::Result<()> {
        // Remember the kit so warm-cache can link a standalone template on demand.
        let kit = cache.join("kit");
        if fs::read_link(&kit).is_ok_and(|path| path == self.root) {
            return Ok(());
        }
        let record = (|| {
            fs::create_dir_all(cache)?;
            let staging = tempfile::tempdir_in(cache)?;
            let link = staging.path().join("kit");
            std::os::unix::fs::symlink(&self.root, &link)?;
            fs::rename(link, kit)
        })();
        // An existing matching runtime already serves warm-cache, even in a read-only cache.
        if record.is_err()
            && inspect(&cache.join(runtime_file_name())).is_ok_and(|info| info == self.info)
        {
            return Ok(());
        }
        record
    }

    fn cache_dir(&self, root: &Path) -> PathBuf {
        cache_root(root)
            .join(&self.kit_id)
            .join(format!("{:016x}", self.info.capabilities_hash))
    }
}

fn runtime_file_name() -> String {
    format!("thinpack-rt{}", std::env::consts::EXE_SUFFIX)
}

fn cache_root(root: &Path) -> PathBuf {
    root.join("link-kits")
}

pub(crate) fn cached_runtimes(root: &Path, hash: Option<u64>) -> impl Iterator<Item = PathBuf> {
    cached_selections(root, hash)
        .map(|path| path.join(runtime_file_name()))
        .filter(|path| path.is_file())
}

#[cfg(unix)]
pub(crate) fn resolve_cached_selection(
    root: &Path,
    target: &thinpack_pack::Template,
    required: &[String],
) -> Result<Option<ResolvedTemplate>, Box<dyn Error>> {
    if target.backend != Backend::QuickJs
        || !Target::current().is_some_and(|host| host.platform == Platform::Darwin)
    {
        return Ok(None);
    }
    let Some(modules) = required
        .iter()
        .map(|name| thinpack_caps::module(name))
        .collect::<Option<Vec<_>>>()
    else {
        return Ok(None);
    };
    let mut link_error = None;
    for directory in cached_selections(root, Some(target.capabilities_hash)) {
        let path = directory.join("kit");
        if !path.is_symlink() {
            continue;
        }
        if let Ok(selection) =
            Kit::load(Some(&path), Some(target.backend)).and_then(|kit| kit.select(&modules))
            && selection.info.matches_target(target)
            && selection.cache_dir(root) == directory
        {
            match selection.resolve(root) {
                Ok(template) => return Ok(Some(template)),
                Err(error) => link_error = Some(error),
            }
        }
    }
    link_error.map_or(Ok(None), Err)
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

impl Manifest {
    fn validate(&self, target: Target, requested: Option<Backend>) -> Result<Backend, String> {
        if self.format != KIT_FORMAT {
            return Err(format!(
                "unsupported link kit format {} (expected {KIT_FORMAT})",
                self.format
            ));
        }
        if self.target != target.triple {
            return Err(format!(
                "unsupported link kit target {} (expected {})",
                self.target, target.triple
            ));
        }
        let supported_abi = match target.platform {
            Platform::Gnu => self
                .abi
                .strip_prefix("glibc-")
                .and_then(version_pair)
                .is_some(),
            Platform::Musl => self.abi == "musl-static",
            Platform::Darwin => self.abi == "darwin",
            Platform::Msvc => self.abi == "msvc",
            Platform::GnuPe => self.abi == "gnu-pe-ucrt",
        };
        if !supported_abi {
            return Err(format!(
                "unsupported link kit ABI {} for {}",
                self.abi, target.triple
            ));
        }
        if target.platform != Platform::Musl && matches!(self.linker, Linker::GnuLd) {
            return Err(format!("unsupported link kit linker for {}", target.triple));
        }
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if let Some(minimum) = self.abi.strip_prefix("glibc-") {
            let glibc = glibc_version();
            if version_pair(glibc) < version_pair(minimum) {
                return Err(format!(
                    "link kit requires glibc {minimum} or later (host has {glibc})"
                ));
            }
        }
        let backend = Backend::parse(&self.backend)
            .filter(|backend| target.supports(backend.name()))
            .ok_or_else(|| {
                format!(
                    "unsupported link kit backend {} for {}",
                    self.backend, target.triple
                )
            })?;
        if let Some(wanted) = requested
            && wanted != backend
        {
            return Err(format!(
                "link kit uses {backend}, but --backend {wanted} was requested"
            ));
        }
        if self.version != VERSION || self.template_api != thinpack_pack::TEMPLATE_API {
            return Err(format!(
                "link kit is Thinpack {} / template API {}; expected {VERSION} / {}",
                self.version,
                self.template_api,
                thinpack_pack::TEMPLATE_API
            ));
        }
        if self.id.len() != 64 || !self.id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid link kit ID (expected 64 hexadecimal digits)".to_owned());
        }
        Ok(backend)
    }

    fn check_modules(&self, required: &[&Module]) -> Result<(), Box<dyn Error>> {
        let missing: Vec<&str> = required
            .iter()
            .map(|module| module.name)
            .filter(|name| !self.modules.iter().any(|module| module == name))
            .collect();
        if !missing.is_empty() {
            return Err(format!("link kit is missing capabilities: {}", missing.join(", ")).into());
        }
        Ok(())
    }
}

fn version_pair(version: &str) -> Option<(u32, u32)> {
    let (major, minor) = version.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn glibc_version() -> &'static str {
    unsafe extern "C" {
        fn gnu_get_libc_version() -> *const std::ffi::c_char;
    }
    // SAFETY: glibc returns a NUL-terminated version string with static storage.
    unsafe { std::ffi::CStr::from_ptr(gnu_get_libc_version()) }
        .to_str()
        .expect("glibc version is ASCII")
}
