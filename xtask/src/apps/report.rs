use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result};

use crate::measure::mib;

use super::baseline::{AppMeasurement, BACKEND, Baseline, PROFILE, Record, percent, repo_relative};
use super::{App, Config};

pub(super) fn report(
    config: &Config,
    host: &str,
    measurements: &[(&'static App, AppMeasurement)],
    hello: Option<&AppMeasurement>,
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
    markdown.push_str("\n\n");

    write_table(
        &mut markdown,
        "Default (`thinpack pack`: `balanced` compression + `--precompile`)",
        hello.map(|m| &m.default),
        measurements.iter().map(|(app, m)| (app.name, &m.default)),
        baseline.and_then(|b| (!b.default_apps.is_empty()).then_some(&b.default_apps)),
    );
    markdown.push('\n');
    write_table(
        &mut markdown,
        "Size-optimized (`thinpack pack --compression max`: solid Brotli, no `--precompile`)",
        hello.map(|m| &m.max),
        measurements.iter().map(|(app, m)| (app.name, &m.max)),
        baseline.map(|b| &b.apps),
    );

    if !regressions.is_empty() {
        markdown.push_str("\n**Size regression:**\n");
        for regression in regressions {
            let _ = writeln!(markdown, "\n- {regression}");
        }
    }
    markdown
}

fn write_table<'a>(
    markdown: &mut String,
    heading: &str,
    hello: Option<&'a Record>,
    rows: impl Iterator<Item = (&'static str, &'a Record)>,
    baseline_apps: Option<&BTreeMap<String, Record>>,
) {
    let _ = writeln!(markdown, "#### {heading}\n");
    markdown.push_str(
        "| App | Version | Artifact | gzip | Payload | Files | Caps | vs baseline |\n\
         | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    let all_rows = hello
        .into_iter()
        .map(|record| ("console.log('hello')", record))
        .chain(rows);
    for (name, record) in all_rows {
        let delta = baseline_apps.and_then(|apps| apps.get(name)).map_or_else(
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
}

pub(super) fn append_summary(path: &Path, markdown: &str) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| path.display().to_string())?;
    file.write_all(markdown.as_bytes())
        .with_context(|| path.display().to_string())
}
