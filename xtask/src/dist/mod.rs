//! `dist`: build the artifacts users download, verify them end to end, and archive them.
//!
//! Stage the CLI together with its link kit. Pack and run
//! `examples/hello.js` through the staged CLI with an empty cache before archiving. Archive
//! entries use sorted paths and fixed timestamps, ownership and permissions.
//!
//! Each archive gets a `thinpack-<stem>.release.toml` fragment with one `[[asset]]` table: the
//! archive name, backend, target and, for a glibc Linux target, the oldest glibc the distribution needs.
//! The fragments are the release manifest once concatenated, and `scripts/install.sh` reads it
//! instead of taking the archive layout and the glibc floor apart a second time.

mod elf;
mod kit;
#[cfg(test)]
mod tests;

use std::env;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, anyhow, bail};
use clap::Args as ClapArgs;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use thinpack_link::Platform;
use thinpack_pack::Backend;
use walkdir::WalkDir;

use crate::build::{self, profile};

const CLI: &str = "thinpack";
const KIT_DIR: &str = "link-kit";
const HOST_DIR: &str = "host";

/// Entries staged beside the kit, sorted by archive name.
const STAGED: [(&str, bool); 3] = [("LICENSE", false), ("README.md", false), (CLI, true)];

/// The app the staged CLI has to pack and run before the archive is written.
const PROBE: &str = "examples/hello.js";

/// Output of `examples/hello.js`: a synchronous log and a microtask. Both have to appear, so a
/// runtime that starts but never drains the microtask queue fails the release.
const PROBE_EXPECTED: [&str; 2] = ["answer: 42", "microtask completed"];

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// JavaScript runtime backend.
    #[arg(
        long,
        default_value = "quickjs",
        value_name = "quickjs",
        value_parser = parse_backend
    )]
    backend: Backend,

    /// Rust target triple to build (defaults to the host triple).
    #[arg(long, value_name = "triple")]
    target: Option<String>,

    /// Output directory for staging, archives, and release metadata.
    #[arg(long, value_name = "dir")]
    out: Option<PathBuf>,

    /// Skip packing and executing the staged hello probe and release verifier.
    #[arg(long)]
    skip_verify: bool,
}

struct Config {
    backend: Backend,
    target: String,
    out: PathBuf,
    skip_verify: bool,
}

impl Config {
    fn from_args(args: &Args) -> Result<Self> {
        let out = std::path::absolute(
            args.out
                .clone()
                .unwrap_or_else(|| crate::repo_root().join("dist")),
        )?;
        let raw_target = match &args.target {
            Some(target) => target.clone(),
            None => build::host_triple()?,
        };
        let target = thinpack_link::Target::parse(&raw_target)
            .map_or(raw_target, |parsed| parsed.triple.to_owned());
        Ok(Self {
            backend: args.backend,
            target,
            out,
            skip_verify: args.skip_verify,
        })
    }

    /// The same name for the staging directory, archive stem and archive contents.
    fn stem(&self) -> String {
        let suffix = self.backend.archive_suffix();
        // Older versions of the Pack action construct the Windows asset name directly.
        let asset_target = match self.target.as_str() {
            "x86_64-pc-windows-gnullvm" => "x86_64-pc-windows-msvc",
            target => target,
        };
        format!(
            "thinpack-{}{suffix}-{asset_target}",
            env!("CARGO_PKG_VERSION")
        )
    }

    /// Archive stem for the standalone link-kit tarball (`thinpack-link-kit-<version>-<triple>`).
    fn kit_stem(&self) -> String {
        let suffix = self.backend.archive_suffix();
        format!(
            "thinpack-link-kit-{}{suffix}-{}",
            env!("CARGO_PKG_VERSION"),
            self.target
        )
    }

    fn exe_suffix(&self) -> &'static str {
        if self.target.contains("windows") {
            ".exe"
        } else {
            ""
        }
    }

    /// A staged file. Programs take the target's executable suffix; documentation keeps its name.
    fn file_name(&self, name: &str, binary: bool) -> String {
        if binary {
            format!("{name}{}", self.exe_suffix())
        } else {
            name.to_owned()
        }
    }
}

