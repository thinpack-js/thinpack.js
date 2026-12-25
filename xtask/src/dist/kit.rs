//! Unified link-kit build orchestrator for Linux GNU, Linux musl, macOS Darwin, and Windows GNU PE.
//!
//! All four platforms follow one pipeline:
//! 1. Host preflight checks (`preflight`).
//! 2. Resolve toolchain/sysroot inputs and construct a deterministic [`KitBuildPlan`].
//! 3. Run `rustup run <toolchain> cargo rustc ... -p thinpack-rt -- -C linker=<xtask> ...` with
//!    `THINPACK_KIT_CAPTURE` pointing to the platform's Python capture driver.
//! 4. On Windows GNU PE, run the post-capture packaging step (`probe-windows-gnullvm.py package`).
//! 5. Verify `kit/SHA256SUMS` and `kit/kit.json` ID in Rust, then move `kit/` -> `link-kit/` and
//!    `host/` -> `host/` into the release staging directory.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, anyhow, bail};
use object::Architecture;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use thinpack_link::{Platform, Target};
use thinpack_pack::Backend;

use crate::build::{self, profile};
use crate::kit::{ENV_CAPTURE, ENV_PYTHON};

use super::{HOST_DIR, KIT_DIR};

const EXPECTED_GNU_GLIBC: &str = "glibc 2.36";
const EXPECTED_GNU_LLVM_VERSION: &str = "LLVM version: 23.1.1";

/// Size-oriented Rust flags for link-kit runtime builds:
/// - `-C force-unwind-tables=no` omits CFI tables under `panic = "abort"`.
/// - `-inline-threshold=12` / `-inlinehint-threshold=12` clamp non-`minsize` functions from
///   precompiled `std`/`core`/`alloc` during fat LTO without affecting `rquickjs-sys` C code.
const KIT_RUSTFLAGS: &str = "-C force-unwind-tables=no -C llvm-args=-inline-threshold=12 -C llvm-args=-inlinehint-threshold=12";

/// Workspace `Cargo.toml` compiles OXC and `aho-corasick` at `opt-level = 3` for `thinpack-cli`
/// pack throughput; override those back to `opt-level = "z"` for the `thinpack-rt` link-kit build
/// so the optional `ts_strip` runtime capability does not bloat packed apps.
const RUNTIME_SIZE_OVERRIDES: &[&str] = &[
    "profile.release.package.oxc_parser.opt-level=\"z\"",
    "profile.release.package.oxc_semantic.opt-level=\"z\"",
    "profile.release.package.oxc_allocator.opt-level=\"z\"",
    "profile.release.package.oxc_ast.opt-level=\"z\"",
    "profile.release.package.oxc_ast_visit.opt-level=\"z\"",
    "profile.release.package.oxc_span.opt-level=\"z\"",
    "profile.release.package.oxc_str.opt-level=\"z\"",
    "profile.release.package.aho-corasick.opt-level=\"z\"",
];

/// `-g0` overrides `ring`'s `-g3` so debug info does not bloat native objects or force CFI
/// emission.
const LINUX_CFLAGS: &str =
    "-Os -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables -fmerge-all-constants -fno-ident";
const LINUX_CXXFLAGS: &str = "-Os -g0 -fno-asynchronous-unwind-tables -fno-unwind-tables -fno-exceptions -fmerge-all-constants -fno-ident";
const DARWIN_CFLAGS: &str = "-g0 -fno-asynchronous-unwind-tables -fno-unwind-tables";
const DARWIN_CXXFLAGS: &str =
    "-g0 -fno-asynchronous-unwind-tables -fno-unwind-tables -fno-exceptions";

const WINDOWS_SEED_OUTPUT: &str = "thinpack-rt.exe";

/// Result returned after building and staging one platform's link kit.
pub(super) struct BuiltKit {
    /// Unstripped all-module Windows seed size, used by `verify-release.py --windows-seed-size`.
    pub(super) windows_seed_size: Option<u64>,
}

