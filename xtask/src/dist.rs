//! `dist`: build the artifacts users download, verify them end to end, and archive them.
//!
//! Stage the binaries together with the link kit when the target ships one. Pack and run
//! `examples/hello.js` through the staged CLI with an empty cache before archiving. Archive
//! entries use sorted paths and fixed timestamps, ownership and permissions.
//!
//! Each archive gets a `thinpack-<stem>.release.toml` fragment with one `[[asset]]` table: the
//! archive name, backend, target and, for a glibc Linux target, the oldest glibc the pair needs.
//! The fragments are the release manifest once concatenated, and `scripts/install.sh` reads it
//! instead of taking the archive layout and the glibc floor apart a second time.

use std::env;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use flate2::Compression;
use flate2::write::GzEncoder;
use serde::Serialize;

use crate::build;
use crate::capabilities;
use thinpack_link::Platform;
use thinpack_pack::{Backend, profile};

const USAGE: &str =
    "Usage: cargo xtask dist [--backend <quickjs|jsc>] [--target <triple>] [--out <dir>]";

/// Binaries in the staging directory. The names carry no extension; the target decides that.
const BINARIES: [&str; 2] = ["thinpack", "thinpack-rt"];
const KIT_DIR: &str = "link-kit";
const KIT_GLIBC_FLOOR: (u32, u32, u32) = (2, 36, 0);

/// Documentation shipped next to the binaries.
const DOCUMENTS: [&str; 2] = ["LICENSE", "README.md"];

/// The app the staged pair has to pack and run before the archive is written.
const PROBE: &str = "examples/hello.js";

/// Output of `examples/hello.js`: a synchronous log and a microtask. Both have to appear, so a
/// runtime that starts but never drains the microtask queue fails the release.
const PROBE_EXPECTED: [&str; 2] = ["answer: 42", "microtask completed"];

/// Everything the staging directory holds, sorted by name: the programs, then the documents.
fn staged() -> Vec<(&'static str, bool)> {
    let mut entries: Vec<(&str, bool)> = BINARIES
        .map(|name| (name, true))
        .into_iter()
        .chain(DOCUMENTS.map(|name| (name, false)))
        .collect();
    entries.sort_unstable();
    entries
}

struct Config {
    backend: Backend,
    target: String,
    out: PathBuf,
}

pub(crate) fn run(args: &[String]) -> ExitCode {
    match parse(args).and_then(|config| dist(&config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn parse(args: &[String]) -> Result<Config, String> {
    let mut backend = Backend::QuickJs;
    let mut target = None;
    let mut out = crate::repo_root().join("dist");

    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--backend" => {
                let value = value_of(&mut args, arg)?;
                backend = Backend::parse(value)
                    .ok_or_else(|| format!("unknown backend `{value}`; expected quickjs or jsc"))?;
            }
            "--target" => target = Some(value_of(&mut args, arg)?.to_owned()),
            "--out" => out = PathBuf::from(value_of(&mut args, arg)?),
            _ => return Err(format!("unknown argument `{arg}`\n{USAGE}")),
        }
    }

    let out = std::path::absolute(out).map_err(|error| error.to_string())?;
    Ok(Config {
        backend,
        target: target.map_or_else(build::host_triple, Ok)?,
        out,
    })
}

/// `dist` runs the artifact it just built, so a JSC archive can only be produced on macOS for
/// a macOS target.
fn check_host(config: &Config) -> Result<(), String> {
    if !matches!(config.backend, Backend::Jsc) {
        return Ok(());
    }
    if !cfg!(target_os = "macos") {
        return Err("the jsc backend uses the macOS system JavaScriptCore framework".to_owned());
    }
    if !config.target.contains("apple-darwin") {
        return Err("the jsc backend is available for macOS targets only".to_owned());
    }
    Ok(())
}

fn value_of<'a>(
    args: &mut impl Iterator<Item = &'a String>,
    option: &str,
) -> Result<&'a str, String> {
    args.next()
        .map(String::as_str)
        .ok_or_else(|| format!("`{option}` requires a value"))
}

