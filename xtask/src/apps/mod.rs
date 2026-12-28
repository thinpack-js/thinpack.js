//! `apps`: pack the programs the README compares, measure the artifacts, and hold them to a
//! committed baseline.
//!
//! Pinned app fixtures are installed with npm and packed with the distributed Linux x64
//! GNU `QuickJS` CLI and its sibling link kit in two modes:
//! - default `thinpack pack` (`balanced` compression + pack-time `--precompile`), and
//! - `thinpack pack --compression max` (solid Brotli, pack-time `--precompile` disabled).
//!
//! Both raw and gzip sizes are reported for both modes and compared with the app baseline.

mod baseline;
mod report;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Seek as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, anyhow, bail};
use clap::Args as ClapArgs;
use serde::Deserialize;

use crate::build;
use crate::measure::gzip_size_reader;

use self::baseline::{AppMeasurement, Record, compare, read_baseline, write_baseline};
use self::report::{append_summary, report};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PackMode {
    /// Plain `thinpack pack` (`balanced` compression + pack-time `--precompile`).
    Default,
    /// `thinpack pack --compression max` (solid Brotli, pack-time `--precompile` off).
    MaxCompression,
}

impl PackMode {
    fn artifact_name(self, app_name: &str) -> String {
        match self {
            Self::Default => app_name.to_owned(),
            Self::MaxCompression => format!("{app_name}-max"),
        }
    }

    fn compile_dir_name(self, app_name: &str) -> String {
        match self {
            Self::Default => format!("{app_name}-default-compile"),
            Self::MaxCompression => format!("{app_name}-max-compile"),
        }
    }
}

const DEFAULT_BASELINE: &str = "tests/apps/baseline.toml";
const FIXTURES: &str = "tests/apps";

/// The programs in the README's comparison tables, in their order.
const APPS: &[App] = &[
    App {
        name: "tsc",
        package: "typescript",
        entry: None,
        includes: &["node_modules/typescript/lib/lib.*.d.ts"],
        compile: Some("input.ts"),
    },
    App {
        name: "prettier",
        package: "prettier",
        entry: None,
        includes: &["node_modules/prettier/internal"],
        compile: None,
    },
    App {
        name: "eslint",
        package: "eslint",
        entry: None,
        includes: &[],
        compile: None,
    },
    App {
        name: "terser",
        package: "terser",
        entry: None,
        includes: &[],
        compile: None,
    },
    App {
        name: "js-yaml",
        package: "js-yaml",
        entry: None,
        includes: &[],
        compile: None,
    },
    App {
        name: "pi",
        package: "@earendil-works/pi-coding-agent",
        // The package's `bin` is a two-line launcher that `require()`s a second ESM bundle;
        // `dist/cli.js` is the statically linked CLI and the closure the README reports.
        entry: Some("dist/cli.js"),
        includes: &[],
        compile: None,
    },
];

#[derive(Debug)]
struct App {
    /// Fixture directory and artifact name.
    name: &'static str,
    package: &'static str,
    /// Entry relative to the package directory; `None` uses the package's `bin` command named
    /// after the app.
    entry: Option<&'static str>,
    /// Paths under the fixture that hold data the analyzer cannot see.
    includes: &'static [&'static str],
    /// Source under the fixture that the packed app must compile to the `.js` file beside it.
    compile: Option<&'static str>,
}