/// Host-discovered inputs needed to construct a platform's [`KitBuildPlan`].
#[derive(Debug, Clone)]
pub(super) struct HostContext {
    pub(super) repo_root: PathBuf,
    pub(super) target_root: PathBuf,
    pub(super) xtask: PathBuf,
    pub(super) scratch: PathBuf,
    pub(super) toolchain_channel: String,
    pub(super) python: String,
    pub(super) existing_cflags: Option<String>,
    pub(super) existing_cxxflags: Option<String>,
    /// Rust sysroot (`rustc --print sysroot`), used on Linux and Darwin.
    pub(super) sysroot: Option<PathBuf>,
    /// macOS SDK path (`xcrun --sdk macosx --show-sdk-path`), used on Darwin.
    pub(super) sdkroot: Option<PathBuf>,
    /// Rust target-libdir (`rustc --print target-libdir`), used on Windows GNU PE.
    pub(super) target_libdir: Option<PathBuf>,
    /// LLVM-MinGW static `libwinpthread.a`, used on Windows GNU PE.
    pub(super) winpthreads: Option<PathBuf>,
}

/// Post-capture packaging invocation for Windows GNU PE.
///
/// On Windows, `cargo rustc -C save-temps` records Clang's link command and opened inputs during
/// capture; `probe-windows-gnullvm.py package` then relocates those inputs, links and checks the
/// detached seed, builds WAMR, writes upstream notices, and generates `kit.json` + `SHA256SUMS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WindowsPackagePlan {
    pub(super) python: String,
    pub(super) script: PathBuf,
    pub(super) record: PathBuf,
    pub(super) scratch: PathBuf,
    pub(super) selection: PathBuf,
    pub(super) xtask: PathBuf,
    pub(super) channel: String,
    pub(super) env: BTreeMap<String, String>,
}

impl WindowsPackagePlan {
    fn command(&self, repo_root: &Path) -> Command {
        let mut command = Command::new(&self.python);
        command
            .current_dir(repo_root)
            .args(["-B", "-u"])
            .arg(&self.script)
            .arg("package")
            .arg(&self.record)
            .arg(&self.scratch)
            .arg(&self.selection)
            .arg(&self.xtask)
            .arg(&self.channel)
            .env_remove(ENV_CAPTURE)
            .envs(&self.env);
        command
    }
}

/// Complete specification of the `cargo rustc` link-kit build for one `(Target, Backend)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct KitBuildPlan {
    /// Rustup toolchain argument passed to `rustup run <toolchain>`.
    pub(super) rustup_toolchain: String,
    /// `CARGO_TARGET_DIR` override (`None` inherits the outer `CARGO_TARGET_DIR`).
    pub(super) cargo_target_dir: Option<PathBuf>,
    /// Extra arguments to `cargo rustc` before `--no-default-features`.
    pub(super) cargo_extra_args: Vec<String>,
    /// Arguments passed to `rustc` after `--`.
    pub(super) rustc_args: Vec<String>,
    /// Environment variables set on the `cargo rustc` subprocess.
    pub(super) env: BTreeMap<String, String>,
    /// Capture driver script path (`scripts/link-kit/{link,native,probe-windows-gnullvm}.py`).
    pub(super) capture_driver: PathBuf,
    /// Optional post-capture packaging plan (Windows GNU PE only).
    pub(super) windows_package: Option<WindowsPackagePlan>,
}

impl KitBuildPlan {
    pub(super) fn for_target(target: Target, backend: Backend, host: &HostContext) -> Result<Self> {
        let scripts = host.repo_root.join("scripts/link-kit");
        let capture_driver = match target.platform {
            Platform::Gnu | Platform::Musl => scripts.join("link.py"),
            Platform::Darwin => scripts.join("native.py"),
            Platform::GnuPe => scripts.join("probe-windows-gnullvm.py"),
        };

        let mut env = BTreeMap::new();
        env.insert("THINPACK_KIT_TARGET".to_owned(), target.triple.to_owned());
        env.insert("THINPACK_KIT_BACKEND".to_owned(), backend.name().to_owned());
        env.insert("THINPACK_KIT_XTASK".to_owned(), path_string(&host.xtask));
        env.insert("THINPACK_KIT_STAGE".to_owned(), path_string(&host.scratch));
        env.insert(ENV_CAPTURE.to_owned(), path_string(&capture_driver));
        env.insert(ENV_PYTHON.to_owned(), host.python.clone());

        match target.platform {
            Platform::Gnu => Self::gnu(target, host, capture_driver, env),
            Platform::Musl => Self::musl(target, host, capture_driver, env),
            Platform::Darwin => Self::darwin(target, host, capture_driver, env),
            Platform::GnuPe => Self::windows(target, backend, host, capture_driver, env),
        }
    }

