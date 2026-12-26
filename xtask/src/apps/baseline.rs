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
# `[apps.*]` tracks `thinpack pack --compression max` (solid Brotli, no pack-time `--precompile`);
# `[default_apps.*]` tracks default `thinpack pack` (`balanced` compression + `--precompile`).
# The Size workflow fails when an artifact exceeds the recorded size by more than 1 percent;
# re-record after an intentional change and review the diff.
";

#[derive(Clone)]
pub(super) struct AppMeasurement {
    pub default: Record,
    pub max: Record,
}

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
    /// `thinpack pack --compression max` records (solid Brotli, no pack-time `--precompile`).
    pub apps: BTreeMap<String, Record>,
    /// Default `thinpack pack` records (`balanced` compression + `--precompile`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_apps: BTreeMap<String, Record>,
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
    measurements: &[(&'static App, AppMeasurement)],
) -> Result<()> {
    let baseline = Baseline {
        target: host.to_owned(),
        backend: BACKEND.to_owned(),
        profile: PROFILE.to_owned(),
        apps: measurements
            .iter()
            .map(|(app, measurement)| ((*app.name).to_owned(), measurement.max.clone()))
            .collect(),
        default_apps: measurements
            .iter()
            .map(|(app, measurement)| ((*app.name).to_owned(), measurement.default.clone()))
            .collect(),
    };
    let body = toml::to_string(&baseline).context("cannot encode the baseline")?;
    fs::write(path, format!("{BASELINE_HEADER}{body}"))
        .with_context(|| path.display().to_string())?;
    println!(
        "recorded {} apps (default + --compression max) in {}",
        measurements.len(),
        repo_relative(path).display()
    );
    Ok(())
}

pub(super) fn compare(
    baseline: &Baseline,
    host: &str,
    measurements: &[(&'static App, AppMeasurement)],
) -> Vec<String> {
    if !baseline.matches(host) {
        return vec![format!(
            "baseline is {BACKEND} {PROFILE} on {}; this run measured {BACKEND} {PROFILE} on {host}. \
             Re-record it on the reference runner",
            baseline.target
        )];
    }

    let mut regressions = Vec::new();
    compare_table(
        &baseline.apps,
        "--compression max",
        measurements.iter().map(|(app, m)| (app.name, &m.max)),
        &mut regressions,
    );
    if !baseline.default_apps.is_empty() {
        compare_table(
            &baseline.default_apps,
            "default",
            measurements.iter().map(|(app, m)| (app.name, &m.default)),
            &mut regressions,
        );
    }
    regressions
}

fn compare_table<'a>(
    expected_apps: &BTreeMap<String, Record>,
    mode: &str,
    measurements: impl Iterator<Item = (&'static str, &'a Record)>,
    regressions: &mut Vec<String>,
) {
    for (name, record) in measurements {
        let Some(expected) = expected_apps.get(name) else {
            regressions.push(format!(
                "{name} ({mode}): not in the baseline; run `cargo xtask apps --write-baseline`"
            ));
            continue;
        };
        if expected.version != record.version {
            regressions.push(format!(
                "{name} ({mode}): fixture moved from {} to {}; re-record the baseline",
                expected.version, record.version
            ));
            continue;
        }
        growth(
            name,
            mode,
            "artifact",
            record.bytes,
            expected.bytes,
            regressions,
        );
        growth(
            name,
            mode,
            "gzip",
            record.gzip_bytes,
            expected.gzip_bytes,
            regressions,
        );
    }
}

fn growth(
    app: &str,
    mode: &str,
    what: &str,
    measured: u64,
    baseline: u64,
    regressions: &mut Vec<String>,
) {
    let limit = baseline + baseline * MAX_GROWTH_PERCENT / 100;
    if measured > limit {
        regressions.push(format!(
            "{app} ({mode}): {what} is {:.2} MiB, {:.1}% over the baseline {:.2} MiB (limit {MAX_GROWTH_PERCENT}%)",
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