fn dist(config: &Config) -> Result<(), String> {
    check_host(config)?;
    let target = thinpack_link::Target::parse(&config.target)
        .filter(|target| target.supports(config.backend.name()))
        .ok_or_else(|| {
            format!(
                "unsupported release target {}/{}",
                config.target, config.backend
            )
        })?;
    let stage = config.out.join(config.stem());
    let mut kit_builder = kit_builder(config, target.platform, &stage)?;
    let table = capabilities::load()?;

    println!("staging {}", stage.display());
    if target.platform != Platform::GnuPe {
        let built = build(config, &table)?;
        stage_files(config, &stage, &built)?;
    }
    let status = kit_builder
        .status()
        .map_err(|error| format!("cannot build link kit: {error}"))?;
    if !status.success() {
        return Err(format!("building the release link kit failed ({status})"));
    }
    let glibc = glibc_floor(config, &stage)?;
    if target.platform != Platform::GnuPe {
        verify(config, &stage, &table)?;
    }
    let archive = archive(config, &stage)?;
    let release = release_metadata(config, &archive, glibc)?;

    let bytes = fs::metadata(&archive)
        .map_err(|error| format!("{}: {error}", archive.display()))?
        .len();
    println!(
        "\n{}  {} bytes ({} MiB), sha256 {}",
        archive.display(),
        bytes,
        bytes / 1_048_576,
        build::sha256_file(&archive)?
    );
    println!("metadata {}", release.display());
    if target.platform == Platform::GnuPe {
        let status = Command::new("python.exe")
            .args(["-B", "-u"])
            .arg(crate::repo_root().join("scripts/link-kit/verify-release.py"))
            .arg(archive)
            .status()
            .map_err(|error| format!("cannot verify the Windows release archive: {error}"))?;
        if !status.success() {
            return Err(format!(
                "verifying the Windows release archive failed ({status})"
            ));
        }
    }
    Ok(())
}

fn kit_builder(config: &Config, platform: Platform, stage: &Path) -> Result<Command, String> {
    let xtask = env::current_exe().map_err(|error| format!("locate xtask: {error}"))?;
    let scripts = crate::repo_root().join("scripts/link-kit");
    let command = match platform {
        Platform::Gnu | Platform::Musl => {
            let mut command = Command::new("bash");
            command
                .arg(scripts.join("build.sh"))
                .env("THINPACK_KIT_XTASK", &xtask)
                .arg(stage)
                .args([&config.target, config.backend.name()]);
            command
        }
        Platform::Darwin => {
            let mut command = Command::new("python3");
            command
                .arg(scripts.join("native.py"))
                .arg(stage)
                .args([&config.target, config.backend.name()])
                .arg(xtask);
            command
        }
        Platform::GnuPe if cfg!(all(target_os = "windows", target_abi = "llvm")) => {
            let mut command = Command::new("python.exe");
            command
                .args(["-B", "-u"])
                .arg(scripts.join("probe-windows-gnullvm.py"))
                .arg("build")
                .arg(stage)
                .arg(xtask);
            command
        }
        Platform::GnuPe | Platform::Msvc => {
            return Err(
                "build the Windows x64 release with scripts/link-kit/dist-windows.ps1".to_owned(),
            );
        }
    };
    Ok(command)
}

fn build(config: &Config, table: &[capabilities::Module]) -> Result<PathBuf, String> {
    let target_dir = build::target_root().join("dist");
    let mut features = vec![format!("thinpack-rt/backend-{}", config.backend.name())];
    features.extend(
        table
            .iter()
            .map(|module| format!("thinpack-rt/{}", module.feature)),
    );

    let cargo = env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let mut command = Command::new(cargo);
    command.current_dir(crate::repo_root()).args([
        "build",
        "--release",
        "--locked",
        "--package",
        "thinpack-cli",
        "--package",
        "thinpack-rt",
        "--no-default-features",
        "--features",
    ]);
    command.arg(features.join(","));
    command.arg("--target-dir").arg(&target_dir);
    command.args(["--target", &config.target]);
    let release_flags = profile::rust_flags_for_target(&config.target);
    let rustflags = profile::append(env::var("RUSTFLAGS").ok(), &release_flags);
    if !rustflags.trim().is_empty() {
        command.env("RUSTFLAGS", rustflags);
    }
    command.env(
        "CFLAGS",
        profile::append(env::var("CFLAGS").ok(), profile::C_FLAGS),
    );

    let status = command
        .status()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    if !status.success() {
        return Err(format!("build failed ({status})"));
    }
    Ok(target_dir.join(&config.target).join("release"))
}