    fn gnu(
        target: Target,
        host: &HostContext,
        capture_driver: PathBuf,
        mut env: BTreeMap<String, String>,
    ) -> Result<Self> {
        let sysroot = host
            .sysroot
            .as_ref()
            .ok_or_else(|| anyhow!("missing Rust sysroot for {}", target.triple))?;
        env.insert("THINPACK_KIT_SYSROOT".to_owned(), path_string(sysroot));
        env.insert("RUSTFLAGS".to_owned(), KIT_RUSTFLAGS.to_owned());

        let mut cflags = LINUX_CFLAGS.to_owned();
        let mut target_dir = host.target_root.join(KIT_DIR);
        match target.architecture {
            Architecture::X86_64 => {
                // CFLAGS already supplies -Os. Suppress the Cargo config default.
                env.insert("CFLAGS_x86_64_unknown_linux_gnu".to_owned(), String::new());
            }
            Architecture::Aarch64 => {
                // Inline C atomics so libffi does not require static libgcc in the kit.
                cflags.push_str(" -mno-outline-atomics");
                // libffi-sys does not tell Cargo to rebuild when CFLAGS changes.
                target_dir.push("inline-atomics");
            }
            other => bail!("unsupported GNU architecture {other:?}"),
        }
        env.insert("CFLAGS".to_owned(), cflags);
        env.insert("CXXFLAGS".to_owned(), LINUX_CXXFLAGS.to_owned());

        Ok(Self {
            rustup_toolchain: host.toolchain_channel.clone(),
            cargo_target_dir: Some(target_dir),
            cargo_extra_args: Vec::new(),
            rustc_args: unix_linker_args("ld.lld", host),
            env,
            capture_driver,
            windows_package: None,
        })
    }

    fn musl(
        target: Target,
        host: &HostContext,
        capture_driver: PathBuf,
        mut env: BTreeMap<String, String>,
    ) -> Result<Self> {
        let sysroot = host
            .sysroot
            .as_ref()
            .ok_or_else(|| anyhow!("missing Rust sysroot for {}", target.triple))?;
        env.insert("THINPACK_KIT_SYSROOT".to_owned(), path_string(sysroot));
        env.insert("RUSTFLAGS".to_owned(), KIT_RUSTFLAGS.to_owned());
        env.insert("CFLAGS".to_owned(), LINUX_CFLAGS.to_owned());
        env.insert("CXXFLAGS".to_owned(), LINUX_CXXFLAGS.to_owned());

        let mut rustc_args = unix_linker_args("ld.lld", host);
        rustc_args.extend(["-C".to_owned(), "link-arg=-lgcc".to_owned()]);

        Ok(Self {
            rustup_toolchain: host.toolchain_channel.clone(),
            cargo_target_dir: Some(host.target_root.join(KIT_DIR)),
            cargo_extra_args: Vec::new(),
            rustc_args,
            env,
            capture_driver,
            windows_package: None,
        })
    }

