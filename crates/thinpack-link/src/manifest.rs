use std::fs;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;
use thinpack_caps::Module;
use thinpack_pack::{Backend, MACHO_PAYLOAD_SECTION, MACHO_PAYLOAD_SEGMENT};

use crate::{KIT_FORMAT, Platform, Target};

#[derive(Debug, Deserialize)]
pub struct KitManifest {
    format: u32,
    target: String,
    abi: String,
    backend: String,
    pub version: String,
    template_api: String,
    pub id: String,
    modules: Vec<String>,
    pub linker: Linker,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Linker {
    Lld,
    GnuLd,
}

#[derive(Debug)]
pub struct LinkRequest<'a> {
    pub target_kit: &'a Path,
    pub host_tool: &'a Path,
    pub target: Target,
    pub scratch: &'a Path,
    pub selection: &'a Path,
    pub payload: Option<&'a Path>,
    pub output: &'a Path,
}

impl Linker {
    /// Prepare the host linker for a target kit.
    ///
    /// The target kit owns the relocatable `link.args` and target inputs; the host tool owns
    /// the executable LLD driver and its host runtime libraries. Keeping the two directories
    /// separate lets one host LLD link ELF, Mach-O, and COFF kits for other platforms.
    ///
    /// # Errors
    ///
    /// Returns an error if the kit's `link.args` or host linker cannot be used.
    pub fn command(self, request: &LinkRequest<'_>) -> Result<Command, String> {
        let args = fs::read_to_string(request.target_kit.join("link.args")).map_err(|error| {
            format!(
                "{}: cannot read link.args: {error}",
                request.target_kit.display()
            )
        })?;
        let lld = || {
            request
                .host_tool
                .join("bin")
                .join(format!("lld{}", std::env::consts::EXE_SUFFIX))
        };
        let (executable, flavor) = match self {
            Self::Lld => {
                let flavor = match request.target.platform {
                    Platform::Darwin => "darwin",
                    Platform::Gnu | Platform::Musl | Platform::GnuPe => "gnu",
                };
                (lld(), Some(flavor))
            }
            Self::GnuLd => {
                let ld = request
                    .host_tool
                    .join("bin")
                    .join(format!("ld{}", std::env::consts::EXE_SUFFIX));
                if Target::current() == Some(request.target) {
                    (ld, None)
                } else {
                    // A musl kit's GNU-ld-compatible link arguments also link with host LLD
                    // when the distribution is running on a non-musl host.
                    (lld(), Some("gnu"))
                }
            }
        };
        if !executable.is_file() {
            return Err(format!(
                "{}: missing host linker (install a complete Thinpack distribution)",
                executable.display()
            ));
        }
        let mut command = Command::new(&executable);
        command.current_dir(request.target_kit).env_clear();
        if let Some(flavor) = flavor {
            command.args(["-flavor", flavor]);
        }
        #[cfg(target_os = "macos")]
        command.env("DYLD_LIBRARY_PATH", request.host_tool.join("lib"));
        #[cfg(all(unix, not(target_os = "macos")))]
        command.env("LD_LIBRARY_PATH", request.host_tool.join("lib"));
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", system_root);
        }
        command
            .env("TEMP", request.scratch)
            .env("TMP", request.scratch);
        command.arg(request.selection).args(args.lines());
        if let Some(payload) = request.payload {
            command
                .args(["-sectcreate", MACHO_PAYLOAD_SEGMENT, MACHO_PAYLOAD_SECTION])
                .arg(payload);
        }
        if request.target.platform == Platform::Darwin {
            command.arg("-adhoc_codesign");
        }
        command.arg("-o").arg(request.output);
        Ok(command)
    }
}

impl KitManifest {
    /// Read a kit manifest from its JSON file.
    ///
    /// # Errors
    ///
    /// Returns an error if the file cannot be read or the JSON is invalid.
    pub fn load(path: &Path) -> Result<Self, String> {
        let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| format!("{}: invalid link kit manifest: {error}", path.display()))
    }

    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// Check the kit's compatibility and return its backend.
    ///
    /// # Errors
    ///
    /// Returns an error for unsupported kit metadata or a mismatch with the requested runtime.
    pub fn validate(
        &self,
        target: Target,
        requested: Option<Backend>,
        cli_version: &str,
        expected_template_api: &str,
    ) -> Result<Backend, String> {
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
        if Target::current() == Some(target)
            && let Some(minimum) = self.abi.strip_prefix("glibc-")
        {
            let glibc = glibc_version();
            if version_pair(glibc) < version_pair(minimum) {
                return Err(format!(
                    "link kit requires glibc {minimum} or later (host has {glibc})"
                ));
            }
        }
        let backend = Backend::parse(&self.backend)
            .filter(|backend| target.supports(*backend))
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
        if self.version != cli_version || self.template_api != expected_template_api {
            return Err(format!(
                "link kit is Thinpack {} / template API {}; expected {cli_version} / {expected_template_api}",
                self.version, self.template_api
            ));
        }
        if self.id.len() != 64 || !self.id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("invalid link kit ID (expected 64 hexadecimal digits)".to_owned());
        }
        Ok(backend)
    }

    /// # Errors
    ///
    /// Returns an error listing the required modules absent from the kit.
    pub fn check_modules(&self, required: &[&Module]) -> Result<(), String> {
        let missing: Vec<&str> = required
            .iter()
            .map(|module| module.name)
            .filter(|name| !self.modules.iter().any(|module| module == name))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "link kit is missing capabilities: {}",
                missing.join(", ")
            ));
        }
        Ok(())
    }
}

fn version_pair(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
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

#[cfg(test)]
mod tests {
    use super::version_pair;

    #[test]
    fn version_pair_parses_two_and_three_component_versions() {
        assert_eq!(version_pair("2.39"), Some((2, 39)));
        assert_eq!(version_pair("2.39.1"), Some((2, 39)));
        assert_eq!(version_pair("2.17.0"), Some((2, 17)));
        assert_eq!(version_pair("2"), None);
        assert_eq!(version_pair("2.foo"), None);
        assert_eq!(version_pair(""), None);
    }
}