fn parse_backend(value: &str) -> Result<Backend, String> {
    Backend::parse(value).ok_or_else(|| format!("unknown backend `{value}`; expected quickjs"))
}

pub(crate) fn run(args: &Args) -> Result<()> {
    let config = Config::from_args(args)?;
    dist(&config)
}

fn dist(config: &Config) -> Result<()> {
    let target = thinpack_link::Target::parse(&config.target)
        .filter(|target| target.supports(config.backend))
        .ok_or_else(|| {
            anyhow!(
                "unsupported release target {}/{}",
                config.target,
                config.backend
            )
        })?;
    let xtask = env::current_exe().context("locate xtask")?;
    kit::preflight(target)?;

    let stage = config.out.join(config.stem());
    println!("staging {}", stage.display());
    let built = if target.platform == Platform::GnuPe {
        xtask
            .parent()
            .ok_or_else(|| anyhow!("cannot locate thinpack.exe beside {}", xtask.display()))?
            .to_path_buf()
    } else {
        build_cli(config)?
    };
    stage_files(config, &stage, &built)?;

    let built_kit = kit::build(target, config.backend, &stage, &xtask)?;
    let files = distribution_files(&stage)?;
    let glibc = elf::glibc_floor(config, &stage, &files)?;
    let windows_seed_size = if target.platform == Platform::GnuPe {
        (!config.skip_verify).then_some(
            built_kit
                .windows_seed_size
                .ok_or_else(|| anyhow!("Windows link kit build did not report seed size"))?,
        )
    } else {
        if !config.skip_verify {
            verify(config, &stage)?;
        }
        None
    };
    let archive = archive(config, &stage, &files)?;
    let kit_archive = kit_archive(config, &stage, &files)?;
    let release = release_metadata(config, &archive.path, &kit_archive.path, glibc)?;

    println!(
        "\n{}  {} bytes ({} MiB), sha256 {}",
        archive.path.display(),
        archive.bytes,
        archive.bytes / 1_048_576,
        archive.sha256
    );
    println!(
        "{}  {} bytes ({} MiB), sha256 {}",
        kit_archive.path.display(),
        kit_archive.bytes,
        kit_archive.bytes / 1_048_576,
        kit_archive.sha256
    );
    println!("metadata {}", release.display());
    if let Some(seed_size) = windows_seed_size {
        build::run_status(
            Command::new(crate::kit::python_executable())
                .args(["-B", "-u"])
                .arg(crate::repo_root().join("scripts/link-kit/verify-release.py"))
                .arg(archive.path)
                .arg("--windows-seed-size")
                .arg(seed_size.to_string()),
            "verifying the Windows release archive",
        )?;
    }
    Ok(())
}

fn build_cli(config: &Config) -> Result<PathBuf> {
    let target_dir = build::target_root().join("dist");
    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut command = Command::new(cargo);
    command.current_dir(crate::repo_root()).args([
        "build",
        "--release",
        "--locked",
        "--package",
        "thinpack-cli",
    ]);
    command.arg("--target-dir").arg(&target_dir);
    command.args(["--target", &config.target]);
    let release_flags = profile::rust_flags_for_target(&config.target);
    command.env(
        "RUSTFLAGS",
        profile::append(env::var("RUSTFLAGS").ok(), &release_flags),
    );
    command.env(
        "CFLAGS",
        profile::append(env::var("CFLAGS").ok(), profile::C_FLAGS),
    );
    command.env(
        "CXXFLAGS",
        profile::append(env::var("CXXFLAGS").ok(), profile::C_FLAGS),
    );
    if config.target == "x86_64-unknown-linux-gnu"
        && env::var_os("CFLAGS_x86_64_unknown_linux_gnu").is_none()
    {
        // CFLAGS already supplies -Os. Suppress the Cargo config default for this build.
        command.env("CFLAGS_x86_64_unknown_linux_gnu", "");
    }

    build::run_status(&mut command, "cargo build")?;
    Ok(target_dir.join(&config.target).join("release"))
}

