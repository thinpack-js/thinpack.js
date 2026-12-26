use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;

use clap::Parser;
use tempfile::NamedTempFile;

use super::baseline::{AppMeasurement, Baseline, Record, compare, read_baseline, write_baseline};
use super::report::report;
use super::{APPS, App, Args, Config, PackMode, PackSummary, measure_artifact, pack_command};

const HOST: &str = "x86_64-unknown-linux-gnu";

#[derive(Parser)]
struct Harness {
    #[command(flatten)]
    args: Args,
}

fn parse(args: &[&str]) -> Result<Config, clap::Error> {
    Harness::try_parse_from(std::iter::once("apps").chain(args.iter().copied()))
        .map(|harness| Config::from_args(harness.args))
}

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

fn measurement(default: Record, max: Record) -> AppMeasurement {
    AppMeasurement { default, max }
}

fn baseline(app: &App, max: Record, default: Option<Record>) -> Baseline {
    Baseline {
        target: HOST.to_owned(),
        backend: "quickjs".to_owned(),
        profile: "small".to_owned(),
        apps: [(app.name.to_owned(), max)].into(),
        default_apps: default
            .into_iter()
            .map(|r| (app.name.to_owned(), r))
            .collect::<BTreeMap<_, _>>(),
    }
}

#[test]
fn report_separates_default_and_max_compression_tables() {
    let config = parse(&[]).unwrap();
    let app = &APPS[0];
    let measurements = [(
        app,
        measurement(record("1.0.0", 200, 120), record("1.0.0", 100, 50)),
    )];
    let hello = measurement(record("—", 90, 40), record("—", 88, 39));
    let base = baseline(
        app,
        record("1.0.0", 100, 50),
        Some(record("1.0.0", 200, 120)),
    );
    let output = report(&config, HOST, &measurements, Some(&hello), Some(&base), &[]);
    assert!(output.contains("Default (`thinpack pack`: `balanced` compression + `--precompile`)"));
    assert!(output.contains("Size-optimized (`thinpack pack --compression max`"));
    let rows: Vec<_> = output
        .lines()
        .filter(|line| line.starts_with("| `"))
        .collect();
    assert_eq!(rows.len(), 4);
    assert!(rows[0].starts_with("| `console.log('hello')` | — |"));
    assert!(rows[0].ends_with("| — |"));
    assert!(rows[1].starts_with("| `tsc` | 1.0.0 |"));
    assert!(rows[1].ends_with("| +0.0% |"));
    assert!(rows[2].starts_with("| `console.log('hello')` | — |"));
    assert!(rows[2].ends_with("| — |"));
    assert!(rows[3].starts_with("| `tsc` | 1.0.0 |"));
    assert!(rows[3].ends_with("| +0.0% |"));
}

#[test]
fn pack_command_omits_compression_flag_for_default_and_sets_max_for_max_mode() {
    let default_cmd = pack_command(
        Path::new("thinpack"),
        Path::new("."),
        Path::new("entry.js"),
        Path::new("out"),
        &[],
        PackMode::Default,
    );
    let default_args: Vec<_> = default_cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(default_args, ["pack", "entry.js", "-o", "out"]);

    let max_cmd = pack_command(
        Path::new("thinpack"),
        Path::new("."),
        Path::new("entry.js"),
        Path::new("out-max"),
        &[],
        PackMode::MaxCompression,
    );
    let max_args: Vec<_> = max_cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        max_args,
        ["pack", "entry.js", "-o", "out-max", "--compression", "max"]
    );
}

#[test]
fn reads_committed_baseline_and_round_trips_both_modes() {
    let committed = read_baseline(&crate::repo_root().join("tests/apps/baseline.toml"))
        .expect("committed tests/apps/baseline.toml parses cleanly");
    assert!(!committed.apps.is_empty());

    let temp = NamedTempFile::new().expect("create temp baseline");
    let app = &APPS[0];
    let measurements = [(
        app,
        measurement(
            record("5.9.3", 9_689_108, 6_000_000),
            record("5.9.3", 5_235_252, 3_369_736),
        ),
    )];
    write_baseline(temp.path(), HOST, &measurements).expect("write baseline");
    let reloaded = read_baseline(temp.path()).expect("read back baseline");
    assert_eq!(reloaded.apps["tsc"].bytes, 5_235_252);
    assert_eq!(reloaded.default_apps["tsc"].bytes, 9_689_108);
}

