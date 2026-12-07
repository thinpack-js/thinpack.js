//! Measurement helpers shared by the size commands: the transfer size of an artifact and
//! the unit its report prints.

use std::fs::File;
use std::io;
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;

/// The artifact's transfer size at maximum gzip compression.
pub(crate) fn gzip_size(binary: &Path) -> Result<u64, String> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::best());
    let error = |error| format!("{}: {error}", binary.display());
    let mut file = File::open(binary).map_err(error)?;
    io::copy(&mut file, &mut encoder).map_err(error)?;
    let compressed = encoder.finish().map_err(error)?;
    Ok(compressed.len() as u64)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "measured artifacts stay far below 2^53 bytes, where `u64` → `f64` is exact"
)]
pub(crate) fn mib(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}