fn stage_files(config: &Config, stage: &Path, built: &Path) -> Result<()> {
    if stage.exists() {
        fs::remove_dir_all(stage).with_context(|| stage.display().to_string())?;
    }
    fs::create_dir_all(stage).with_context(|| stage.display().to_string())?;

    for (name, binary) in STAGED {
        let file = config.file_name(name, binary);
        let source = if binary {
            built.join(&file)
        } else {
            crate::repo_root().join(&file)
        };
        let destination = stage.join(&file);
        fs::copy(&source, &destination).with_context(|| source.display().to_string())?;
        if binary && config.target.ends_with("-apple-darwin") {
            build::run_output(
                Command::new("/usr/bin/codesign")
                    .args(["--force", "--sign", "-"])
                    .arg(&destination),
                "/usr/bin/codesign",
            )?;
        }
    }
    Ok(())
}

/// Pack from the same staged layout that consumers unpack, with an empty cache.
fn verify(config: &Config, stage: &Path) -> Result<()> {
    let scratch = build::target_root().join("dist/probe");
    let cache = scratch.join("cache");
    if cache.exists() {
        fs::remove_dir_all(&cache).with_context(|| cache.display().to_string())?;
    }
    fs::create_dir_all(&cache).with_context(|| cache.display().to_string())?;

    let artifact = scratch.join(config.file_name("hello", true));
    let cli = stage.join(config.file_name(CLI, true));
    build::run_output(
        Command::new(&cli)
            .current_dir(crate::repo_root())
            .env("THINPACK_CACHE", &cache)
            .args(["pack", PROBE, "-o"])
            .arg(&artifact),
        &cli.display().to_string(),
    )?;

    if !cache.join("link-kits").is_dir() {
        bail!("the staged CLI did not cache the linked runtime on pack");
    }
    if config.target.ends_with("-apple-darwin") {
        build::run_output(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict"])
                .arg(&artifact),
            "/usr/bin/codesign",
        )?;
    }
    if !config.target.contains("-musl") {
        let exported = crate::kit::napi_exports(&artifact)?;
        if !exported.is_empty() {
            bail!(
                "{} unexpectedly exported {} Node-API symbol(s) without `napi`: {}",
                artifact.display(),
                exported.len(),
                exported.join(", ")
            );
        }
        let napi_artifact = scratch.join(config.file_name("hello-napi", true));
        build::run_output(
            Command::new(&cli)
                .current_dir(crate::repo_root())
                .env("THINPACK_CACHE", &cache)
                .args(["pack", PROBE, "--with", "napi", "-o"])
                .arg(&napi_artifact),
            &cli.display().to_string(),
        )?;
        crate::kit::validate_napi_exports(&napi_artifact)?;
    }
    let stdout = build::run_output(
        &mut Command::new(&artifact),
        &artifact.display().to_string(),
    )?;
    for expected in PROBE_EXPECTED {
        if !stdout.contains(expected) {
            bail!(
                "{} did not print `{expected}`:\n{stdout}",
                artifact.display()
            );
        }
    }
    println!("verified: the staged CLI packs and runs {PROBE}");
    Ok(())
}

struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
    written: u64,
}

impl<W> HashingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            written: 0,
        }
    }

    fn finish(self) -> (u64, String) {
        (self.written, build::format_sha256(&self.hasher.finalize()))
    }
}

impl<W: io::Write> io::Write for HashingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let count = self.inner.write(buf)?;
        self.hasher.update(&buf[..count]);
        self.written += count as u64;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct Archive {
    path: PathBuf,
    bytes: u64,
    sha256: String,
}

fn archive(config: &Config, stage: &Path, files: &[PathBuf]) -> Result<Archive> {
    let stem = config.stem();
    let path = config.out.join(format!("{stem}.tar.gz"));
    fs::create_dir_all(&config.out).with_context(|| config.out.display().to_string())?;

    let file = File::create(&path).with_context(|| path.display().to_string())?;
    let encoder = GzEncoder::new(HashingWriter::new(file), Compression::best());
    let mut tar = tar::Builder::new(encoder);

    for (name, binary) in STAGED {
        let file = PathBuf::from(config.file_name(name, binary));
        append_file(
            &mut tar,
            stage,
            &Path::new(&stem).join(&file),
            &file,
            binary,
        )?;
    }
    for file in files {
        let executable = file.starts_with(Path::new(HOST_DIR).join("bin"));
        append_file(
            &mut tar,
            stage,
            &Path::new(&stem).join(file),
            file,
            executable,
        )?;
    }
    let hashing = tar
        .into_inner()
        .and_then(GzEncoder::finish)
        .with_context(|| path.display().to_string())?;
    let (bytes, sha256) = hashing.finish();

    let sums = config.out.join(format!("{stem}.tar.gz.sha256"));
    fs::write(&sums, format!("{sha256}  {stem}.tar.gz\n"))
        .with_context(|| sums.display().to_string())?;
    Ok(Archive {
        path,
        bytes,
        sha256,
    })
}

