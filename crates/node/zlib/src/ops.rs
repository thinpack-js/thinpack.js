use std::io::{Read, Write};

use deno_core::{OpDecl, op2};
use deno_error::JsErrorBox;
use flate2::Compression;
use flate2::bufread::GzDecoder;
use flate2::read::{DeflateDecoder, ZlibDecoder};
use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};

use brotli::BrotliDecompress;
use brotli::enc::backward_references::BrotliEncoderMode;
use brotli::enc::{BrotliCompress, BrotliEncoderParams};

pub(crate) const OPS: &[OpDecl] = &[
    op_zlib_transform(),
    op_zlib_transform_async(),
    op_zlib_crc32(),
];

#[op2(fast)]
fn op_zlib_crc32(#[buffer] data: &[u8], value: u32) -> u32 {
    let mut crc = flate2::Crc::new();
    if value != 0 {
        // Crc starts at zero. Invert four zero-byte updates to find a prefix
        // whose checksum is the requested starting value.
        let mut state = !value;
        for _ in 0..32 {
            let bit = state >> 31;
            state = ((state ^ (0xedb8_8320 * bit)) << 1) | bit;
        }
        crc.update(&(!state).to_le_bytes());
    }
    crc.update(data);
    crc.sum()
}

#[op2]
#[buffer]
fn op_zlib_transform(
    #[string] format: &str,
    #[buffer] data: &[u8],
    #[smi] level: i32,
    #[smi] window: i32,
    #[smi] mode: i32,
) -> Result<Box<[u8]>, JsErrorBox> {
    transform(format, data, level, window, mode)
}

#[op2(async(lazy), fast)]
#[buffer]
async fn op_zlib_transform_async(
    #[string] format: String,
    #[buffer(copy)] data: Vec<u8>,
    #[smi] level: i32,
    #[smi] window: i32,
    #[smi] mode: i32,
) -> Result<Box<[u8]>, JsErrorBox> {
    blocking(move || transform(&format, &data, level, window, mode)).await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, JsErrorBox> + Send + 'static,
) -> Result<T, JsErrorBox> {
    deno_core::unsync::spawn_blocking(work)
        .await
        .map_err(|error| zlib_error(std::io::Error::other(error)))?
}

fn transform(
    format: &str,
    data: &[u8],
    level: i32,
    window: i32,
    mode: i32,
) -> Result<Box<[u8]>, JsErrorBox> {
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

#[expect(
    clippy::needless_pass_by_value,
    reason = "used as a direct `map_err` handler, which requires an owned error"
)]
fn zlib_error(error: std::io::Error) -> JsErrorBox {
    JsErrorBox::new("Error", format!("ERR_ZLIB\0{error}"))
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

fn compress(format: &str, data: &[u8], level: i32) -> Result<Box<[u8]>, JsErrorBox> {
    let level = u32::try_from(level).map_or(6, |level| level.min(9));
    let compression = Compression::new(level);
    let mut output = Vec::new();
    let result = match format {
        "gzip" => GzEncoder::new(&mut output, compression).write_all(data),
        "deflate" => ZlibEncoder::new(&mut output, compression).write_all(data),
        "deflate-raw" => DeflateEncoder::new(&mut output, compression).write_all(data),
        other => {
            return Err(JsErrorBox::new(
                "Error",
                format!("ERR_ZLIB_UNKNOWN_FORMAT\0{other}"),
            ));
        }
    };
    result.map_err(zlib_error)?;
    Ok(output.into_boxed_slice())
}

fn decompress(format: &str, data: &[u8]) -> Result<Box<[u8]>, JsErrorBox> {
    let mut output = Vec::new();
    let result = match format {
        "gzip" => read_gzip(data, &mut output),
        "deflate" => ZlibDecoder::new(data).read_to_end(&mut output).map(drop),
        "deflate-raw" => DeflateDecoder::new(data).read_to_end(&mut output).map(drop),
        other => {
            return Err(JsErrorBox::new(
                "Error",
                format!("ERR_ZLIB_UNKNOWN_FORMAT\0{other}"),
            ));
        }
    };
    result.map_err(zlib_error)?;
    Ok(output.into_boxed_slice())
}

fn brotli_compress(
    data: &[u8],
    quality: i32,
    lgwin: i32,
    mode: i32,
) -> Result<Box<[u8]>, JsErrorBox> {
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
    let mut output = Vec::new();
    BrotliCompress(&mut &data[..], &mut output, &params).map_err(zlib_error)?;
    Ok(output.into_boxed_slice())
}

fn brotli_decompress(data: &[u8]) -> Result<Box<[u8]>, JsErrorBox> {
    let mut output = Vec::new();
    BrotliDecompress(&mut &data[..], &mut output).map_err(zlib_error)?;
    Ok(output.into_boxed_slice())
}

fn zstd_compress(data: &[u8], level: i32) -> Result<Box<[u8]>, JsErrorBox> {
    zstd::stream::encode_all(data, level)
        .map(Vec::into_boxed_slice)
        .map_err(zlib_error)
}

fn zstd_decompress(data: &[u8]) -> Result<Box<[u8]>, JsErrorBox> {
    zstd::stream::decode_all(data)
        .map(Vec::into_boxed_slice)
        .map_err(zlib_error)
}
