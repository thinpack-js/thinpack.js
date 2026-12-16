use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::Path;

use anyhow::{Context as _, Result};

use crate::measure::mib;

use super::baseline::{BACKEND, Baseline, PROFILE, Record, percent, repo_relative};
use super::{App, Config};

pub(super) fn report(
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

pub(super) fn append_summary(path: &Path, markdown: &str) -> Result<()> {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| path.display().to_string())?;
    file.write_all(markdown.as_bytes())
        .with_context(|| path.display().to_string())
}
