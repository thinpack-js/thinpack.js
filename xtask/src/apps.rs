//! `apps`: pack the programs the README compares, measure the artifacts, and hold them to a
//! committed baseline.
//!
//! Pinned app fixtures are installed with npm and packed with the distributed Linux x64
//! GNU `QuickJS` CLI and its sibling link kit. Both raw and gzip sizes are compared with the
//! app baseline.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use serde::{Deserialize, Serialize};

use crate::measure::{gzip_size, mib};

const USAGE: &str = "\
Usage: cargo xtask apps [--only <name,...>] [--baseline <path>] [--write-baseline]
                        [--summary <path>] [--dist <unpacked-release-directory>]";

const DEFAULT_BASELINE: &str = "tests/apps/baseline.toml";
const FIXTURES: &str = "tests/apps";

/// Compare the shipped size-oriented `QuickJS` build against the existing small-profile budget.
const BACKEND: &str = thinpack_pack::Backend::QuickJs.name();
const PROFILE: &str = "small";

/// Growth allowed before the gate fails. Sizes are reproducible for a fixed input, but the
/// runner image updates under a pinned commit; one percent separates that noise from a real
/// regression.
const MAX_GROWTH_PERCENT: u64 = 1;

const BASELINE_HEADER: &str = "\
# Artifact sizes of the apps in the README, recorded by `cargo xtask apps --write-baseline`.
# The Size workflow fails when an artifact exceeds the recorded size by more than 1 percent;
# re-record after an intentional change and review the diff.
";

/// The programs in the README's comparison tables, in their order.
const APPS: &[App] = &[
    App {
        name: "tsc",
        package: "typescript",
        entry: None,
        includes: &[],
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

struct Config {
    /// `--only`: measure a subset against the full baseline, for a quick rerun after a change.
    only: Option<Vec<&'static App>>,
    baseline: PathBuf,
    write_baseline: bool,
    summary: Option<PathBuf>,
    dist: PathBuf,
}

pub(crate) fn run(args: &[String]) -> ExitCode {
    match parse(args).and_then(|config| measure_all(&config)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn parse(args: &[String]) -> Result<Config, String> {
    let mut only = None;
    let mut baseline = crate::repo_root().join(DEFAULT_BASELINE);
    let mut write_baseline = false;
    let mut summary = None;
    let mut dist = crate::repo_root().join("dist").join(format!(
        "thinpack-{}-x86_64-unknown-linux-gnu",
        env!("CARGO_PKG_VERSION")
    ));

    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--only" => only = Some(select(value_of(&mut args, arg)?)?),
            "--baseline" => baseline = PathBuf::from(value_of(&mut args, arg)?),
            "--write-baseline" => write_baseline = true,
            "--summary" => summary = Some(PathBuf::from(value_of(&mut args, arg)?)),
            "--dist" => dist = PathBuf::from(value_of(&mut args, arg)?),
            _ => return Err(format!("unknown argument `{arg}`\n{USAGE}")),
        }
    }

    if write_baseline && only.is_some() {
        return Err("--write-baseline records every app; rerun without --only".to_owned());
    }

    Ok(Config {
        only,
        baseline,
        write_baseline,
        summary,
        dist,
    })
}

fn value_of<'a>(
    args: &mut impl Iterator<Item = &'a String>,
    option: &str,
) -> Result<&'a str, String> {
    args.next()
        .map(String::as_str)
        .ok_or_else(|| format!("`{option}` requires a value"))
}

fn select(value: &str) -> Result<Vec<&'static App>, String> {
    value
        .split(',')
        .map(|name| {
            let name = name.trim();
            APPS.iter().find(|app| app.name == name).ok_or_else(|| {
                let known: Vec<&str> = APPS.iter().map(|app| app.name).collect();
                format!("unknown app `{name}`; expected {}", known.join(", "))
            })
        })
        .collect()
}

