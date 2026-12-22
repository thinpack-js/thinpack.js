//! ELF `.gnu.version_r` inspection for measuring the glibc floor of Linux GNU distributions.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use object::read::elf::{ElfFile, FileHeader};

use super::{CLI, Config, HOST_DIR, KIT_DIR};

const KIT_GLIBC_FLOOR: (u32, u32, u32) = (2, 36, 0);

pub(super) fn glibc_floor(
    config: &Config,
    stage: &Path,
    files: &[PathBuf],
) -> Result<Option<String>> {
    if !config.target.ends_with("-linux-gnu") {
        return Ok(None);
    }
    let mut binaries = vec![PathBuf::from(config.file_name(CLI, true))];
    binaries.extend(
        files
            .iter()
            .filter(|file| {
                file.starts_with(Path::new(HOST_DIR).join("bin"))
                    || file.starts_with(Path::new(HOST_DIR).join("lib"))
                    || file.starts_with(Path::new(KIT_DIR).join("lib"))
            })
            .cloned(),
    );

    let mut floor = (0, 0, 0);
    for binary in binaries {
        let binary = stage.join(binary);
        let required = glibc_requirement(&binary)
            .with_context(|| format!("cannot measure the glibc floor of {}", binary.display()))?
            .ok_or_else(|| {
                anyhow!(
                    "{}: ELF .gnu.version_r reports no GLIBC_ version requirement; the glibc floor is unknown",
                    binary.display()
                )
            })?;
        floor = floor.max(required);
    }
    if floor > KIT_GLIBC_FLOOR {
        bail!(
            "the link kit distribution needs glibc {}, above the tested floor {}",
            version_text(floor),
            version_text(KIT_GLIBC_FLOOR)
        );
    }
    Ok(Some(version_text(KIT_GLIBC_FLOOR)))
}

/// Reads the highest `GLIBC_<major>.<minor>[.<patch>]` version referenced in an ELF binary's
/// `SHT_GNU_VERNEED` (`.gnu.version_r`) section.
pub(super) fn glibc_requirement(binary: &Path) -> Result<Option<(u32, u32, u32)>> {
    let bytes = fs::read(binary).with_context(|| binary.display().to_string())?;
    glibc_requirement_from_bytes(&bytes)
}

pub(super) fn glibc_requirement_from_bytes(bytes: &[u8]) -> Result<Option<(u32, u32, u32)>> {
    match object::File::parse(bytes)? {
        object::File::Elf64(elf) => max_glibc_version(&elf),
        object::File::Elf32(elf) => max_glibc_version(&elf),
        _ => bail!("binary is not an ELF object"),
    }
}

fn max_glibc_version<Elf: FileHeader>(elf: &ElfFile<'_, Elf>) -> Result<Option<(u32, u32, u32)>> {
    let endian = elf.endian();
    let data = elf.data();
    let sections = elf.elf_section_table();
    let Some((mut verneeds, link)) = sections.gnu_verneed(endian, data)? else {
        return Ok(None);
    };
    let strings = sections.strings(endian, data, link)?;
    let mut max = None;
    while let Some((_, mut vernauxs)) = verneeds.next()? {
        while let Some(vernaux) = vernauxs.next()? {
            let name = vernaux.name(endian, strings)?;
            if let Ok(name) = std::str::from_utf8(name)
                && let Some(version) = parse_glibc_requirement(name)
            {
                max = max.max(Some(version));
            }
        }
    }
    Ok(max)
}

/// Parses a `GLIBC_<major>.<minor>[.<patch>]` version symbol name. `GLIBC_PRIVATE` and
/// `GLIBCXX_*` return `None`.
pub(super) fn parse_glibc_requirement(name: &str) -> Option<(u32, u32, u32)> {
    name.strip_prefix("GLIBC_").and_then(parse_version)
}

pub(super) fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next().map_or(Some(0), |patch| patch.parse().ok())?;
    parts.next().is_none().then_some((major, minor, patch))
}

/// `2.39` for a release, `2.2.5` for the components glibc still names that way.
pub(super) fn version_text((major, minor, patch): (u32, u32, u32)) -> String {
    if patch == 0 {
        format!("{major}.{minor}")
    } else {
        format!("{major}.{minor}.{patch}")
    }
}
