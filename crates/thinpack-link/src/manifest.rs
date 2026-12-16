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

impl Linker {
    /// Prepare the kit's native linker with its target-specific flags and environment.
    ///
    /// # Errors
    ///
    /// Returns an error if the kit's `link.args` cannot be read.
    pub fn command(
        self,
        root: &Path,
        target: Target,
        scratch: &Path,
        selection: &Path,
        payload: Option<&Path>,
        output: &Path,
    ) -> Result<Command, String> {
        let args = fs::read_to_string(root.join("link.args"))
            .map_err(|error| format!("{}: cannot read link.args: {error}", root.display()))?;
        let linker = match self {
            Self::Lld if target.platform == Platform::GnuPe => root.join("bin/ld.lld.exe"),
            Self::Lld => root.join("bin/rust-lld"),
            Self::GnuLd => root.join("bin/ld"),
        };
        let mut command = Command::new(&linker);
        command.current_dir(root).env_clear();
        let flavor = match (self, target.platform) {
            (Self::Lld, Platform::Gnu | Platform::Musl) => Some("gnu"),
            (Self::Lld, Platform::Darwin) => Some("darwin"),
            (Self::Lld, Platform::GnuPe) | (Self::GnuLd, _) => None,
        };
        if let Some(flavor) = flavor {
            command.args(["-flavor", flavor]);
        }
        match target.platform {
            Platform::Gnu => {
                command.env("LD_LIBRARY_PATH", root.join("lib"));
            }
            Platform::Darwin => {
                command.env("DYLD_LIBRARY_PATH", root.join("lib"));
            }
            Platform::GnuPe => {
                if let Some(system_root) = std::env::var_os("SystemRoot") {
                    command.env("SystemRoot", system_root);
                }
                command.env("TEMP", scratch).env("TMP", scratch);
            }
            Platform::Musl => {}
        }
        command.arg(selection).args(args.lines());
        if let Some(payload) = payload {
            command
                .args(["-sectcreate", MACHO_PAYLOAD_SEGMENT, MACHO_PAYLOAD_SECTION])
                .arg(payload);
        }
        if target.platform == Platform::Darwin {
            command.arg("-adhoc_codesign");
        }
        command.arg("-o").arg(output);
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
        if let Some(minimum) = self.abi.strip_prefix("glibc-") {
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