fn measure_all(config: &Config) -> Result<(), String> {
    let host = crate::build::host_triple()?;
    let dist = config.dist.canonicalize().map_err(|error| {
        format!(
            "{}: {error}; build the release with scripts/link-kit/dist.sh",
            config.dist.display()
        )
    })?;
    let cli = dist.join("thinpack");
    if !cli.is_file() || !dist.join("link-kit/kit.json").is_file() {
        return Err(format!(
            "{} must contain the unpacked Linux x64 GNU QuickJS distribution with its link kit",
            dist.display()
        ));
    }

    let hello = config
        .only
        .is_none()
        .then(|| measure_hello(&cli))
        .transpose()?;
    let apps: Vec<&'static App> = config.only.clone().unwrap_or_else(|| APPS.iter().collect());
    let mut measurements = Vec::with_capacity(apps.len());
    let measured = apps.into_iter().try_for_each(|app| {
        eprintln!("measuring {}", app.name);
        measurements.push((app, measure(&cli, app)?));
        Ok::<(), String>(())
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
    if regressions.is_empty() {
        Ok(())
    } else {
        Err(regressions.join("\n"))
    }
}

fn artifact_root() -> PathBuf {
    crate::build::target_root().join("apps")
}

fn measure(cli: &Path, app: &'static App) -> Result<Record, String> {
    let fixture = crate::repo_root().join(FIXTURES).join(app.name);
    install(&fixture)?;
    let package = installed(app, &fixture)?;

    let artifact = artifact_root().join(app.name);
    let includes = include_paths(app, &fixture);
    pack(cli, &fixture, &package.entry, &artifact, &includes)?;
    verify(&artifact, &package.version)?;
    if let Some(source) = app.compile {
        verify_compile(&fixture, &artifact, app.name, source)?;
    }
    measure_artifact(&artifact, app.package.to_owned(), package.version)
}

fn measure_hello(cli: &Path) -> Result<Record, String> {
    eprintln!("measuring hello");
    let root = crate::repo_root();
    let artifact = artifact_root().join("hello");
    let entry = Path::new(FIXTURES).join("hello/main.js");
    pack(cli, &root, &entry, &artifact, &[])?;
    let output = Command::new(&artifact)
        .output()
        .map_err(|error| format!("cannot run {}: {error}", artifact.display()))?;
    if !output.status.success() || String::from_utf8_lossy(&output.stdout).trim_end() != "hello" {
        return Err(format!(
            "{} did not print hello ({})",
            artifact.display(),
            output.status
        ));
    }
    measure_artifact(&artifact, String::new(), "—".to_owned())
}

fn measure_artifact(artifact: &Path, package: String, version: String) -> Result<Record, String> {
    let summary = PackSummary::read(artifact)?;
    let bytes = fs::metadata(artifact)
        .map_err(|error| format!("{}: {error}", artifact.display()))?
        .len();
    Ok(Record {
        package,
        version,
        bytes,
        gzip_bytes: gzip_size(artifact)?,
        payload_bytes: summary.payload_bytes,
        files: summary.files,
        capabilities: summary.capabilities,
    })
}

/// The fixtures need no install scripts; skipping them keeps the package contents identical
/// between a workstation and the runner.
fn install(fixture: &Path) -> Result<(), String> {
    let output = Command::new("npm")
        .current_dir(fixture)
        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"])
        .output()
        .map_err(|error| {
            format!("cannot run npm: {error}; the app fixtures are installed with npm")
        })?;
    if !output.status.success() {
        return Err(format!(
            "npm ci in {} failed ({}):\n{}",
            fixture.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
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

fn installed(app: &App, fixture: &Path) -> Result<Package, String> {
    let directory = fixture.join("node_modules").join(app.package);
    let path = directory.join("package.json");
    let text = fs::read_to_string(&path).map_err(|error| {
        format!(
            "{}: {error}; run `npm ci` in {}",
            path.display(),
            fixture.display()
        )
    })?;
    let manifest: Manifest =
        serde_json::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))?;

    let entry = match app.entry {
        Some(entry) => directory.join(entry),
        None => directory.join(bin_entry(app, manifest.bin)?),
    };
    Ok(Package {
        version: manifest.version,
        entry,
    })
}

fn bin_entry(app: &App, bin: Option<Bin>) -> Result<String, String> {
    match bin {
        Some(Bin::Command(command)) => Ok(command),
        Some(Bin::Commands(mut commands)) => commands.remove(app.name).ok_or_else(|| {
            format!(
                "{} has no `{}` in `bin`; set `entry` for the app",
                app.package, app.name
            )
        }),
        None => Err(format!(
            "{} has no `bin`; set `entry` for the app",
            app.package
        )),
    }
}

fn include_paths(app: &App, fixture: &Path) -> Vec<PathBuf> {
    app.includes.iter().map(|path| fixture.join(path)).collect()
}

fn pack(
    cli: &Path,
    fixture: &Path,
    entry: &Path,
    artifact: &Path,
    includes: &[PathBuf],
) -> Result<String, String> {
    if let Some(directory) = artifact.parent() {
        fs::create_dir_all(directory)
            .map_err(|error| format!("{}: {error}", directory.display()))?;
    }
    let mut command = Command::new(cli);
    command
        .current_dir(fixture)
        .arg("pack")
        .arg(entry)
        .arg("-o")
        .arg(artifact)
        .args(["--compression", "max"])
        .env("THINPACK_CACHE", artifact_root().join("cache"));
    for include in includes {
        command.arg("--include").arg(include);
    }

    let output = command
        .output()
        .map_err(|error| format!("cannot run {}: {error}", cli.display()))?;
    if !output.status.success() {
        return Err(format!(
            "packing {} failed ({}):\n{}",
            entry.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

struct PackSummary {
    files: u64,
    capabilities: u64,
    payload_bytes: u64,
}

impl PackSummary {
    /// Read the manifest and the stored payload size without decoding the blob.
    fn read(artifact: &Path) -> Result<Self, String> {
        let file_error = |error| format!("{}: {error}", artifact.display());
        let missing_trailer = || format!("{}: no thinpack trailer", artifact.display());
        let mut file = fs::File::open(artifact).map_err(file_error)?;
        let trailer_start = file
            .metadata()
            .map_err(file_error)?
            .len()
            .checked_sub(thinpack_pack::TRAILER_LEN as u64)
            .ok_or_else(missing_trailer)?;
        let mut trailer = [0; thinpack_pack::TRAILER_LEN];
        file.seek(SeekFrom::Start(trailer_start))
            .and_then(|_| file.read_exact(&mut trailer))
            .map_err(file_error)?;
        let payload_len =
            thinpack_pack::trailer_payload_len(&trailer).ok_or_else(missing_trailer)?;
        if payload_len > trailer_start {
            return Err(format!("{}: truncated payload", artifact.display()));
        }
        let manifest = thinpack_pack::read_manifest_from_executable(artifact)
            .map_err(|error| format!("{}: {error}", artifact.display()))?
            .ok_or_else(missing_trailer)?;
        Ok(Self {
            files: manifest.files.len() as u64,
            capabilities: manifest.capabilities.len() as u64,
            payload_bytes: payload_len,
        })
    }
}

fn verify_compile(fixture: &Path, artifact: &Path, name: &str, source: &str) -> Result<(), String> {
    let source = fixture.join(source);
    let expected = source.with_extension("js");
    let output_dir = artifact_root().join(format!("{name}-compile"));
    if output_dir.exists() {
        fs::remove_dir_all(&output_dir)
            .map_err(|error| format!("{}: {error}", output_dir.display()))?;
    }
    let output = Command::new(artifact)
        .args(["--pretty", "false", "--target", "ES2020", "--outDir"])
        .arg(&output_dir)
        .arg(&source)
        .output()
        .map_err(|error| format!("cannot run {}: {error}", artifact.display()))?;
    if !output.status.success() {
        return Err(format!(
            "{} did not compile {} ({}):\n{}{}",
            artifact.display(),
            source.display(),
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let emitted = output_dir.join(
        expected
            .file_name()
            .ok_or_else(|| format!("{}: no file name", expected.display()))?,
    );
    let expected =
        fs::read(&expected).map_err(|error| format!("{}: {error}", expected.display()))?;
    let actual = fs::read(&emitted).map_err(|error| format!("{}: {error}", emitted.display()))?;
    if actual != expected {
        return Err(format!(
            "{} compiled {} to:\n{}\nexpected:\n{}",
            artifact.display(),
            source.display(),
            String::from_utf8_lossy(&actual).trim_end(),
            String::from_utf8_lossy(&expected).trim_end()
        ));
    }
    Ok(())
}

fn verify(artifact: &Path, version: &str) -> Result<(), String> {
    let output = Command::new(artifact)
        .arg("--version")
        .output()
        .map_err(|error| format!("cannot run {}: {error}", artifact.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || !stdout.contains(version) {
        return Err(format!(
            "{} --version did not report {version} ({}):\nstdout: {}\nstderr: {}",
            artifact.display(),
            output.status,
            stdout.trim(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

#[derive(Clone, Deserialize, Serialize)]
struct Record {
    package: String,
    version: String,
    bytes: u64,
    gzip_bytes: u64,
    payload_bytes: u64,
    files: u64,
    capabilities: u64,
}

#[derive(Deserialize, Serialize)]
struct Baseline {
    target: String,
    backend: String,
    profile: String,
    apps: BTreeMap<String, Record>,
}

impl Baseline {
    /// Sizes from another target, backend or profile are not comparable; the gate says so
    /// instead of showing a delta that means nothing.
    fn matches(&self, host: &str) -> bool {
        self.target == host && self.backend == BACKEND && self.profile == PROFILE
    }
}

fn read_baseline(path: &Path) -> Result<Baseline, String> {
    let text = fs::read_to_string(path).map_err(|error| {
        format!(
            "{}: {error}\nrecord the current sizes with `cargo xtask apps --write-baseline`",
            path.display()
        )
    })?;
    toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
}

fn write_baseline(
    path: &Path,
    host: &str,
    measurements: &[(&'static App, Record)],
) -> Result<(), String> {
    let baseline = Baseline {
        target: host.to_owned(),
        backend: BACKEND.to_owned(),
        profile: PROFILE.to_owned(),
        apps: measurements
            .iter()
            .map(|(app, record)| ((*app.name).to_owned(), record.clone()))
            .collect(),
    };
    let body = toml::to_string(&baseline)
        .map_err(|error| format!("cannot encode the baseline: {error}"))?;
    fs::write(path, format!("{BASELINE_HEADER}{body}"))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    println!(
        "recorded {} apps in {}",
        measurements.len(),
        repo_relative(path).display()
    );
    Ok(())
}

fn compare(
    baseline: &Baseline,
    host: &str,
    measurements: &[(&'static App, Record)],
) -> Vec<String> {
    if !baseline.matches(host) {
        return vec![format!(
            "baseline is {BACKEND} {PROFILE} on {}; this run measured {BACKEND} {PROFILE} on {host}. \
             Re-record it on the reference runner",
            baseline.target
        )];
    }

    let mut regressions = Vec::new();
    for (app, record) in measurements {
        let Some(expected) = baseline.apps.get(app.name) else {
            regressions.push(format!(
                "{}: not in the baseline; run `cargo xtask apps --write-baseline`",
                app.name
            ));
            continue;
        };
        if expected.version != record.version {
            regressions.push(format!(
                "{}: fixture moved from {} to {}; re-record the baseline",
                app.name, expected.version, record.version
            ));
            continue;
        }
        growth(
            app.name,
            "artifact",
            record.bytes,
            expected.bytes,
            &mut regressions,
        );
        growth(
            app.name,
            "gzip",
            record.gzip_bytes,
            expected.gzip_bytes,
            &mut regressions,
        );
    }
    regressions
}

fn growth(app: &str, what: &str, measured: u64, baseline: u64, regressions: &mut Vec<String>) {
    let limit = baseline + baseline * MAX_GROWTH_PERCENT / 100;
    if measured > limit {
        regressions.push(format!(
            "{app}: {what} is {:.2} MiB, {:.1}% over the baseline {:.2} MiB (limit {MAX_GROWTH_PERCENT}%)",
            mib(measured),
            percent(measured, baseline),
            mib(baseline)
        ));
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "measured artifacts stay far below 2^53 bytes, where `u64` → `f64` is exact"
)]
fn percent(measured: u64, baseline: u64) -> f64 {
    (measured as f64 - baseline as f64) / baseline as f64 * 100.0
}

/// A path below the checkout is reported relative to it: the absolute CI prefix is noise.
fn repo_relative(path: &Path) -> &Path {
    path.strip_prefix(crate::repo_root()).unwrap_or(path)
}

fn report(
    config: &Config,
    host: &str,
    measurements: &[(&'static App, Record)],
    hello: Option<&Record>,
    baseline: Option<&Baseline>,
    regressions: &[String],
) -> String {
    let mut markdown = String::from("### Packed app artifacts\n\n");
    let _ = write!(markdown, "{BACKEND} backend, {PROFILE} profile, `{host}`");
    if !config.write_baseline {
        let _ = write!(
            markdown,
            ", baseline `{}`",
            repo_relative(&config.baseline).display()
        );
    }
    markdown.push_str(
        "\n\n| App | Version | Artifact | gzip | Payload | Files | Caps | vs baseline |\n\
         | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    let rows = hello
        .into_iter()
        .map(|record| ("console.log('hello')", record))
        .chain(measurements.iter().map(|(app, record)| (app.name, record)));
    for (name, record) in rows {
        let delta = baseline
            .and_then(|baseline| baseline.apps.get(name))
            .map_or_else(
                || "—".to_owned(),
                |expected| format!("{:+.1}%", percent(record.bytes, expected.bytes)),
            );
        let _ = writeln!(
            markdown,
            "| `{}` | {} | {:.2} MiB ({} B) | {:.2} MiB ({} B) | {:.2} MiB ({} B) | {} | {} | {delta} |",
            name,
            record.version,
            mib(record.bytes),
            record.bytes,
            mib(record.gzip_bytes),
            record.gzip_bytes,
            mib(record.payload_bytes),
            record.payload_bytes,
            record.files,
            record.capabilities
        );
    }
    if !regressions.is_empty() {
        markdown.push_str("\n**Size regression:**\n");
        for regression in regressions {
            let _ = writeln!(markdown, "\n- {regression}");
        }
    }
    markdown
}

fn append_summary(path: &Path, markdown: &str) -> Result<(), String> {
    use std::io::Write as _;

    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    file.write_all(markdown.as_bytes())
        .map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{APPS, App, Baseline, PackSummary, Record, compare};

    const HOST: &str = "x86_64-unknown-linux-gnu";

    fn record(version: &str, bytes: u64, gzip_bytes: u64) -> Record {
        Record {
            package: APPS[0].package.to_owned(),
            version: version.to_owned(),
            bytes,
            gzip_bytes,
            payload_bytes: 0,
            files: 0,
            capabilities: 0,
        }
    }

    fn baseline(app: &App, record: Record) -> Baseline {
        Baseline {
            target: HOST.to_owned(),
            backend: "quickjs".to_owned(),
            profile: "small".to_owned(),
            apps: [(app.name.to_owned(), record)].into(),
        }
    }

    #[test]
    fn hello_shares_the_app_table_without_a_baseline_delta() {
        let config = super::parse(&[]).unwrap();
        let app = &APPS[0];
        let measurements = [(app, record("1.0.0", 100, 50))];
        let hello = record("—", 90, 40);
        let baseline = baseline(app, record("1.0.0", 100, 50));
        let output = super::report(
            &config,
            HOST,
            &measurements,
            Some(&hello),
            Some(&baseline),
            &[],
        );
        let rows: Vec<_> = output
            .lines()
            .filter(|line| line.starts_with("| `"))
            .collect();
        assert_eq!(rows.len(), 2);
        assert!(rows[0].starts_with("| `console.log('hello')` | — |"));
        assert!(rows[0].ends_with("| — |"));
        assert!(rows[1].starts_with("| `tsc` | 1.0.0 |"));
        assert!(rows[1].ends_with("| +0.0% |"));
    }

    #[test]
    fn reads_the_summary_from_a_payload() {
        let manifest = thinpack_pack::Manifest {
            entry: "/app/main.js".to_owned(),
            capabilities: vec!["assert".to_owned(), "fs".to_owned()],
            conditions: Vec::new(),
            template: thinpack_pack::Template {
                version: "1.0.0".to_owned(),
                backend: thinpack_pack::Backend::QuickJs,
                capabilities_hash: 0,
            },
            files: vec![thinpack_pack::FileRecord {
                path: "/app/main.js".to_owned(),
                offset: 0,
                length: 0,
            }],
            formats: Vec::new(),
            assets: Vec::new(),
        };
        let payload = thinpack_pack::assemble(
            &manifest,
            b"intentionally invalid Brotli",
            thinpack_pack::Compression::ChunkedBrotli,
        )
        .expect("assemble");
        let binary = thinpack_pack::append_to_binary(b"", &payload).expect("append");
        let path =
            std::env::temp_dir().join(format!("thinpack-apps-summary-{}", std::process::id()));
        fs::write(&path, binary).expect("write the artifact");

        let summary = PackSummary::read(&path).expect("summary");
        assert_eq!(summary.files, 1);
        assert_eq!(summary.capabilities, 2);
        assert_eq!(summary.payload_bytes, payload.len() as u64);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn rejects_a_file_without_a_trailer() {
        let path =
            std::env::temp_dir().join(format!("thinpack-apps-no-trailer-{}", std::process::id()));
        fs::write(&path, b"not a packed executable").expect("write the file");
        let Err(error) = PackSummary::read(&path) else {
            panic!("file without a trailer was accepted");
        };
        assert!(error.contains("no thinpack trailer"), "{error}");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn gate_allows_exactly_one_percent_growth() {
        let app = &APPS[0];
        let baseline = baseline(app, record("1.0.0", 1_000, 1_000));

        assert_eq!(
            compare(&baseline, HOST, &[(app, record("1.0.0", 1_010, 1_010))]),
            Vec::<String>::new()
        );
        assert_eq!(
            compare(&baseline, HOST, &[(app, record("1.0.0", 1_011, 1_010))]).len(),
            1
        );
    }

    #[test]
    fn gate_rejects_a_moved_fixture() {
        let app = &APPS[0];
        let baseline = baseline(app, record("1.0.0", 1_000, 1_000));

        let regressions = compare(&baseline, HOST, &[(app, record("1.1.0", 1_000, 1_000))]);
        assert_eq!(regressions.len(), 1);
        assert!(regressions[0].contains("fixture moved"));
    }

    #[test]
    fn gate_rejects_another_environment() {
        let app = &APPS[0];
        let baseline = baseline(app, record("1.0.0", 1_000, 1_000));

        let regressions = compare(
            &baseline,
            "aarch64-apple-darwin",
            &[(app, record("1.0.0", 1_000, 1_000))],
        );
        assert_eq!(regressions.len(), 1);
        assert!(regressions[0].contains("aarch64-apple-darwin"));
    }
}