    fn darwin(
        target: Target,
        host: &HostContext,
        capture_driver: PathBuf,
        mut env: BTreeMap<String, String>,
    ) -> Result<Self> {
        let sysroot = host
            .sysroot
            .as_ref()
            .ok_or_else(|| anyhow!("missing Rust sysroot for {}", target.triple))?;
        let sdkroot = host
            .sdkroot
            .as_ref()
            .ok_or_else(|| anyhow!("missing macOS SDKROOT for {}", target.triple))?;
        env.insert("THINPACK_KIT_SYSROOT".to_owned(), path_string(sysroot));
        env.insert("SDKROOT".to_owned(), path_string(sdkroot));
        env.insert("RUSTFLAGS".to_owned(), KIT_RUSTFLAGS.to_owned());
        env.insert(
            "CFLAGS".to_owned(),
            profile::append(host.existing_cflags.clone(), DARWIN_CFLAGS),
        );
        env.insert(
            "CXXFLAGS".to_owned(),
            profile::append(host.existing_cxxflags.clone(), DARWIN_CXXFLAGS),
        );

        Ok(Self {
            rustup_toolchain: host.toolchain_channel.clone(),
            cargo_target_dir: Some(host.target_root.join(KIT_DIR)),
            cargo_extra_args: Vec::new(),
            rustc_args: unix_linker_args("ld64.lld", host),
            env,
            capture_driver,
            windows_package: None,
        })
    }

    fn windows(
        target: Target,
        backend: Backend,
        host: &HostContext,
        capture_driver: PathBuf,
        mut env: BTreeMap<String, String>,
    ) -> Result<Self> {
        let target_libdir = host
            .target_libdir
            .as_ref()
            .ok_or_else(|| anyhow!("missing Rust target-libdir for {}", target.triple))?;
        let winpthreads = host
            .winpthreads
            .as_ref()
            .ok_or_else(|| anyhow!("missing libwinpthread.a for {}", target.triple))?;
        let selection = host.scratch.join("seed.o");
        let record = host.scratch.join("record");

        env.insert("RUST_TARGET".to_owned(), target.triple.to_owned());
        env.insert(
            "THINPACK_PROBE_RUST_LIB".to_owned(),
            path_string(target_libdir),
        );
        env.insert("THINPACK_PROBE_RECORD".to_owned(), path_string(&record));

        let mut package_env = BTreeMap::new();
        package_env.insert("RUST_TARGET".to_owned(), target.triple.to_owned());
        package_env.insert(
            "THINPACK_PROBE_RUST_LIB".to_owned(),
            path_string(target_libdir),
        );
        package_env.insert("THINPACK_KIT_TARGET".to_owned(), target.triple.to_owned());
        package_env.insert("THINPACK_KIT_BACKEND".to_owned(), backend.name().to_owned());

        let windows_package = Some(WindowsPackagePlan {
            python: host.python.clone(),
            script: capture_driver.clone(),
            record,
            scratch: host.scratch.clone(),
            selection: selection.clone(),
            xtask: host.xtask.clone(),
            channel: host.toolchain_channel.clone(),
            env: package_env,
        });

        Ok(Self {
            rustup_toolchain: format!("{}-{}", host.toolchain_channel, target.triple),
            cargo_target_dir: None,
            cargo_extra_args: vec!["--bin".to_owned(), "thinpack-rt".to_owned()],
            rustc_args: vec![
                "-C".to_owned(),
                format!("link-arg={}", posix_path(winpthreads)),
                "-C".to_owned(),
                format!("link-arg={}", posix_path(&selection)),
                "-C".to_owned(),
                format!("linker={}", posix_path(&host.xtask)),
                "-C".to_owned(),
                "save-temps".to_owned(),
            ],
            env,
            capture_driver,
            windows_package,
        })
    }

    fn cargo_command(&self, target: Target, backend: Backend, repo_root: &Path) -> Command {
        let mut command = Command::new("rustup");
        command
            .current_dir(repo_root)
            .args([
                "run",
                &self.rustup_toolchain,
                "cargo",
                "rustc",
                "--locked",
                "-j4",
                "--release",
                "--target",
                target.triple,
                "-p",
                "thinpack-rt",
            ])
            .args(&self.cargo_extra_args);
        for config in RUNTIME_SIZE_OVERRIDES {
            command.args(["--config", config]);
        }
        command
            .args([
                "--no-default-features",
                "--features",
                &format!("link-kit,backend-{}", backend.name()),
                "--",
            ])
            .args(&self.rustc_args);
        if let Some(target_dir) = &self.cargo_target_dir {
            command.env("CARGO_TARGET_DIR", target_dir);
        }
        command.envs(&self.env);
        command
    }
}

