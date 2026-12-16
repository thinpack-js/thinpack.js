//! Cargo build locations, subprocess helpers, and fingerprints shared by the xtask commands.

use std::fmt::Write as _;
#[cfg(test)]
use std::fs::File;
#[cfg(test)]
use std::io::Read as _;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context as _, Result, anyhow, bail};
#[cfg(test)]
use sha2::{Digest as _, Sha256};

#[cfg(test)]
const HASH_CHUNK_LEN: usize = 64 * 1024;

/// Cargo's target directory for this workspace. `CARGO_TARGET_DIR` wins because it is
/// the documented way to build without the checked-in `target` symlink.
pub(crate) fn target_root() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(|| crate::repo_root().join("target"), PathBuf::from)
}

pub(crate) fn host_triple() -> Result<String> {
    let text = run_output(Command::new("rustc").arg("-vV"), "rustc -vV")?;
    text.lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("rustc -vV printed no host line"))
}

pub(crate) fn run_status(command: &mut Command, label: &str) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("cannot run {label}"))?;
    if !status.success() {
        bail!("{label} failed ({status})");
    }
    Ok(())
}

pub(crate) fn run_output(command: &mut Command, label: &str) -> Result<String> {
    let output = command
        .output()
        .with_context(|| format!("cannot run {label}"))?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let details = match (stdout.trim(), stderr.trim()) {
            ("", "") => String::new(),
            (out, "") => format!(":\n{out}"),
            ("", err) => format!(":\n{err}"),
            (out, err) => format!(":\n{out}\n{err}"),
        };
        bail!("{label} failed ({}){details}", output.status);
    }
    String::from_utf8(output.stdout).with_context(|| format!("{label}: output is not UTF-8"))
}

#[cfg(test)]
pub(crate) fn sha256_file(path: &std::path::Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| path.display().to_string())?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; HASH_CHUNK_LEN];
    loop {
        let read = file
            .read(&mut buffer)
            .with_context(|| path.display().to_string())?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format_sha256(&hasher.finalize()))
}

pub(crate) fn format_sha256(digest: &[u8]) -> String {
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Size-oriented flags for the release template build.
pub(crate) mod profile {
    /// C flags for templates: no unwind tables.
    pub(crate) const C_FLAGS: &str = "-Os -fno-asynchronous-unwind-tables -fno-unwind-tables";

    const UNWIND: &str = "-C force-unwind-tables=no";
    const PACK_RELATIVE_RELOCS: &str = "-C link-arg=-Wl,-z,pack-relative-relocs";

    #[must_use]
    pub(crate) fn append(existing: Option<String>, extra: &str) -> String {
        match existing {
            Some(existing) if !existing.trim().is_empty() => format!("{existing} {extra}"),
            _ => extra.to_owned(),
        }
    }

    /// `pack-relative-relocs` is `x86_64` GNU `ld` only, and a static musl `static-pie`
    /// needs musl >= 1.2.4 for `DT_RELR` startup relocation.
    #[must_use]
    pub(crate) fn rust_flags_for_target(target: &str) -> String {
        if target.contains("linux") && target.contains("x86_64") && !target.contains("musl") {
            format!("{UNWIND} {PACK_RELATIVE_RELOCS}")
        } else {
            UNWIND.to_owned()
        }
    }
}
