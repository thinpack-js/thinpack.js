use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::measure::mib;

use super::App;

/// Compare the shipped size-oriented `QuickJS` build against the existing small-profile budget.
pub(super) const BACKEND: &str = thinpack_pack::Backend::QuickJs.name();
pub(super) const PROFILE: &str = "small";

/// Growth allowed before the gate fails. Sizes are reproducible for a fixed input, but the
/// runner image updates under a pinned commit; one percent separates that noise from a real
/// regression.
const MAX_GROWTH_PERCENT: u64 = 1;

const BASELINE_HEADER: &str = "\
# Artifact sizes of the apps in the README, recorded by `cargo xtask apps --write-baseline`.
# The Size workflow fails when an artifact exceeds the recorded size by more than 1 percent;
# re-record after an intentional change and review the diff.
";

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Record {
    pub package: String,
    pub version: String,
    pub bytes: u64,
    pub gzip_bytes: u64,
    pub payload_bytes: u64,
    pub files: u64,
    pub capabilities: u64,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Baseline {
    pub target: String,
    pub backend: String,
    pub profile: String,
    pub apps: BTreeMap<String, Record>,
}

impl Baseline {
    /// Sizes from another target, backend or profile are not comparable; the gate says so
    /// instead of showing a delta that means nothing.
    pub(super) fn matches(&self, host: &str) -> bool {
        self.target == host && self.backend == BACKEND && self.profile == PROFILE
    }
}

pub(super) fn read_baseline(path: &Path) -> Result<Baseline> {
    let text = fs::read_to_string(path).with_context(|| {
        format!(
            "{} (record the current sizes with `cargo xtask apps --write-baseline`)",
            path.display()
        )
    })?;
    toml::from_str(&text).with_context(|| path.display().to_string())
}

pub(super) fn write_baseline(
    path: &Path,
    host: &str,
    measurements: &[(&'static App, Record)],
) -> Result<()> {
    let baseline = Baseline {
        target: host.to_owned(),
        backend: BACKEND.to_owned(),
        profile: PROFILE.to_owned(),
        apps: measurements
            .iter()
            .map(|(app, record)| ((*app.name).to_owned(), record.clone()))
            .collect(),
    };
    let body = toml::to_string(&baseline).context("cannot encode the baseline")?;
    fs::write(path, format!("{BASELINE_HEADER}{body}"))
        .with_context(|| path.display().to_string())?;
    println!(
        "recorded {} apps in {}",
        measurements.len(),
        repo_relative(path).display()
    );
    Ok(())
}

pub(super) fn compare(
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
pub(super) fn percent(measured: u64, baseline: u64) -> f64 {
    (measured as f64 - baseline as f64) / baseline as f64 * 100.0
}

/// A path below the checkout is reported relative to it: the absolute CI prefix is noise.
pub(super) fn repo_relative(path: &Path) -> &Path {
    path.strip_prefix(crate::repo_root()).unwrap_or(path)
}