/// Package the standalone lightweight `link-kit/` archive (excluding the CLI binary and `host/`).
fn kit_archive(config: &Config, stage: &Path, files: &[PathBuf]) -> Result<Archive> {
    let stem = config.kit_stem();
    let path = config.out.join(format!("{stem}.tar.gz"));
    fs::create_dir_all(&config.out).with_context(|| config.out.display().to_string())?;

    let file = File::create(&path).with_context(|| path.display().to_string())?;
    let encoder = GzEncoder::new(HashingWriter::new(file), Compression::best());
    let mut tar = tar::Builder::new(encoder);

    for file in files.iter().filter(|file| file.starts_with(KIT_DIR)) {
        append_file(&mut tar, stage, file, file, false)?;
    }
    let hashing = tar
        .into_inner()
        .and_then(GzEncoder::finish)
        .with_context(|| path.display().to_string())?;
    let (bytes, sha256) = hashing.finish();

    let sums = config.out.join(format!("{stem}.tar.gz.sha256"));
    fs::write(&sums, format!("{sha256}  {stem}.tar.gz\n"))
        .with_context(|| sums.display().to_string())?;
    Ok(Archive {
        path,
        bytes,
        sha256,
    })
}

fn distribution_files(stage: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for directory in [KIT_DIR, HOST_DIR] {
        let root = stage.join(directory);
        for entry in WalkDir::new(&root) {
            let entry = entry.with_context(|| root.display().to_string())?;
            if entry.depth() == 0 {
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(stage)
                .expect("distribution entry is inside stage")
                .to_path_buf();
            let kind = entry.file_type();
            if kind.is_dir() {
                continue;
            }
            if kind.is_file() {
                files.push(relative);
            } else {
                bail!("unexpected distribution entry {}", relative.display());
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

fn append_file<W: io::Write>(
    tar: &mut tar::Builder<W>,
    stage: &Path,
    archive_path: &Path,
    file: &Path,
    executable: bool,
) -> Result<()> {
    let path = stage.join(file);
    let input = File::open(&path).with_context(|| path.display().to_string())?;
    let size = input
        .metadata()
        .with_context(|| path.display().to_string())?
        .len();
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(size);
    header.set_mode(if executable { 0o755 } else { 0o644 });
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_cksum();
    tar.append_data(&mut header, archive_path, input)
        .with_context(|| path.display().to_string())
}

/// One `[[asset]]` table, the unit the release job concatenates into the release manifest.
#[derive(Serialize)]
struct Release {
    asset: [Asset; 1],
}

/// What the installer would otherwise have to re-derive: the archive's name, standalone link-kit
/// archive name, backend, the target it was built for, and the glibc floor only the builder can
/// measure.
#[derive(Serialize)]
struct Asset {
    archive: String,
    link_kit: String,
    backend: &'static str,
    target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_glibc: Option<String>,
}

fn release_metadata(
    config: &Config,
    archive: &Path,
    link_kit: &Path,
    min_glibc: Option<String>,
) -> Result<PathBuf> {
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("{}: the archive name is not UTF-8", archive.display()))?
        .to_owned();
    let kit_name = link_kit
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            anyhow!(
                "{}: the link-kit archive name is not UTF-8",
                link_kit.display()
            )
        })?
        .to_owned();
    let body = toml::to_string(&Release {
        asset: [Asset {
            archive: name,
            link_kit: kit_name,
            backend: config.backend.name(),
            target: config.target.clone(),
            min_glibc,
        }],
    })
    .context("cannot encode the release metadata")?;

    let path = config.out.join(format!("{}.release.toml", config.stem()));
    fs::write(&path, body).with_context(|| path.display().to_string())?;
    Ok(path)
}
