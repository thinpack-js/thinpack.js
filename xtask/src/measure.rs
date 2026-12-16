//! Measurement helpers shared by the size commands: the transfer size of an artifact and
//! the unit its report prints.

use std::fs::File;
use std::io;
use std::path::Path;

use anyhow::{Context as _, Result};
use flate2::Compression;
use flate2::write::GzEncoder;

struct CountingWriter(u64);

impl io::Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The transfer size of `reader` at maximum gzip compression without buffering the output.
pub(crate) fn gzip_size_reader(mut reader: impl io::Read) -> io::Result<u64> {
    let mut encoder = GzEncoder::new(CountingWriter(0), Compression::best());
    io::copy(&mut reader, &mut encoder)?;
    Ok(encoder.finish()?.0)
}

/// The artifact's transfer size at maximum gzip compression.
pub(crate) fn gzip_size(binary: &Path) -> Result<u64> {
    let file = File::open(binary).with_context(|| binary.display().to_string())?;
    gzip_size_reader(file).with_context(|| binary.display().to_string())
}

#[expect(
    clippy::cast_precision_loss,
    reason = "measured artifacts stay far below 2^53 bytes, where `u64` → `f64` is exact"
)]
pub(crate) fn mib(bytes: u64) -> f64 {
    bytes as f64 / 1_048_576.0
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use flate2::Compression;
    use flate2::write::GzEncoder;

    use super::*;

    #[test]
    fn counting_writer_matches_buffered_gzip_length() {
        let input = b"thinpack transfer size measurement ".repeat(1024);
        let mut expected = GzEncoder::new(Vec::new(), Compression::best());
        io::Write::write_all(&mut expected, &input).unwrap();
        let expected_len = expected.finish().unwrap().len() as u64;

        let measured = gzip_size_reader(Cursor::new(&input)).unwrap();
        assert_eq!(measured, expected_len);
    }
}