/// Fail fast before compiling `thinpack-cli` when the host cannot build `target`'s release kit.
pub(super) fn preflight(target: Target) -> Result<()> {
    let channel = read_toolchain_channel(&crate::repo_root())?;
    match target.platform {
        Platform::Gnu => verify_gnu_host(&channel, target.triple),
        Platform::Musl => {
            if env::var_os("CC").is_none_or(|cc| cc.is_empty()) {
                bail!("set CC to the matching musl C compiler");
            }
            Ok(())
        }
        Platform::Darwin => {
            if !cfg!(target_os = "macos") {
                bail!("the Darwin release requires a native macOS build host");
            }
            Ok(())
        }
        Platform::GnuPe => {
            if !cfg!(all(target_os = "windows", target_abi = "llvm")) {
                bail!("build the Windows x64 release with scripts/link-kit/dist-windows.ps1");
            }
            Ok(())
        }
    }
}

/// Build, verify checksums, and stage `link-kit/` and `host/` inside `stage`.
pub(super) fn build(
    target: Target,
    backend: Backend,
    stage: &Path,
    xtask: &Path,
) -> Result<BuiltKit> {
    let repo_root = crate::repo_root();
    let channel = read_toolchain_channel(&repo_root)?;
    let target_root = std::path::absolute(build::target_root())?;
    let xtask = std::path::absolute(xtask)?;
    let scratch_parent = stage
        .parent()
        .ok_or_else(|| anyhow!("staging directory {} has no parent", stage.display()))?;
    let scratch = ScratchDir::create_in(scratch_parent)?;

    let (sysroot, sdkroot, target_libdir, winpthreads) = match target.platform {
        Platform::Gnu | Platform::Musl => (Some(rust_sysroot(&channel)?), None, None, None),
        Platform::Darwin => (
            Some(rust_sysroot(&channel)?),
            Some(macos_sdkroot()?),
            None,
            None,
        ),
        Platform::GnuPe => {
            let toolchain = format!("{channel}-{}", target.triple);
            let libdir = rust_target_libdir(&toolchain, target.triple, &repo_root)?;
            let winpthreads = resolve_windows_winpthreads()?;
            (None, None, Some(libdir), Some(winpthreads))
        }
    };

    let host = HostContext {
        repo_root: repo_root.clone(),
        target_root,
        xtask,
        scratch: scratch.path().to_path_buf(),
        toolchain_channel: channel,
        python: crate::kit::python_executable(),
        existing_cflags: env::var("CFLAGS").ok(),
        existing_cxxflags: env::var("CXXFLAGS").ok(),
        sysroot,
        sdkroot,
        target_libdir,
        winpthreads,
    };
    let plan = KitBuildPlan::for_target(target, backend, &host)?;

    if let Some(package) = &plan.windows_package {
        crate::write_selection(target.triple, &package.selection, &[])?;
        fs::create_dir_all(&package.record)
            .with_context(|| package.record.display().to_string())?;
    }

    let mut cargo = plan.cargo_command(target, backend, &repo_root);
    build::run_status(&mut cargo, "building the release link kit")?;

    if let Some(package) = &plan.windows_package {
        let mut command = package.command(&repo_root);
        build::run_status(&mut command, "packaging the Windows release link kit")?;
    }

    let staged_kit = scratch.path().join("kit");
    let staged_host = scratch.path().join("host");
    verify_kit_checksums(&staged_kit)?;

    let windows_seed_size = if target.platform == Platform::GnuPe {
        let seed = scratch.path().join(WINDOWS_SEED_OUTPUT);
        let size = fs::metadata(&seed)
            .with_context(|| seed.display().to_string())?
            .len();
        Some(size)
    } else {
        None
    };

    fs::rename(&staged_kit, stage.join(KIT_DIR))
        .with_context(|| format!("move {} into {}", staged_kit.display(), stage.display()))?;
    fs::rename(&staged_host, stage.join(HOST_DIR))
        .with_context(|| format!("move {} into {}", staged_host.display(), stage.display()))?;

    Ok(BuiltKit { windows_seed_size })
}

