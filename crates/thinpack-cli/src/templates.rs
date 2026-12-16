use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use thinpack_pack::Backend;

#[derive(Debug, Deserialize, Serialize)]
pub(crate) struct TemplateMetadata {
    len: u64,
    modified: u128,
    template_api: String,
    version: String,
    backend: String,
    capabilities_hash: u64,
    capabilities: Vec<String>,
}

impl TemplateMetadata {
    pub(crate) fn new(binary: &Path, info: &TemplateInfo) -> Result<Self> {
        let (len, modified) = Self::stamp(binary)?;
        Ok(Self {
            len,
            modified,
            template_api: thinpack_pack::TEMPLATE_API.to_owned(),
            version: info.version.clone(),
            backend: info.backend.name().to_owned(),
            capabilities_hash: info.capabilities_hash,
            capabilities: info.capabilities.clone(),
        })
    }

    fn stamp(binary: &Path) -> Result<(u64, u128)> {
        let metadata = binary.metadata()?;
        let modified = metadata.modified()?.duration_since(UNIX_EPOCH)?.as_nanos();
        Ok((metadata.len(), modified))
    }

    fn read(binary: &Path) -> Option<TemplateInfo> {
        let bytes = fs::read(binary.with_file_name("meta.json")).ok()?;
        let meta: Self = serde_json::from_slice(&bytes).ok()?;
        if meta.template_api != thinpack_pack::TEMPLATE_API
            || (meta.len, meta.modified) != Self::stamp(binary).ok()?
        {
            return None;
        }
        Some(TemplateInfo {
            version: meta.version,
            backend: Backend::parse(&meta.backend)?,
            capabilities_hash: meta.capabilities_hash,
            capabilities: meta.capabilities,
        })
    }

    pub(crate) fn write(&self, binary: &Path) -> Result<()> {
        let path = binary.with_file_name("meta.json");
        let mut staging = tempfile::NamedTempFile::new_in(
            path.parent()
                .expect("cached runtime has a parent directory"),
        )?;
        serde_json::to_writer(&mut staging, self)?;
        staging.persist(path)?;
        Ok(())
    }
}

pub(crate) fn inspect_cached(
    binary: &Path,
    expected: Option<&TemplateInfo>,
) -> Result<TemplateInfo> {
    if let Some(info) = TemplateMetadata::read(binary)
        && expected.is_none_or(|expected| info == *expected)
    {
        return Ok(info);
    }
    let info = inspect(binary)?;
    if expected.is_none_or(|expected| info == *expected)
        && let Ok(meta) = TemplateMetadata::new(binary, &info)
    {
        let _ = meta.write(binary);
    }
    Ok(info)
}

/// The name of a standalone linked runtime in the selected-runtime cache.
pub(crate) fn runtime_binary() -> String {
    format!("thinpack-rt{}", std::env::consts::EXE_SUFFIX)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TemplateInfo {
    pub version: String,
    pub backend: Backend,
    pub capabilities_hash: u64,
    pub capabilities: Vec<String>,
}

impl TemplateInfo {
    pub(crate) fn matches_target(&self, target: &thinpack_pack::Template) -> bool {
        self.version == target.version
            && self.backend == target.backend
            && self.capabilities_hash == target.capabilities_hash
    }
}

pub(crate) struct ResolvedTemplate {
    pub path: PathBuf,
    pub info: TemplateInfo,
}

pub(crate) fn inspect(binary: &Path) -> Result<TemplateInfo> {
    let info = run(binary, "--template-info")?;
    let mut version = None;
    let mut backend = None;
    let mut template_api = None;
    let mut capabilities_hash = None;
    for line in info.lines() {
        let Some((key, value)) = line.split_once(' ') else {
            continue;
        };
        match key {
            "version" => version = Some(value.to_owned()),
            "backend" => {
                backend = Some(Backend::parse(value).ok_or_else(|| {
                    anyhow!("{} reports unknown backend `{value}`", binary.display())
                })?);
            }
            "template-api" => template_api = Some(value),
            "capabilities-hash" => {
                capabilities_hash = Some(
                    u64::from_str_radix(value.trim_start_matches("0x"), 16)
                        .context("template capabilities-hash")?,
                );
            }
            _ => {}
        }
    }

    if template_api != Some(thinpack_pack::TEMPLATE_API) {
        bail!(
            "{} reports template API {}; expected {}. Use a runtime from a matching release.",
            binary.display(),
            template_api.unwrap_or("(unreported)"),
            thinpack_pack::TEMPLATE_API,
        );
    }

    let capabilities = run(binary, "--capabilities")?
        .lines()
        .filter_map(|line| line.strip_prefix("module "))
        .map(str::to_owned)
        .collect();

    Ok(TemplateInfo {
        version: version.ok_or_else(|| anyhow!("template reported no version"))?,
        backend: backend.ok_or_else(|| anyhow!("template reported no backend"))?,
        capabilities_hash: capabilities_hash
            .ok_or_else(|| anyhow!("template reported no capabilities hash"))?,
        capabilities,
    })
}

fn run(binary: &Path, argument: &str) -> Result<String> {
    let output = Command::new(binary)
        .arg(argument)
        .output()
        .with_context(|| binary.display().to_string())?;
    if !output.status.success() {
        bail!(
            "{} {argument} failed: {}",
            binary.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    String::from_utf8(output.stdout)
        .map_err(|_| anyhow!("{} {argument}: output is not UTF-8", binary.display()))
}
