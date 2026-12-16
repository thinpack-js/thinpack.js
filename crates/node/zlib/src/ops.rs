use std::io::{Read, Write};

use brotli::BrotliDecompress;
use brotli::enc::backward_references::BrotliEncoderMode;
use brotli::enc::{BrotliCompress, BrotliEncoderParams};
use flate2::Compression;
use flate2::bufread::GzDecoder;
use flate2::read::{DeflateDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};
use thinpack_ops::{JsErrorBox, OpDecl, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_zlib_transform(),
    op_zlib_transform_async(),
    op_zlib_crc32(),
];

#[op2]
fn op_zlib_crc32(#[buffer] data: &[u8], value: u32) -> u32 {
    crc32(data, value)
}

fn crc32(data: &[u8], value: u32) -> u32 {
    let mut hasher = crc32fast::Hasher::new_with_initial(value);
    hasher.update(data);
    hasher.finalize()
}

#[op2]
#[buffer]
fn op_zlib_transform(
    #[string] format: &str,
    #[buffer] data: &[u8],
    #[smi] level: i32,
    #[smi] window: i32,
    #[smi] mode: i32,
) -> Result<Vec<u8>, JsErrorBox> {
    transform(format, data, level, window, mode)
}

#[op2(async(lazy))]
#[buffer]
async fn op_zlib_transform_async(
    #[string] format: String,
    #[buffer(copy)] data: Vec<u8>,
    #[smi] level: i32,
    #[smi] window: i32,
    #[smi] mode: i32,
) -> Result<Vec<u8>, JsErrorBox> {
    blocking(move || transform(&format, &data, level, window, mode)).await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, JsErrorBox> + Send + 'static,
) -> Result<T, JsErrorBox> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| zlib_error(std::io::Error::other(error)))?
}

fn transform(
    format: &str,
    data: &[u8],
    level: i32,
    window: i32,
    mode: i32,
) -> Result<Vec<u8>, JsErrorBox> {
    match format {
        "brotli" => brotli_compress(data, level, window, mode),
        "unbrotli" => brotli_decompress(data),
        "zstd" => zstd_compress(data, level),
        "unzstd" => zstd_decompress(data),
        "ungzip" => decompress("gzip", data),
        "inflate" => decompress("deflate", data),
        "inflate-raw" => decompress("deflate-raw", data),
        "unzip" => decompress(
            if data.starts_with(&[0x1f, 0x8b]) {
                "gzip"
            } else {
                "deflate"
            },
            data,
        ),
        _ => compress(format, data, level),
    }
}

fn zlib_error(error: std::io::Error) -> JsErrorBox {
    JsErrorBox::coded("ERR_ZLIB", error)
}

fn read_gzip(mut input: &[u8], output: &mut Vec<u8>) -> std::io::Result<()> {
    loop {
        let mut member = GzDecoder::new(input);
        member.read_to_end(output)?;
        input = member.into_inner();
        // Node stops at zero padding after a complete member.
        if matches!(input.first(), None | Some(0)) {
            return Ok(());
        }
    }
}

fn compress(format: &str, data: &[u8], level: i32) -> Result<Vec<u8>, JsErrorBox> {
    let level = u32::try_from(level).map_or(6, |level| level.min(9));
    let compression = Compression::new(level);
    let output = Vec::with_capacity((data.len() / 2).max(64));
    match format {
        "gzip" => {
            let mut encoder = GzEncoder::new(output, compression);
            encoder.write_all(data).map_err(zlib_error)?;
            encoder.finish().map_err(zlib_error)
        }
        "deflate" => {
            let mut encoder = ZlibEncoder::new(output, compression);
            encoder.write_all(data).map_err(zlib_error)?;
            encoder.finish().map_err(zlib_error)
        }
        "deflate-raw" => {
            let mut encoder = DeflateEncoder::new(output, compression);
            encoder.write_all(data).map_err(zlib_error)?;
            encoder.finish().map_err(zlib_error)
        }
        other => Err(JsErrorBox::coded("ERR_ZLIB_UNKNOWN_FORMAT", other)),
    }
}

fn decompress(format: &str, data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let mut output = Vec::with_capacity(data.len());
    let result = match format {
        "gzip" => read_gzip(data, &mut output),
        "deflate" => ZlibDecoder::new(data).read_to_end(&mut output).map(drop),
        "deflate-raw" => DeflateDecoder::new(data).read_to_end(&mut output).map(drop),
        other => return Err(JsErrorBox::coded("ERR_ZLIB_UNKNOWN_FORMAT", other)),
    };
    result.map_err(zlib_error)?;
    Ok(output)
}

fn brotli_compress(
    data: &[u8],
    quality: i32,
    lgwin: i32,
    mode: i32,
) -> Result<Vec<u8>, JsErrorBox> {
    let params = BrotliEncoderParams {
        quality: quality.clamp(0, 11),
        lgwin: lgwin.clamp(10, 24),
        mode: match mode {
            1 => BrotliEncoderMode::BROTLI_MODE_TEXT,
            2 => BrotliEncoderMode::BROTLI_MODE_FONT,
            _ => BrotliEncoderMode::BROTLI_MODE_GENERIC,
        },
        ..Default::default()
    };
    let mut output = Vec::with_capacity((data.len() / 2).max(64));
    BrotliCompress(&mut &data[..], &mut output, &params).map_err(zlib_error)?;
    Ok(output)
}

fn brotli_decompress(data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let mut output = Vec::with_capacity(data.len());
    BrotliDecompress(&mut &data[..], &mut output).map_err(zlib_error)?;
    Ok(output)
}

fn zstd_compress(data: &[u8], level: i32) -> Result<Vec<u8>, JsErrorBox> {
    zstd::stream::encode_all(data, level).map_err(zlib_error)
}

fn zstd_decompress(data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    zstd::stream::decode_all(data).map_err(zlib_error)
}

#[cfg(test)]
mod tests {
    use super::{crc32, transform};

    #[test]
    fn crc32_matches_node_semantics_and_chaining() {
        assert_eq!(crc32(b"", 0), 0);
        assert_eq!(crc32(b"", 0x1234_5678), 0x1234_5678);
        assert_eq!(crc32(b"hello", 0), 0x3610_a686);

        let first = crc32(b"hello", 0);
        let chained = crc32(b" world", first);
        assert_eq!(chained, crc32(b"hello world", 0));
    }

    #[test]
    fn roundtrip_compression_formats() {
        let payload = b"the quick brown fox jumps over the lazy dog ".repeat(16);
        for (compress_fmt, decompress_fmt) in [
            ("gzip", "ungzip"),
            ("deflate", "inflate"),
            ("deflate-raw", "inflate-raw"),
            ("brotli", "unbrotli"),
            ("zstd", "unzstd"),
        ] {
            let compressed = transform(compress_fmt, &payload, 6, 22, 0).expect("compress");
            let restored = transform(decompress_fmt, &compressed, 0, 0, 0).expect("decompress");
            assert_eq!(restored, payload, "mismatch for {compress_fmt}");
        }
    }
}