#[test]
fn reads_the_summary_and_measures_a_payload() {
    let manifest = thinpack_pack::Manifest {
        entry: "/__thinpack__/main.js".to_owned(),
        capabilities: vec!["assert".to_owned(), "fs".to_owned()],
        conditions: Vec::new(),
        template: thinpack_pack::Template {
            version: "1.0.0".to_owned(),
            backend: thinpack_pack::Backend::QuickJs,
            capabilities_hash: 0,
        },
        files: vec![thinpack_pack::FileRecord {
            path: "/__thinpack__/main.js".to_owned(),
            offset: 0,
            length: 0,
        }],
        formats: Vec::new(),
        assets: Vec::new(),
        symlinks: Vec::new(),
        bytecode: Vec::new(),
        bytecode_cache: true,
    };
    let payload = thinpack_pack::assemble(
        &manifest,
        b"payload bytes",
        thinpack_pack::Compression::None,
    )
    .expect("assemble");
    let binary = thinpack_pack::append_to_binary(b"stub-runtime", &payload).expect("append");
    let mut temp = NamedTempFile::new().expect("create temp artifact");
    temp.write_all(&binary).expect("write the artifact");

    let summary = PackSummary::read(temp.path()).expect("summary");
    assert_eq!(summary.files, 1);
    assert_eq!(summary.capabilities, 2);
    assert_eq!(summary.payload_bytes, payload.len() as u64);

    let measured =
        measure_artifact(temp.path(), "pkg".to_owned(), "1.0.0".to_owned()).expect("measure");
    assert_eq!(measured.bytes, binary.len() as u64);
    assert!(measured.gzip_bytes > 0);
    assert_eq!(measured.payload_bytes, payload.len() as u64);
    assert_eq!(measured.files, 1);
    assert_eq!(measured.capabilities, 2);
}

#[test]
fn rejects_a_file_without_a_trailer() {
    let mut temp = NamedTempFile::new().expect("create temp file");
    temp.write_all(b"not a packed executable")
        .expect("write the file");
    let error = PackSummary::read(temp.path())
        .err()
        .expect("file without a trailer was accepted")
        .to_string();
    assert!(error.contains("no thinpack trailer"), "{error}");
}

#[test]
fn cli_rejects_write_baseline_with_only_and_unknown_app() {
    assert!(parse(&["--write-baseline", "--only", "tsc"]).is_err());
    assert!(parse(&["--only", "unknown-app"]).is_err());
}

#[test]
fn gate_allows_exactly_one_percent_growth() {
    let app = &APPS[0];
    let base = baseline(
        app,
        record("1.0.0", 1_000, 1_000),
        Some(record("1.0.0", 2_000, 2_000)),
    );

    assert_eq!(
        compare(
            &base,
            HOST,
            &[(
                app,
                measurement(record("1.0.0", 2_020, 2_020), record("1.0.0", 1_010, 1_010))
            )]
        ),
        Vec::<String>::new()
    );
    let max_reg = compare(
        &base,
        HOST,
        &[(
            app,
            measurement(record("1.0.0", 2_000, 2_000), record("1.0.0", 1_011, 1_010)),
        )],
    );
    assert_eq!(max_reg.len(), 1);
    assert!(max_reg[0].contains("--compression max"));

    let default_reg = compare(
        &base,
        HOST,
        &[(
            app,
            measurement(record("1.0.0", 2_021, 2_000), record("1.0.0", 1_000, 1_000)),
        )],
    );
    assert_eq!(default_reg.len(), 1);
    assert!(default_reg[0].contains("default"));

    // Legacy baseline without `default_apps` still gates `--compression max` cleanly.
    let legacy = baseline(app, record("1.0.0", 1_000, 1_000), None);
    assert_eq!(
        compare(
            &legacy,
            HOST,
            &[(
                app,
                measurement(record("1.0.0", 9_999, 9_999), record("1.0.0", 1_000, 1_000))
            )]
        ),
        Vec::<String>::new()
    );
}

#[test]
fn gate_rejects_a_moved_fixture() {
    let app = &APPS[0];
    let base = baseline(app, record("1.0.0", 1_000, 1_000), None);

    let regressions = compare(
        &base,
        HOST,
        &[(
            app,
            measurement(record("1.1.0", 2_000, 2_000), record("1.1.0", 1_000, 1_000)),
        )],
    );
    assert_eq!(regressions.len(), 1);
    assert!(regressions[0].contains("fixture moved"));
}

#[test]
fn gate_rejects_another_environment() {
    let app = &APPS[0];
    let base = baseline(app, record("1.0.0", 1_000, 1_000), None);

    let regressions = compare(
        &base,
        "aarch64-apple-darwin",
        &[(
            app,
            measurement(record("1.0.0", 2_000, 2_000), record("1.0.0", 1_000, 1_000)),
        )],
    );
    assert_eq!(regressions.len(), 1);
    assert!(regressions[0].contains("aarch64-apple-darwin"));
}
