use std::fs;
use std::path::Path;
use std::process::Command;

use serde::Deserialize;
use thinpack_caps::Module;
use thinpack_pack::{Backend, MACHO_PAYLOAD_SECTION, MACHO_PAYLOAD_SEGMENT};

use crate::{Error, KIT_FORMAT, Platform, Target, VersionMismatch};

const NAPI_SYMBOLS_RAW: &str = include_str!("../../thinpack-napi/napi-symbols.txt");

/// Canonical Node-API symbols exported when the `napi` capability is selected.
pub fn napi_symbols() -> impl Iterator<Item = &'static str> {
    NAPI_SYMBOLS_RAW
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
}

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
    #[serde(default)]
    pub wamr: Option<String>,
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
    pub export_napi: bool,
}

impl Linker {
    /// Mach-O header padding (hex bytes: `0x400` = 1024 bytes) reserved on
    /// payload-less Darwin runtime templates so post-link injection can insert
    /// the `__THINPACK,__thinpack` load command without shifting `__TEXT`.
    pub const DARWIN_TEMPLATE_HEADERPAD: &str = "400";

    /// Prepare the host linker for a target kit.
    ///
    /// The target kit owns the relocatable `link.args` and target inputs; the host tool owns
    /// the executable LLD driver and its host runtime libraries. Keeping the two directories
    /// separate lets one host LLD link ELF, Mach-O, and COFF kits for other platforms.
    ///
    /// # Errors
    ///
    /// Returns an error if the kit's `link.args` or host linker cannot be used.
    pub fn command(self, request: &LinkRequest<'_>) -> Result<Command, Error> {
        let args = fs::read_to_string(request.target_kit.join("link.args")).map_err(|error| {
            Error::ReadLinkArgs {
                kit: request.target_kit.to_path_buf(),
                message: error.to_string(),
            }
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
            return Err(Error::MissingHostLinker { path: executable });
        }
        let mut command = Command::new(&executable);
        command.current_dir(request.target_kit).env_clear();
        if let Some(flavor) = flavor {
            command.args(["-flavor", flavor]);
        }
        #[cfg(unix)]
        {
            let host_lib = request.host_tool.join("lib");
            if host_lib.is_dir() {
                #[cfg(target_os = "macos")]
                command.env("DYLD_LIBRARY_PATH", host_lib);
                #[cfg(not(target_os = "macos"))]
                command.env("LD_LIBRARY_PATH", host_lib);
            }
        }
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", system_root);
        }
        command
            .env("TEMP", request.scratch)
            .env("TMP", request.scratch);
        command.arg(request.selection).args(args.lines());
        if request.export_napi {
            match request.target.platform {
                Platform::Gnu => {
                    for symbol in napi_symbols() {
                        command.arg(format!("--export-dynamic-symbol={symbol}"));
                    }
                }
                Platform::Musl => {
                    // Static musl executables have no dynamic symbol table and cannot
                    // dlopen native addons; musl kits also ship GNU ld 2.33.1 which
                    // does not support `--export-dynamic-symbol=`.
                }
                Platform::Darwin => {
                    for symbol in napi_symbols() {
                        command.args(["-exported_symbol", &format!("_{symbol}")]);
                    }
                }
                Platform::GnuPe => {
                    for symbol in napi_symbols() {
                        command.arg(format!("/export:{symbol}"));
                    }
                }
            }
        }
        if let Some(payload) = request.payload {
            command
                .args(["-sectcreate", MACHO_PAYLOAD_SEGMENT, MACHO_PAYLOAD_SECTION])
                .arg(payload);
        } else if request.target.platform == Platform::Darwin {
            command.args(["-headerpad", Self::DARWIN_TEMPLATE_HEADERPAD]);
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
    pub fn load(path: &Path) -> Result<Self, Error> {
        let bytes = fs::read(path).map_err(|error| Error::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
        serde_json::from_slice(&bytes).map_err(|error| Error::InvalidManifest {
            path: path.to_path_buf(),
            message: error.to_string(),
        })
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
    ) -> Result<Backend, Error> {
        if self.format != KIT_FORMAT {
            return Err(Error::UnsupportedFormat {
                found: self.format,
                expected: KIT_FORMAT,
            });
        }
        if self.target != target.triple {
            return Err(Error::UnsupportedTarget {
                found: self.target.clone(),
                expected: target.triple,
            });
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
            return Err(Error::UnsupportedAbi {
                abi: self.abi.clone(),
                target: target.triple,
            });
        }
        if target.platform != Platform::Musl && matches!(self.linker, Linker::GnuLd) {
            return Err(Error::UnsupportedLinker {
                target: target.triple,
            });
        }
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if Target::current() == Some(target)
            && let Some(minimum) = self.abi.strip_prefix("glibc-")
        {
            let glibc = glibc_version();
            if version_pair(glibc) < version_pair(minimum) {
                return Err(Error::UnsupportedGlibc {
                    required: minimum.to_owned(),
                    host: glibc,
                });
            }
        }
        let backend = Backend::parse(&self.backend)
            .filter(|backend| target.supports(*backend))
            .ok_or_else(|| Error::UnsupportedBackend {
                backend: self.backend.clone(),
                target: target.triple,
            })?;
        if let Some(wanted) = requested
            && wanted != backend
        {
            return Err(Error::BackendMismatch {
                kit: backend,
                requested: wanted,
            });
        }
        if self.version != cli_version || self.template_api != expected_template_api {
            return Err(Error::VersionMismatch(Box::new(VersionMismatch {
                found_version: self.version.clone(),
                found_template_api: self.template_api.clone(),
                expected_version: cli_version.to_owned(),
                expected_template_api: expected_template_api.to_owned(),
            })));
        }
        if self.id.len() != 64 || !self.id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(Error::InvalidKitId);
        }
        Ok(backend)
    }

    /// # Errors
    ///
    /// Returns an error listing the required modules absent from the kit.
    pub fn check_modules(&self, required: &[&Module]) -> Result<(), Error> {
        let missing: Vec<&'static str> = required
            .iter()
            .map(|module| module.name)
            .filter(|name| !self.modules.iter().any(|module| module == name))
            .collect();
        if !missing.is_empty() {
            return Err(Error::MissingCapabilities(missing));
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
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::{KitManifest, LinkRequest, Linker, version_pair};
    use crate::{Error, KIT_FORMAT, Target, VersionMismatch};

    static NEXT_TEMP_DIR: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let serial = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "thinpack-link-manifest-{}-{serial}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fake_host_tool(root: &std::path::Path) -> PathBuf {
        let host = root.join("host");
        let bin = host.join("bin");
        fs::create_dir_all(&bin).expect("create fake host bin");
        for name in ["lld", "ld"] {
            let tool = bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            fs::write(&tool, b"").expect("create fake host linker");
        }
        host
    }

    fn fake_kit(root: &std::path::Path, link_args: &str) -> PathBuf {
        let kit = root.join("kit");
        fs::create_dir_all(&kit).expect("create fake kit");
        fs::write(kit.join("link.args"), link_args).expect("write link.args");
        kit
    }

    fn command_args(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    fn sample_manifest() -> KitManifest {
        KitManifest {
            format: KIT_FORMAT,
            target: "x86_64-apple-darwin".to_owned(),
            abi: "darwin".to_owned(),
            backend: "quickjs".to_owned(),
            version: "0.8.10".to_owned(),
            template_api: "2".to_owned(),
            id: "a".repeat(64),
            modules: vec!["fs".to_owned()],
            linker: Linker::Lld,
            wamr: None,
        }
    }

    #[test]
    fn version_pair_parses_two_and_three_component_versions() {
        assert_eq!(version_pair("2.39"), Some((2, 39)));
        assert_eq!(version_pair("2.39.1"), Some((2, 39)));
        assert_eq!(version_pair("2.17.0"), Some((2, 17)));
        assert_eq!(version_pair("2"), None);
        assert_eq!(version_pair("2.foo"), None);
        assert_eq!(version_pair(""), None);
    }

    #[test]
    fn validate_and_check_modules_return_typed_errors_with_expected_messages() {
        let darwin = Target::parse("x86_64-apple-darwin").expect("darwin target");
        let mut manifest = sample_manifest();
        manifest.format = KIT_FORMAT + 1;
        let error = manifest
            .validate(darwin, None, "0.8.10", "2")
            .expect_err("format mismatch");
        assert_eq!(
            error,
            Error::UnsupportedFormat {
                found: KIT_FORMAT + 1,
                expected: KIT_FORMAT,
            }
        );
        assert_eq!(
            error.to_string(),
            format!(
                "unsupported link kit format {} (expected {KIT_FORMAT})",
                KIT_FORMAT + 1
            )
        );

        let mut manifest = sample_manifest();
        manifest.version = "0.8.9".to_owned();
        let error = manifest
            .validate(darwin, None, "0.8.10", "2")
            .expect_err("version mismatch");
        assert_eq!(
            error,
            Error::VersionMismatch(Box::new(VersionMismatch {
                found_version: "0.8.9".to_owned(),
                found_template_api: "2".to_owned(),
                expected_version: "0.8.10".to_owned(),
                expected_template_api: "2".to_owned(),
            }))
        );
        assert_eq!(
            error.to_string(),
            "link kit is Thinpack 0.8.9 / template API 2; expected 0.8.10 / 2"
        );

        let mut manifest = sample_manifest();
        manifest.id = "short".to_owned();
        let error = manifest
            .validate(darwin, None, "0.8.10", "2")
            .expect_err("invalid kit id");
        assert_eq!(error, Error::InvalidKitId);
        assert_eq!(
            error.to_string(),
            "invalid link kit ID (expected 64 hexadecimal digits)"
        );

        let manifest = sample_manifest();
        let required = [
            thinpack_caps::module("fs").expect("fs module"),
            thinpack_caps::module("path").expect("path module"),
        ];
        let error = manifest
            .check_modules(&required)
            .expect_err("missing capability");
        assert_eq!(error, Error::MissingCapabilities(vec!["path"]));
        assert_eq!(error.to_string(), "link kit is missing capabilities: path");
    }

    #[test]
    fn darwin_payloadless_template_reserves_headerpad_without_sectcreate() {
        let temp = TempDir::new();
        let host = fake_host_tool(&temp.0);
        let kit = fake_kit(&temp.0, "-dead_strip\n-S\n-x\n");
        let selection = temp.0.join("selection.o");
        let output = temp.0.join("thinpack-rt");

        for triple in ["aarch64-apple-darwin", "x86_64-apple-darwin"] {
            let target = Target::parse(triple).expect("darwin target");
            let command = Linker::Lld
                .command(&LinkRequest {
                    target_kit: &kit,
                    host_tool: &host,
                    target,
                    scratch: &temp.0,
                    selection: &selection,
                    payload: None,
                    output: &output,
                    export_napi: false,
                })
                .expect("build darwin template link command");
            let args = command_args(&command);
            assert_eq!(&args[..2], ["-flavor", "darwin"]);
            assert!(!args.iter().any(|arg| arg == "-sectcreate"), "{args:?}");
            assert!(
                !args.iter().any(|arg| arg == "-exported_symbol"),
                "{args:?}"
            );
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["-headerpad", Linker::DARWIN_TEMPLATE_HEADERPAD]),
                "{args:?}"
            );
            assert!(args.iter().any(|arg| arg == "-adhoc_codesign"), "{args:?}");
            assert!(
                args.windows(2)
                    .any(|pair| pair == ["-o", &output.to_string_lossy()]),
                "{args:?}"
            );
        }
    }

    #[test]
    fn darwin_legacy_payload_link_keeps_sectcreate_and_non_darwin_skips_headerpad() {
        let temp = TempDir::new();
        let host = fake_host_tool(&temp.0);
        let kit = fake_kit(&temp.0, "-dead_strip\n");
        let selection = temp.0.join("selection.o");
        let payload = temp.0.join("payload");
        let output = temp.0.join("app");

        let darwin = Target::parse("aarch64-apple-darwin").expect("darwin target");
        let legacy = Linker::Lld
            .command(&LinkRequest {
                target_kit: &kit,
                host_tool: &host,
                target: darwin,
                scratch: &temp.0,
                selection: &selection,
                payload: Some(&payload),
                output: &output,
                export_napi: false,
            })
            .expect("build legacy darwin command");
        let legacy_args = command_args(&legacy);
        assert!(
            legacy_args.windows(4).any(|slice| slice
                == [
                    "-sectcreate",
                    "__DATA_CONST",
                    "__thinpack",
                    &payload.to_string_lossy()
                ]),
            "{legacy_args:?}"
        );
        assert!(
            !legacy_args.iter().any(|arg| arg == "-headerpad"),
            "{legacy_args:?}"
        );
        assert!(
            legacy_args.iter().any(|arg| arg == "-adhoc_codesign"),
            "{legacy_args:?}"
        );

        let linux = Target::parse("x86_64-unknown-linux-gnu").expect("linux target");
        let elf = Linker::Lld
            .command(&LinkRequest {
                target_kit: &kit,
                host_tool: &host,
                target: linux,
                scratch: &temp.0,
                selection: &selection,
                payload: None,
                output: &output,
                export_napi: false,
            })
            .expect("build linux template command");
        let elf_args = command_args(&elf);
        assert_eq!(&elf_args[..2], ["-flavor", "gnu"]);
        assert!(
            !elf_args
                .iter()
                .any(|arg| arg.starts_with("--export-dynamic-symbol=")),
            "{elf_args:?}"
        );
        assert!(
            !elf_args.iter().any(|arg| arg == "-headerpad"),
            "{elf_args:?}"
        );
        assert!(
            !elf_args.iter().any(|arg| arg == "-adhoc_codesign"),
            "{elf_args:?}"
        );
        assert!(
            !elf_args.iter().any(|arg| arg == "-sectcreate"),
            "{elf_args:?}"
        );
    }

    #[test]
    fn export_napi_emits_platform_specific_flags_only_when_enabled() {
        let temp = TempDir::new();
        let host = fake_host_tool(&temp.0);
        let kit = fake_kit(&temp.0, "");
        let selection = temp.0.join("selection.o");
        let output = temp.0.join("thinpack-rt");
        let expected_count = super::napi_symbols().count();
        assert_eq!(expected_count, 157);

        for (triple, expect_flag) in [
            (
                "x86_64-unknown-linux-gnu",
                "--export-dynamic-symbol=napi_module_register",
            ),
            ("x86_64-pc-windows-gnullvm", "/export:napi_module_register"),
        ] {
            let target = Target::parse(triple).expect("target");
            let off = Linker::Lld
                .command(&LinkRequest {
                    target_kit: &kit,
                    host_tool: &host,
                    target,
                    scratch: &temp.0,
                    selection: &selection,
                    payload: None,
                    output: &output,
                    export_napi: false,
                })
                .expect("command without napi");
            let off_args = command_args(&off);
            assert!(
                !off_args.iter().any(|arg| arg.contains("napi_")),
                "{triple}: {off_args:?}"
            );

            let on = Linker::Lld
                .command(&LinkRequest {
                    target_kit: &kit,
                    host_tool: &host,
                    target,
                    scratch: &temp.0,
                    selection: &selection,
                    payload: None,
                    output: &output,
                    export_napi: true,
                })
                .expect("command with napi");
            let on_args = command_args(&on);
            assert!(
                on_args.iter().any(|arg| arg == expect_flag),
                "{triple}: missing {expect_flag}"
            );
            let exported = on_args
                .iter()
                .filter(|arg| arg.contains("napi_") || arg.contains("node_api_"))
                .count();
            assert_eq!(exported, expected_count, "{triple}");
        }

        let darwin = Target::parse("aarch64-apple-darwin").expect("darwin target");
        let darwin_on = Linker::Lld
            .command(&LinkRequest {
                target_kit: &kit,
                host_tool: &host,
                target: darwin,
                scratch: &temp.0,
                selection: &selection,
                payload: None,
                output: &output,
                export_napi: true,
            })
            .expect("darwin command with napi");
        let darwin_args = command_args(&darwin_on);
        assert!(
            darwin_args
                .windows(2)
                .any(|pair| pair == ["-exported_symbol", "_napi_module_register"]),
            "{darwin_args:?}"
        );
        let darwin_count = darwin_args
            .iter()
            .filter(|arg| arg.as_str() == "-exported_symbol")
            .count();
        assert_eq!(darwin_count, expected_count);
    }

    #[cfg(unix)]
    #[test]
    fn host_library_path_is_set_only_when_host_lib_dir_exists() {
        let temp = TempDir::new();
        let host = fake_host_tool(&temp.0);
        let kit = fake_kit(&temp.0, "");
        let selection = temp.0.join("selection.o");
        let output = temp.0.join("thinpack-rt");
        let target = Target::parse("x86_64-unknown-linux-gnu").expect("linux target");
        let lib_var = if cfg!(target_os = "macos") {
            "DYLD_LIBRARY_PATH"
        } else {
            "LD_LIBRARY_PATH"
        };

        let request = LinkRequest {
            target_kit: &kit,
            host_tool: &host,
            target,
            scratch: &temp.0,
            selection: &selection,
            payload: None,
            output: &output,
            export_napi: false,
        };
        let without_lib = Linker::Lld
            .command(&request)
            .expect("command without host/lib");
        assert!(
            !without_lib.get_envs().any(|(key, _)| key == lib_var),
            "unexpected {lib_var} when host/lib does not exist"
        );

        let host_lib = host.join("lib");
        fs::create_dir_all(&host_lib).expect("create host/lib");
        let with_lib = Linker::Lld
            .command(&request)
            .expect("command with host/lib");
        assert!(
            with_lib
                .get_envs()
                .any(|(key, value)| key == lib_var && value == Some(host_lib.as_os_str())),
            "missing {lib_var} when host/lib exists"
        );
    }

    #[test]
    fn musl_omits_napi_export_flags_even_when_enabled() {
        let temp = TempDir::new();
        let host = fake_host_tool(&temp.0);
        let kit = fake_kit(&temp.0, "");
        let selection = temp.0.join("selection.o");
        let output = temp.0.join("thinpack-rt");

        for triple in ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"] {
            let musl = Target::parse(triple).expect("musl target");
            for linker in [Linker::GnuLd, Linker::Lld] {
                let cmd = linker
                    .command(&LinkRequest {
                        target_kit: &kit,
                        host_tool: &host,
                        target: musl,
                        scratch: &temp.0,
                        selection: &selection,
                        payload: None,
                        output: &output,
                        export_napi: true,
                    })
                    .expect("musl command with napi");
                let args = command_args(&cmd);
                assert!(
                    !args.iter().any(|arg| {
                        arg.starts_with("--export-dynamic-symbol=")
                            || arg.contains("napi_")
                            || arg.contains("node_api_")
                    }),
                    "{triple} ({linker:?}) must not emit N-API export flags: {args:?}"
                );
            }
        }
    }
}