fn stage_files(config: &Config, stage: &Path, built: &Path) -> Result<(), String> {
    if stage.exists() {
        fs::remove_dir_all(stage).map_err(|error| format!("{}: {error}", stage.display()))?;
    }
    fs::create_dir_all(stage).map_err(|error| format!("{}: {error}", stage.display()))?;

    for (name, binary) in staged() {
        let file = config.file_name(name, binary);
        let source = if binary {
            built.join(&file)
        } else {
            crate::repo_root().join(&file)
        };
        let destination = stage.join(&file);
        fs::copy(&source, &destination)
            .map_err(|error| format!("{}: {error}", source.display()))?;
        if binary && config.target.ends_with("-apple-darwin") {
            output(
                Command::new("/usr/bin/codesign")
                    .args(["--force", "--sign", "-"])
                    .arg(&destination),
            )?;
        }
    }
    Ok(())
}

/// Pack from the same staged layout that consumers unpack, with an empty cache.
fn verify(config: &Config, stage: &Path, table: &[capabilities::Module]) -> Result<(), String> {
    let runtime = stage.join(config.file_name("thinpack-rt", true));
    let info = output(Command::new(&runtime).arg("--template-info"))?;
    let expected = [
        format!("version {}", env!("CARGO_PKG_VERSION")),
        format!("backend {}", config.backend.name()),
    ];
    for expected in &expected {
        if !info.lines().any(|line| line == expected) {
            return Err(format!(
                "{} does not report `{expected}`:\n{info}",
                runtime.display()
            ));
        }
    }

    // The probe is a packed executable, so it needs the target's executable suffix:
    // Windows decides that by extension, and `thinpack pack -o hello` writes `hello`.
    // The archive claims a template carrying every built-in module; a feature lost between
    // `capabilities.toml` and the registry would otherwise pass the probe below, and the app
    // that needs it would fail at `require` time on a user's machine.
    let reported = output(Command::new(&runtime).arg("--capabilities"))?;
    for module in table {
        let expected = format!("module {}", module.name);
        if !reported.lines().any(|have| have == expected) {
            return Err(format!(
                "{} does not carry `{}`; the packaged template is not the full set",
                runtime.display(),
                module.name
            ));
        }
    }

    let scratch = build::target_root().join("dist/probe");
    let cache = scratch.join("cache");
    if cache.exists() {
        fs::remove_dir_all(&cache).map_err(|error| format!("{}: {error}", cache.display()))?;
    }
    fs::create_dir_all(&cache).map_err(|error| format!("{}: {error}", cache.display()))?;

    let artifact = scratch.join(config.file_name("hello", true));
    output(
        Command::new(stage.join(config.file_name("thinpack", true)))
            .current_dir(crate::repo_root())
            .env("THINPACK_CACHE", &cache)
            .args(["pack", PROBE, "-o"])
            .arg(&artifact),
    )?;

    let caches_runtime_on_pack =
        config.backend != Backend::QuickJs || !config.target.ends_with("-apple-darwin");
    if cache.join("link-kits").is_dir() != caches_runtime_on_pack {
        return Err("the staged CLI did not follow the expected runtime cache policy".to_owned());
    }
    let stdout = output(&mut Command::new(&artifact))?;
    for expected in PROBE_EXPECTED {
        if !stdout.contains(expected) {
            return Err(format!(
                "{} did not print `{expected}`:\n{stdout}",
                artifact.display()
            ));
        }
    }
    println!("verified: the staged pair packs and runs {PROBE}");
    Ok(())
}

fn archive(config: &Config, stage: &Path) -> Result<PathBuf, String> {
    let stem = config.stem();
    let path = config.out.join(format!("{stem}.tar.gz"));
    fs::create_dir_all(&config.out)
        .map_err(|error| format!("{}: {error}", config.out.display()))?;

    let encoder = GzEncoder::new(
        File::create(&path).map_err(|error| format!("{}: {error}", path.display()))?,
        Compression::best(),
    );
    let mut tar = tar::Builder::new(encoder);

    for (name, binary) in staged() {
        let file = PathBuf::from(config.file_name(name, binary));
        append_file(&mut tar, stage, &stem, &file, binary)?;
    }
    for file in kit_files(stage)? {
        let executable = file.starts_with(Path::new(KIT_DIR).join("bin"));
        append_file(&mut tar, stage, &stem, &file, executable)?;
    }
    tar.into_inner()
        .and_then(GzEncoder::finish)
        .map_err(|error| format!("{}: {error}", path.display()))?;

    let sums = config.out.join(format!("{stem}.tar.gz.sha256"));
    fs::write(
        &sums,
        format!("{}  {stem}.tar.gz\n", build::sha256_file(&path)?),
    )
    .map_err(|error| format!("{}: {error}", sums.display()))?;
    Ok(path)
}

