use std::io::Write as _;

use clap::Parser;
use tempfile::NamedTempFile;

use super::baseline::{Baseline, Record, compare};
use super::report::report;
use super::{APPS, App, Args, Config, PackSummary, measure_artifact};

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
    let config = parse(&[]).unwrap();
    let app = &APPS[0];
    let measurements = [(app, record("1.0.0", 100, 50))];
    let hello = record("—", 90, 40);
    let baseline = baseline(app, record("1.0.0", 100, 50));
    let output = report(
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