#[derive(Deserialize)]
struct RustToolchain {
    toolchain: ToolchainSection,
}

#[derive(Deserialize)]
struct ToolchainSection {
    channel: String,
}

pub(super) fn read_toolchain_channel(repo_root: &Path) -> Result<String> {
    let path = repo_root.join("rust-toolchain.toml");
    let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
    let parsed: RustToolchain =
        toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    let channel = parsed.toolchain.channel.trim();
    if channel.is_empty() {
        bail!("{} must set toolchain.channel", path.display());
    }
    Ok(channel.to_owned())
}

fn verify_gnu_host(toolchain: &str, target: &str) -> Result<()> {
    let glibc_ok = Command::new("getconf")
        .arg("GNU_LIBC_VERSION")
        .output()
        .is_ok_and(|output| {
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).trim() == EXPECTED_GNU_GLIBC
        });
    let rustc_ok = Command::new("rustup")
        .args(["run", toolchain, "rustc", "-vV"])
        .output()
        .is_ok_and(|output| {
            if !output.status.success() {
                return false;
            }
            let text = String::from_utf8_lossy(&output.stdout);
            let host_line = format!("host: {target}");
            text.lines().any(|line| line.trim() == host_line)
                && text
                    .lines()
                    .any(|line| line.trim() == EXPECTED_GNU_LLVM_VERSION)
        });
    if !glibc_ok || !rustc_ok {
        bail!(
            "Build the GNU distribution with scripts/link-kit/dist.sh on the native architecture"
        );
    }
    Ok(())
}

fn rust_sysroot(toolchain: &str) -> Result<PathBuf> {
    let output = build::run_output(
        Command::new("rustup").args(["run", toolchain, "rustc", "--print", "sysroot"]),
        "rustup run rustc --print sysroot",
    )?;
    Ok(PathBuf::from(output.trim()))
}

fn rust_target_libdir(toolchain: &str, target: &str, repo_root: &Path) -> Result<PathBuf> {
    let output = build::run_output(
        Command::new("rustup").current_dir(repo_root).args([
            "run",
            toolchain,
            "rustc",
            "--print",
            "target-libdir",
            "--target",
            target,
        ]),
        "rustup run rustc --print target-libdir",
    )?;
    Ok(PathBuf::from(output.trim()))
}

fn macos_sdkroot() -> Result<PathBuf> {
    let output = build::run_output(
        Command::new("/usr/bin/xcrun").args(["--sdk", "macosx", "--show-sdk-path"]),
        "/usr/bin/xcrun --sdk macosx --show-sdk-path",
    )?;
    Ok(PathBuf::from(output.trim()))
}

fn resolve_windows_winpthreads() -> Result<PathBuf> {
    let cc = env::var("CC").context("CC must point to the LLVM-MinGW clang compiler")?;
    let llvm_bin = PathBuf::from(
        env::var("LLVM_MINGW_BIN").context("LLVM_MINGW_BIN must point to LLVM-MinGW bin")?,
    );
    let llvm_bin_resolved = fs::canonicalize(&llvm_bin)
        .with_context(|| format!("resolve LLVM_MINGW_BIN {}", llvm_bin.display()))?;
    let llvm_root = llvm_bin_resolved
        .parent()
        .ok_or_else(|| anyhow!("LLVM_MINGW_BIN has no parent directory"))?;

    let raw = build::run_output(
        Command::new(&cc).arg("--print-file-name=libwinpthread.a"),
        "clang --print-file-name=libwinpthread.a",
    )?;
    let winpthreads = PathBuf::from(raw.trim());
    if !winpthreads.is_absolute() {
        bail!(
            "expected the pinned LLVM-MinGW winpthreads archive, got {}",
            winpthreads.display()
        );
    }
    let resolved = fs::canonicalize(&winpthreads)
        .with_context(|| format!("resolve {}", winpthreads.display()))?;
    if !resolved.starts_with(llvm_root) {
        bail!(
            "expected the pinned LLVM-MinGW winpthreads archive, got {}",
            winpthreads.display()
        );
    }
    let symbols = build::run_output(
        Command::new(llvm_bin_resolved.join("llvm-nm.exe"))
            .arg("--defined-only")
            .arg(&winpthreads),
        "llvm-nm.exe --defined-only",
    )?;
    if !has_defined_symbol(&symbols, "clock_gettime64") {
        bail!("{} does not define clock_gettime64", winpthreads.display());
    }
    Ok(winpthreads)
}