fn kit_files(stage: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    let mut directories = vec![PathBuf::from(KIT_DIR)];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(stage.join(&directory))
            .map_err(|error| format!("{}: {error}", stage.join(&directory).display()))?
        {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = directory.join(entry.file_name());
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() {
                files.push(path);
            } else {
                return Err(format!("unexpected kit entry {}", path.display()));
            }
        }
    }
    files.sort_unstable();
    Ok(files)
}

fn append_file(
    tar: &mut tar::Builder<GzEncoder<File>>,
    stage: &Path,
    stem: &str,
    file: &Path,
    executable: bool,
) -> Result<(), String> {
    let path = stage.join(file);
    let input = File::open(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    let size = input.metadata().map_err(|error| error.to_string())?.len();
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(size);
    header.set_mode(if executable { 0o755 } else { 0o644 });
    header.set_mtime(0);
    header.set_uid(0);
    header.set_gid(0);
    header.set_cksum();
    tar.append_data(&mut header, Path::new(stem).join(file), input)
        .map_err(|error| format!("{}: {error}", path.display()))
}

/// One `[[asset]]` table, the unit the release job concatenates into the release manifest.
#[derive(Serialize)]
struct Release {
    asset: [Asset; 1],
}

/// What the installer would otherwise have to re-derive: the archive's name and backend, the
/// target it was built for, and the glibc floor only the builder can measure.
#[derive(Serialize)]
struct Asset {
    archive: String,
    backend: &'static str,
    target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_glibc: Option<String>,
}

fn release_metadata(
    config: &Config,
    archive: &Path,
    min_glibc: Option<String>,
) -> Result<PathBuf, String> {
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{}: the archive name is not UTF-8", archive.display()))?
        .to_owned();
    let body = toml::to_string(&Release {
        asset: [Asset {
            archive: name,
            backend: config.backend.name(),
            target: config.target.clone(),
            min_glibc,
        }],
    })
    .map_err(|error| format!("cannot encode the release metadata: {error}"))?;

    let path = config.out.join(format!("{}.release.toml", config.stem()));
    fs::write(&path, body).map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(path)
}

fn glibc_floor(config: &Config, stage: &Path) -> Result<Option<String>, String> {
    if !config.target.ends_with("-linux-gnu") {
        return Ok(None);
    }
    let mut binaries = BINARIES
        .map(|name| PathBuf::from(config.file_name(name, true)))
        .to_vec();
    binaries.extend(kit_files(stage)?.into_iter().filter(|file| {
        file.starts_with(Path::new(KIT_DIR).join("bin"))
            || file.starts_with(Path::new(KIT_DIR).join("lib"))
    }));

    let mut floor = (0, 0, 0);
    for binary in binaries {
        let binary = stage.join(binary);
        let mut readelf = Command::new("readelf");
        readelf.arg("--version-info").arg(&binary);
        let dump = output(&mut readelf)
            .map_err(|error| format!("cannot measure the glibc floor: {error}"))?;
        let required = glibc_requirements(&dump).ok_or_else(|| {
            format!(
                "{}: readelf reports no GLIBC_ version requirement; the glibc floor is unknown",
                binary.display()
            )
        })?;
        floor = floor.max(required);
    }
    if floor > KIT_GLIBC_FLOOR {
        return Err(format!(
            "the link kit distribution needs glibc {}, above the tested floor {}",
            version_text(floor),
            version_text(KIT_GLIBC_FLOOR)
        ));
    }
    Ok(Some(version_text(KIT_GLIBC_FLOOR)))
}

/// The highest `GLIBC_<major>.<minor>[.<patch>]` a `readelf --version-info` dump names. Every
/// version a binary needs appears as `Name: GLIBC_2.34` in the version needs section, behind an
/// offset column; `GLIBC_PRIVATE` and `GLIBCXX_*` do not parse as versions.
fn glibc_requirements(dump: &str) -> Option<(u32, u32, u32)> {
    dump.lines()
        .filter_map(|line| line.split_once("Name: GLIBC_").map(|(_, rest)| rest))
        .filter_map(|rest| rest.split_whitespace().next())
        .filter_map(parse_version)
        .max()
}

fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().map_or(Some(0), |patch| patch.parse().ok())?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// `2.39` for a release, `2.2.5` for the components glibc still names that way.
fn version_text((major, minor, patch): (u32, u32, u32)) -> String {
    if patch == 0 {
        format!("{major}.{minor}")
    } else {
        format!("{major}.{minor}.{patch}")
    }
}

impl Config {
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

fn output(command: &mut Command) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command
        .output()
        .map_err(|error| format!("{program}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "{program} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("{program}: output is not UTF-8"))
}

#[cfg(test)]
mod tests {
    use super::{Backend, Config, glibc_requirements, parse_version, version_text};

    #[test]
    fn windows_archive_keeps_the_published_asset_label() {
        let config = Config {
            backend: Backend::QuickJs,
            target: "x86_64-pc-windows-gnullvm".to_owned(),
            out: std::path::PathBuf::new(),
        };
        assert_eq!(
            config.stem(),
            concat!(
                "thinpack-",
                env!("CARGO_PKG_VERSION"),
                "-x86_64-pc-windows-msvc"
            ),
        );
        assert_eq!(config.file_name("thinpack", true), "thinpack.exe");
    }

    /// Abridged `readelf --version-info` output of a Rust binary: version symbols, then the
    /// version needs section whose `Name:` lines carry the requirements.
    const DUMP: &str = "\
Version symbols section '.gnu.version' contains 3 entries:
 Addr: 0x00000000000016fe  Offset: 0x000016fe  Link: 4 (.dynsym)
  000:   0 (*local*)       2 (GLIBC_2.3)     3 (GLIBC_2.34)
  004:   3 (GLIBC_2.34)    4 (GLIBCXX_3.4.30) 6 (GLIBC_2.38)

Version needs section '.gnu.version_r' contains 3 entries:
  0x0000: Version: 1  File: libgcc_s.so.1  Cnt: 1
  0x0010:   Name: GCC_3.0  Flags: none  Version: 3
  0x0020: Version: 1  File: libc.so.6  Cnt: 4
  0x0030:   Name: GLIBC_2.3  Flags: none  Version: 2
  0x0040:   Name: GLIBC_2.2.5  Flags: none  Version: 3
  0x0050:   Name: GLIBC_2.34  Flags: none  Version: 5
  0x0060:   Name: GLIBC_2.38  Flags: none  Version: 6
  0x0070:   Name: GLIBC_PRIVATE  Flags: none  Version: 7
";

    #[test]
    fn reads_the_highest_glibc_requirement() {
        assert_eq!(glibc_requirements(DUMP), Some((2, 38, 0)));
        assert_eq!(version_text((2, 38, 0)), "2.38");
    }

    #[test]
    fn ignores_libstdcxx_and_unnumbered_versions() {
        // `GLIBCXX_3.4.30` and `GLIBC_PRIVATE` are not libc floors.
        assert_eq!(
            glibc_requirements("   Name: GLIBC_PRIVATE  Flags: none"),
            None
        );
        assert_eq!(
            glibc_requirements("   Name: GLIBCXX_3.4.30  Flags: none"),
            None
        );
    }

    #[test]
    fn compares_glibc_versions_by_component() {
        assert_eq!(parse_version("2.2.5"), Some((2, 2, 5)));
        assert!(parse_version("2.40").unwrap() > parse_version("2.9").unwrap());
        assert_eq!(version_text((2, 2, 5)), "2.2.5");
        assert_eq!(parse_version("2"), None);
    }

    /// `install.sh` against a release directory served over `file://`. The stubbed `uname` and
    /// `ldd` put the host's libc to the test instead of whatever built the suite.
    #[cfg(unix)]
    mod installer {
        use std::fmt::Write as _;
        use std::fs::{self, File};
        use std::os::unix::fs::PermissionsExt as _;
        use std::path::PathBuf;
        use std::process::{Command, Output};
        use std::sync::atomic::{AtomicUsize, Ordering};

        use flate2::Compression;
        use flate2::write::GzEncoder;
        use tar::{Builder, EntryType, Header};

        use crate::build;

        use super::super::{Asset, Release};

        const VERSION: &str = env!("CARGO_PKG_VERSION");
        const GNU: &str = "x86_64-unknown-linux-gnu";
        const MUSL: &str = "x86_64-unknown-linux-musl";
        const DARWIN: &str = "aarch64-apple-darwin";

        #[derive(Clone, Copy)]
        struct Host {
            system: &'static str,
            machine: &'static str,
            ldd: Option<&'static str>,
        }

        const GLIBC_HOST: Host = Host {
            system: "Linux",
            machine: "x86_64",
            ldd: Some("ldd (Ubuntu GLIBC 2.39-0ubuntu8.3) 2.39"),
        };
        const MUSL_HOST: Host = Host {
            system: "Linux",
            machine: "x86_64",
            ldd: Some("musl libc (x86_64)"),
        };
        const MACOS_HOST: Host = Host {
            system: "Darwin",
            machine: "arm64",
            ldd: None,
        };

        /// A release directory as `cargo xtask dist` and the release job leave it.
        struct Mirror {
            root: PathBuf,
            assets: PathBuf,
            bin: PathBuf,
            install: PathBuf,
        }

        impl Mirror {
            fn new(name: &str, host: Host) -> Self {
                static NEXT: AtomicUsize = AtomicUsize::new(0);
                let root = std::env::temp_dir().join(format!(
                    "thinpack-install-{}-{name}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                let (assets, bin, install) =
                    (root.join("assets"), root.join("bin"), root.join("install"));
                for dir in [&assets, &bin, &install] {
                    fs::create_dir_all(dir).expect("create the fixture directory");
                }

                let mirror = Self {
                    root,
                    assets,
                    bin,
                    install,
                };
                mirror.stub(
                    "uname",
                    &format!(
                        "#!/bin/sh\ncase \"$1\" in\n    -s) echo {} ;;\n    -m) echo {} ;;\nesac\n",
                        host.system, host.machine
                    ),
                );
                if let Some(banner) = host.ldd {
                    mirror.stub("ldd", &format!("#!/bin/sh\necho '{banner}'\n"));
                }
                mirror
            }

            fn stub(&self, name: &str, body: &str) {
                let path = self.bin.join(name);
                fs::write(&path, body).expect("write the stub");
                let mut permissions = fs::metadata(&path).expect("read the stub").permissions();
                permissions.set_mode(0o755);
                fs::set_permissions(&path, permissions).expect("make the stub executable");
            }

            /// Publishes one archive per `(target, min_glibc)` with its checksums and the
            /// `[[asset]]` tables concatenated the way the release job merges the fragments.
            fn publish(&self, assets: &[(&str, Option<&str>)]) {
                let mut manifest = String::new();
                let mut sums = String::new();
                for (target, min_glibc) in assets {
                    let archive = format!("thinpack-{VERSION}-{target}.tar.gz");
                    self.archive(&archive, target);
                    let digest = build::sha256_file(&self.assets.join(&archive)).expect("digest");
                    let _ = writeln!(sums, "{digest}  {archive}");
                    manifest.push_str(
                        &toml::to_string(&Release {
                            asset: [Asset {
                                archive,
                                backend: "quickjs",
                                target: (*target).to_owned(),
                                min_glibc: min_glibc.map(ToOwned::to_owned),
                            }],
                        })
                        .expect("encode one release table"),
                    );
                }
                fs::write(self.assets.join("thinpack-release.toml"), manifest)
                    .expect("write the manifest");
                fs::write(self.assets.join("SHA256SUMS"), sums).expect("write the checksums");
            }

            /// Drops the manifest, leaving the layout of a release published before it existed.
            fn predate_manifest(&self) {
                fs::remove_file(self.assets.join("thinpack-release.toml"))
                    .expect("drop the manifest");
            }

            /// A tarball whose two binaries are a marker naming their target, so the installed
            /// file says which archive the installer chose.
            fn archive(&self, archive: &str, marker: &str) {
                let stem = archive.strip_suffix(".tar.gz").expect("archive suffix");
                let encoder = GzEncoder::new(
                    File::create(self.assets.join(archive)).expect("create the archive"),
                    Compression::fast(),
                );
                let mut tar = Builder::new(encoder);
                for binary in ["thinpack", "thinpack-rt"] {
                    let mut header = Header::new_ustar();
                    header.set_entry_type(EntryType::Regular);
                    header.set_size(marker.len() as u64);
                    header.set_mode(0o755);
                    header.set_cksum();
                    tar.append_data(&mut header, format!("{stem}/{binary}"), marker.as_bytes())
                        .expect("append the staged binary");
                }
                tar.into_inner()
                    .expect("finish the tarball")
                    .finish()
                    .expect("compress the tarball");
            }

            /// Runs the installer and returns the marker it installed.
            fn installed(&self, static_: bool) -> String {
                let output = self.install(static_);
                assert!(
                    output.status.success(),
                    "install failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                fs::read_to_string(self.install.join("thinpack"))
                    .expect("read the installed binary")
            }

            fn install(&self, static_: bool) -> Output {
                let path = std::iter::once(self.bin.clone())
                    .chain(std::env::split_paths(
                        &std::env::var_os("PATH").unwrap_or_default(),
                    ))
                    .collect::<Vec<_>>();
                let mut command = Command::new("sh");
                command
                    .arg(crate::repo_root().join("scripts/install.sh"))
                    .env("HOME", &self.root)
                    .env("PATH", std::env::join_paths(path).expect("join PATH"))
                    .env("THINPACK_BACKEND", "quickjs")
                    .env("THINPACK_VERSION", VERSION)
                    .env(
                        "THINPACK_BASE_URL",
                        format!("file://{}", self.assets.display()),
                    )
                    .env("THINPACK_INSTALL_DIR", &self.install)
                    .env_remove("THINPACK_STATIC");
                if static_ {
                    command.env("THINPACK_STATIC", "1");
                }
                command.output().expect("run the installer")
            }
        }

        impl Drop for Mirror {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.root);
            }
        }

        #[test]
        fn manifest_prefers_a_runnable_glibc_archive() {
            let release = Mirror::new("glibc", GLIBC_HOST);
            release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
            assert_eq!(release.installed(false), GNU);

            // A floor above the host's glibc leaves only the static archive.
            let old = Mirror::new("old-glibc", GLIBC_HOST);
            old.publish(&[(GNU, Some("99.0")), (MUSL, None)]);
            assert_eq!(old.installed(false), MUSL);

            // A musl host has no glibc at all.
            let alpine = Mirror::new("musl-host", MUSL_HOST);
            alpine.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
            assert_eq!(alpine.installed(false), MUSL);

            // macOS publishes a single archive and no glibc floor.
            let mac = Mirror::new("darwin", MACOS_HOST);
            mac.publish(&[(DARWIN, None)]);
            assert_eq!(mac.installed(false), DARWIN);
        }

        #[test]
        fn static_flag_selects_the_static_archive() {
            let release = Mirror::new("static", GLIBC_HOST);
            release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
            assert_eq!(release.installed(true), MUSL);

            // The flag is a Linux choice: macOS installs its only archive either way.
            let mac = Mirror::new("static-darwin", MACOS_HOST);
            mac.publish(&[(DARWIN, None)]);
            assert_eq!(mac.installed(true), DARWIN);
        }

        #[test]
        fn legacy_layout_still_installs() {
            let release = Mirror::new("legacy", GLIBC_HOST);
            release.publish(&[(GNU, Some("2.39")), (MUSL, None)]);
            release.predate_manifest();
            assert_eq!(release.installed(false), GNU);
            assert_eq!(release.installed(true), MUSL);

            // A release without the glibc archive falls through to the static one.
            let static_only = Mirror::new("legacy-static", GLIBC_HOST);
            static_only.publish(&[(MUSL, None)]);
            static_only.predate_manifest();
            assert_eq!(static_only.installed(false), MUSL);

            let mac = Mirror::new("legacy-darwin", MACOS_HOST);
            mac.publish(&[(DARWIN, None)]);
            mac.predate_manifest();
            assert_eq!(mac.installed(false), DARWIN);
            assert_eq!(mac.installed(true), DARWIN);
        }
    }
}