#[derive(Clone, Debug)]
struct SelectedApps(Vec<&'static App>);

#[derive(Debug, ClapArgs)]
pub(crate) struct Args {
    /// Measure only a comma-delimited subset of apps against the full baseline.
    #[arg(long, value_name = "name,...", value_parser = select_apps)]
    only: Option<SelectedApps>,

    /// Path to the baseline TOML file.
    #[arg(long, value_name = "path")]
    baseline: Option<PathBuf>,

    /// Overwrite the baseline file with the measured sizes.
    #[arg(long, conflicts_with = "only")]
    write_baseline: bool,

    /// Append the Markdown summary table to this path.
    #[arg(long, value_name = "path")]
    summary: Option<PathBuf>,

    /// Path to the unpacked Linux x64 GNU `QuickJS` release directory.
    #[arg(long, value_name = "unpacked-release-directory")]
    dist: Option<PathBuf>,
}

struct Config {
    only: Option<Vec<&'static App>>,
    baseline: PathBuf,
    write_baseline: bool,
    summary: Option<PathBuf>,
    dist: PathBuf,
}

impl Config {
    fn from_args(args: Args) -> Self {
        Self {
            only: args.only.map(|selected| selected.0),
            baseline: args
                .baseline
                .unwrap_or_else(|| crate::repo_root().join(DEFAULT_BASELINE)),
            write_baseline: args.write_baseline,
            summary: args.summary,
            dist: args.dist.unwrap_or_else(|| {
                crate::repo_root().join("dist").join(format!(
                    "thinpack-{}-x86_64-unknown-linux-gnu",
                    env!("CARGO_PKG_VERSION")
                ))
            }),
        }
    }
}

pub(crate) fn run(args: Args) -> Result<()> {
    let config = Config::from_args(args);
    measure_all(&config)
}

fn select_apps(value: &str) -> Result<SelectedApps, String> {
    value
        .split(',')
        .map(|name| {
            let name = name.trim();
            APPS.iter().find(|app| app.name == name).ok_or_else(|| {
                let known: Vec<&str> = APPS.iter().map(|app| app.name).collect();
                format!("unknown app `{name}`; expected {}", known.join(", "))
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map(SelectedApps)
}

fn measure_all(config: &Config) -> Result<()> {
    let host = build::host_triple()?;
    let dist = config.dist.canonicalize().with_context(|| {
        format!(
            "{} (build the release with scripts/link-kit/dist.sh)",
            config.dist.display()
        )
    })?;
    let cli = dist.join("thinpack");
    if !cli.is_file() || !dist.join("link-kit/kit.json").is_file() {
        bail!(
            "{} must contain the unpacked Linux x64 GNU QuickJS distribution with its link kit",
            dist.display()
        );
    }

    let hello = config
        .only
        .is_none()
        .then(|| measure_hello(&cli))
        .transpose()?;
    let apps: Vec<&'static App> = config.only.clone().unwrap_or_else(|| APPS.iter().collect());
    let mut measurements = Vec::with_capacity(apps.len());
    let measured = apps.into_iter().try_for_each(|app| -> Result<()> {
        eprintln!("measuring {}", app.name);
        measurements.push((app, measure(&cli, app)?));
        Ok(())
    });

    let baseline = if config.write_baseline {
        None
    } else {
        Some(read_baseline(&config.baseline)?)
    };
    let comparable = baseline.as_ref().filter(|baseline| baseline.matches(&host));
    let regressions = baseline
        .as_ref()
        .map_or_else(Vec::new, |baseline| compare(baseline, &host, &measurements));
    let markdown = report(
        config,
        &host,
        &measurements,
        hello.as_ref(),
        comparable,
        &regressions,
    );

    print!("{markdown}");
    if let Some(summary) = &config.summary {
        append_summary(summary, &markdown)?;
    }
    measured?;
    if config.write_baseline {
        write_baseline(&config.baseline, &host, &measurements)?;
    }
    if !regressions.is_empty() {
        bail!("{}", regressions.join("\n"));
    }
    Ok(())
}

fn artifact_root() -> PathBuf {
    build::target_root().join("apps")
}

fn measure(cli: &Path, app: &'static App) -> Result<AppMeasurement> {
    let fixture = crate::repo_root().join(FIXTURES).join(app.name);
    install(&fixture)?;
    let package = installed(app, &fixture)?;
    let includes = include_paths(app, &fixture);

    let default = measure_app_mode(cli, app, &fixture, &package, &includes, PackMode::Default)?;
    let max = measure_app_mode(
        cli,
        app,
        &fixture,
        &package,
        &includes,
        PackMode::MaxCompression,
    )?;
    Ok(AppMeasurement { default, max })
}

fn measure_app_mode(
    cli: &Path,
    app: &'static App,
    fixture: &Path,
    package: &Package,
    includes: &[PathBuf],
    mode: PackMode,
) -> Result<Record> {
    let artifact = artifact_root().join(mode.artifact_name(app.name));
    pack(cli, fixture, &package.entry, &artifact, includes, mode)?;
    verify(&artifact, &package.version)?;
    if let Some(source) = app.compile {
        verify_compile(fixture, &artifact, &mode.compile_dir_name(app.name), source)?;
    }
    measure_artifact(&artifact, app.package.to_owned(), package.version.clone())
}

fn measure_hello(cli: &Path) -> Result<AppMeasurement> {
    eprintln!("measuring hello");
    let default = measure_hello_mode(cli, PackMode::Default)?;
    let max = measure_hello_mode(cli, PackMode::MaxCompression)?;
    Ok(AppMeasurement { default, max })
}

fn measure_hello_mode(cli: &Path, mode: PackMode) -> Result<Record> {
    let root = crate::repo_root();
    let artifact = artifact_root().join(mode.artifact_name("hello"));
    let entry = Path::new(FIXTURES).join("hello/main.js");
    pack(cli, &root, &entry, &artifact, &[], mode)?;
    let stdout = build::run_output(
        &mut Command::new(&artifact),
        &artifact.display().to_string(),
    )?;
    if stdout.trim_end() != "hello" {
        bail!("{} did not print hello", artifact.display());
    }
    measure_artifact(&artifact, String::new(), "—".to_owned())
}

fn measure_artifact(artifact: &Path, package: String, version: String) -> Result<Record> {
    let mut file = File::open(artifact).with_context(|| artifact.display().to_string())?;
    let bytes = file
        .metadata()
        .with_context(|| artifact.display().to_string())?
        .len();
    let summary = PackSummary::read_from_file(&mut file, bytes, artifact)?;
    file.rewind()
        .with_context(|| artifact.display().to_string())?;
    let gzip_bytes = gzip_size_reader(&mut file).with_context(|| artifact.display().to_string())?;
    Ok(Record {
        package,
        version,
        bytes,
        gzip_bytes,
        payload_bytes: summary.payload_bytes,
        files: summary.files,
        capabilities: summary.capabilities,
    })
}

/// The fixtures need no install scripts; skipping them keeps the package contents identical
/// between a workstation and the runner.
fn install(fixture: &Path) -> Result<()> {
    build::run_output(
        Command::new("npm").current_dir(fixture).args([
            "ci",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
        ]),
        &format!("npm ci in {}", fixture.display()),
    )
    .context("the app fixtures are installed with npm")?;
    Ok(())
}

struct Package {
    version: String,
    entry: PathBuf,
}

#[derive(Deserialize)]
struct Manifest {
    version: String,
    bin: Option<Bin>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Bin {
    Command(String),
    Commands(BTreeMap<String, String>),
}

fn installed(app: &App, fixture: &Path) -> Result<Package> {
    let directory = fixture.join("node_modules").join(app.package);
    let path = directory.join("package.json");
    let text = fs::read_to_string(&path)
        .with_context(|| format!("{} (run `npm ci` in {})", path.display(), fixture.display()))?;
    let manifest: Manifest =
        serde_json::from_str(&text).with_context(|| path.display().to_string())?;

    let entry = match app.entry {
        Some(entry) => directory.join(entry),
        None => directory.join(bin_entry(app, manifest.bin)?),
    };
    Ok(Package {
        version: manifest.version,
        entry,
    })
}

fn bin_entry(app: &App, bin: Option<Bin>) -> Result<String> {
    match bin {
        Some(Bin::Command(command)) => Ok(command),
        Some(Bin::Commands(mut commands)) => commands.remove(app.name).ok_or_else(|| {
            anyhow!(
                "{} has no `{}` in `bin`; set `entry` for the app",
                app.package,
                app.name
            )
        }),
        None => bail!("{} has no `bin`; set `entry` for the app", app.package),
    }
}

fn include_paths(app: &App, fixture: &Path) -> Vec<PathBuf> {
    app.includes.iter().map(|path| fixture.join(path)).collect()
}

fn pack_command(
    cli: &Path,
    fixture: &Path,
    entry: &Path,
    artifact: &Path,
    includes: &[PathBuf],
    mode: PackMode,
) -> Command {
    let mut command = Command::new(cli);
    command
        .current_dir(fixture)
        .arg("pack")
        .arg(entry)
        .arg("-o")
        .arg(artifact)
        .env("THINPACK_CACHE", artifact_root().join("cache"));
    if mode == PackMode::MaxCompression {
        command.args(["--compression", "max"]);
    }
    for include in includes {
        command.arg("--include").arg(include);
    }
    command
}

fn pack(
    cli: &Path,
    fixture: &Path,
    entry: &Path,
    artifact: &Path,
    includes: &[PathBuf],
    mode: PackMode,
) -> Result<String> {
    if let Some(directory) = artifact.parent() {
        fs::create_dir_all(directory).with_context(|| directory.display().to_string())?;
    }
    let mut command = pack_command(cli, fixture, entry, artifact, includes, mode);
    build::run_output(&mut command, &format!("packing {}", entry.display()))
}

struct PackSummary {
    files: u64,
    capabilities: u64,
    payload_bytes: u64,
}

impl PackSummary {
    /// Read the manifest and stored payload size from an already-open artifact handle
    /// without re-opening the file or decompressing the blob.
    fn read_from_file(file: &mut File, file_len: u64, artifact: &Path) -> Result<Self> {
        let (manifest, payload_bytes) =
            thinpack_pack::read_manifest_summary_from_file(file, file_len)
                .map_err(|error| anyhow!("{}: {error}", artifact.display()))?;
        Ok(Self {
            files: manifest.files.len() as u64,
            capabilities: manifest.capabilities.len() as u64,
            payload_bytes,
        })
    }

    #[cfg(test)]
    fn read(artifact: &Path) -> Result<Self> {
        let mut file = File::open(artifact).with_context(|| artifact.display().to_string())?;
        let len = file
            .metadata()
            .with_context(|| artifact.display().to_string())?
            .len();
        Self::read_from_file(&mut file, len, artifact)
    }
}

fn verify_compile(fixture: &Path, artifact: &Path, dir_name: &str, source: &str) -> Result<()> {
    let source = fixture.join(source);
    let expected = source.with_extension("js");
    let output_dir = artifact_root().join(dir_name);
    if output_dir.exists() {
        fs::remove_dir_all(&output_dir).with_context(|| output_dir.display().to_string())?;
    }
    build::run_output(
        Command::new(artifact)
            .args(["--pretty", "false", "--target", "ES2020", "--outDir"])
            .arg(&output_dir)
            .arg(&source),
        &format!("{} compiling {}", artifact.display(), source.display()),
    )?;

    let emitted = output_dir.join(
        expected
            .file_name()
            .ok_or_else(|| anyhow!("{}: no file name", expected.display()))?,
    );
    let expected = fs::read(&expected).with_context(|| expected.display().to_string())?;
    let actual = fs::read(&emitted).with_context(|| emitted.display().to_string())?;
    if actual != expected {
        bail!(
            "{} compiled {} to:\n{}\nexpected:\n{}",
            artifact.display(),
            source.display(),
            String::from_utf8_lossy(&actual).trim_end(),
            String::from_utf8_lossy(&expected).trim_end()
        );
    }
    Ok(())
}

fn verify(artifact: &Path, version: &str) -> Result<()> {
    let stdout = build::run_output(
        Command::new(artifact).arg("--version"),
        &format!("{} --version", artifact.display()),
    )?;
    if !stdout.contains(version) {
        bail!(
            "{} --version did not report {version}:\nstdout: {}",
            artifact.display(),
            stdout.trim()
        );
    }
    Ok(())
}