pub(super) fn has_defined_symbol(nm_output: &str, symbol: &str) -> bool {
    nm_output.lines().any(|line| {
        let mut parts = line.split_whitespace().rev();
        parts.next() == Some(symbol) && parts.next() == Some("T")
    })
}

#[derive(Deserialize)]
struct KitManifestId {
    id: String,
}

/// Verify every entry in `kit/SHA256SUMS` and confirm `kit/kit.json`'s `id` matches `SHA256SUMS`.
pub(super) fn verify_kit_checksums(kit: &Path) -> Result<()> {
    let sums_path = kit.join("SHA256SUMS");
    let sums_bytes = fs::read(&sums_path).with_context(|| sums_path.display().to_string())?;
    let sums_text = std::str::from_utf8(&sums_bytes)
        .with_context(|| format!("{} is not valid UTF-8", sums_path.display()))?;

    let mut seen = HashSet::new();
    for line in sums_text.lines() {
        let Some((expected, relative)) = line.split_once("  ") else {
            bail!("malformed SHA256SUMS entry in {}: {line:?}", kit.display());
        };
        if expected.len() != 64
            || !expected
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            bail!("invalid SHA-256 digest in {}: {line:?}", kit.display());
        }
        let rel_path = Path::new(relative);
        if relative.is_empty()
            || relative.contains('\\')
            || rel_path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            bail!("invalid relative path in SHA256SUMS: {relative:?}");
        }
        if !seen.insert(relative) {
            bail!("duplicate entry in SHA256SUMS: {relative}");
        }
        let file = kit.join(rel_path);
        let actual = build::sha256_file(&file)?;
        if actual != expected {
            bail!(
                "SHA256SUMS mismatch for {}: expected {expected}, got {actual}",
                file.display()
            );
        }
    }
    if seen.is_empty() {
        bail!("{} contains no checksum entries", sums_path.display());
    }

    let manifest_path = kit.join("kit.json");
    let manifest_text =
        fs::read_to_string(&manifest_path).with_context(|| manifest_path.display().to_string())?;
    let manifest: KitManifestId = serde_json::from_str(&manifest_text)
        .with_context(|| format!("parse {}", manifest_path.display()))?;
    let expected_id = build::format_sha256(&Sha256::digest(&sums_bytes));
    if manifest.id != expected_id {
        bail!(
            "{} id ({}) does not match SHA256SUMS digest ({expected_id})",
            manifest_path.display(),
            manifest.id
        );
    }
    Ok(())
}

fn unix_linker_args(flavor: &str, host: &HostContext) -> Vec<String> {
    vec![
        "-C".to_owned(),
        format!("linker-flavor={flavor}"),
        "-C".to_owned(),
        format!("linker={}", path_string(&host.xtask)),
        "-C".to_owned(),
        format!(
            "link-arg=--thinpack-kit-stage={}",
            path_string(&host.scratch)
        ),
    ]
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn posix_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

struct ScratchDir(PathBuf);

impl ScratchDir {
    fn create_in(parent: &Path) -> Result<Self> {
        let pid = std::process::id();
        for attempt in 0..1000u32 {
            let path = parent.join(format!(".build.{pid}-{attempt}"));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error).with_context(|| path.display().to_string()),
            }
        }
        bail!("could not create scratch directory in {}", parent.display());
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
