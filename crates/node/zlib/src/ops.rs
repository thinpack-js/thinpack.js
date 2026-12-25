//! zlib/Brotli/Zstandard transforms.
//!
//! Streaming ops mirror Node's `lib/zlib.js` `processChunk` / `processChunkSync` flush and
//! backpressure flow using the existing `RustCrypto` `flate2`, `brotli`, and `zstd` crates.

use std::cell::RefCell;
use std::io::{self, Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use brotli::enc::backward_references::BrotliEncoderMode;
use brotli::enc::{BrotliCompress, BrotliEncoderParams};
use brotli::{BrotliDecompress, CompressorWriter, DecompressorWriter};
use flate2::bufread::GzDecoder as GzReadDecoder;
use flate2::read::{DeflateDecoder as DeflateReadDecoder, ZlibDecoder as ZlibReadDecoder};
use flate2::write::{DeflateDecoder, GzDecoder, ZlibDecoder};
use flate2::{Compress, Compression, FlushCompress, FlushDecompress, Status};
use thinpack_engine::ResourceId;
use thinpack_ops::{JsErrorBox, OpDecl, OpState, op2};

/// Small async payloads run inline on the event-loop thread to avoid
/// `spawn_blocking` dispatch overhead.
const ASYNC_INLINE_LIMIT: usize = 4096;
const MIN_STREAM_OUTPUT_CAP: usize = 4096;
const MAX_STREAM_OUTPUT_CAP: usize = 65536;

const Z_NO_FLUSH: u32 = 0;
const Z_PARTIAL_FLUSH: u32 = 1;
const Z_SYNC_FLUSH: u32 = 2;
const Z_FULL_FLUSH: u32 = 3;
const Z_FINISH: u32 = 4;
const Z_BLOCK: u32 = 5;
const Z_TREES: u32 = 6;

const BROTLI_OPERATION_PROCESS: u32 = 0;
const BROTLI_OPERATION_FLUSH: u32 = 1;
const BROTLI_OPERATION_FINISH: u32 = 2;

const ZSTD_E_CONTINUE: u32 = 0;
const ZSTD_E_FLUSH: u32 = 1;
const ZSTD_E_END: u32 = 2;

const GZIP_HEADER: [u8; 10] = [0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff];

pub(crate) const OPS: &[OpDecl] = &[
    op_zlib_transform(),
    op_zlib_transform_async(),
    op_zlib_stream_create(),
    op_zlib_stream_write(),
    op_zlib_stream_write_async(),
    op_zlib_stream_finish(),
    op_zlib_stream_finish_async(),
    op_zlib_stream_write_finish(),
    op_zlib_stream_write_finish_async(),
    op_zlib_stream_destroy(),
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
    if data.len() <= ASYNC_INLINE_LIMIT {
        return transform(&format, &data, level, window, mode);
    }
    blocking(move || transform(&format, &data, level, window, mode)).await
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, JsErrorBox> + Send + 'static,
) -> Result<T, JsErrorBox> {
    thinpack_core::spawn_blocking(work)
        .await
        .map_err(|error| zlib_error(io::Error::other(error)))?
}

/// Transfers `buf` out zero-copy when non-empty while replacing it with a
/// capacity-sized buffer for the next streaming chunk; preserves existing
/// capacity when empty.
fn take_output_vec(buf: &mut Vec<u8>) -> Vec<u8> {
    if buf.is_empty() {
        return Vec::new();
    }
    let next_cap = buf
        .len()
        .clamp(MIN_STREAM_OUTPUT_CAP, MAX_STREAM_OUTPUT_CAP);
    std::mem::replace(buf, Vec::with_capacity(next_cap))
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
        let mut member = GzReadDecoder::new(input);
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
    let flate_format = match format {
        "gzip" => FlateFormat::Gzip,
        "deflate" => FlateFormat::Zlib,
        "deflate-raw" => FlateFormat::Raw,
        other => return Err(JsErrorBox::coded("ERR_ZLIB_UNKNOWN_FORMAT", other)),
    };
    let mut encoder =
        FlateEncoder::with_capacity(flate_format, compression, (data.len() / 2).max(64));
    encoder
        .push(data, FlushCompress::None)
        .map_err(zlib_error)?;
    encoder.finish(FlushCompress::Finish).map_err(zlib_error)
}

const MAX_GZIP_PREALLOC: usize = 4 * 1024 * 1024;

fn gzip_capacity(data: &[u8]) -> usize {
    let Some(trailer) = data.last_chunk::<4>().filter(|_| data.len() >= 18) else {
        return data.len();
    };
    let isize = u32::from_le_bytes(*trailer);
    usize::try_from(isize)
        .unwrap_or(data.len())
        .min(MAX_GZIP_PREALLOC)
        .max(data.len())
}

fn decompress(format: &str, data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let capacity = if format == "gzip" {
        gzip_capacity(data)
    } else {
        data.len()
    };
    let mut output = Vec::with_capacity(capacity);
    let result = match format {
        "gzip" => read_gzip(data, &mut output),
        "deflate" => ZlibReadDecoder::new(data)
            .read_to_end(&mut output)
            .map(drop),
        "deflate-raw" => DeflateReadDecoder::new(data)
            .read_to_end(&mut output)
            .map(drop),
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

fn stream_closed() -> JsErrorBox {
    JsErrorBox::coded("ERR_ZLIB_BINDING_CLOSED", "zlib stream is closed")
}

fn lock_stream(
    stream: &SharedZlibStream,
) -> Result<std::sync::MutexGuard<'_, ZlibStream>, JsErrorBox> {
    stream
        .lock()
        .map_err(|_| JsErrorBox::coded("ERR_ZLIB", "zlib stream lock poisoned"))
}

type SharedZlibStream = Arc<Mutex<ZlibStream>>;

fn encoder_params(quality: i32, lgwin: i32, mode: i32) -> BrotliEncoderParams {
    BrotliEncoderParams {
        quality: quality.clamp(0, 11),
        lgwin: lgwin.clamp(10, 24),
        mode: match mode {
            1 => BrotliEncoderMode::BROTLI_MODE_TEXT,
            2 => BrotliEncoderMode::BROTLI_MODE_FONT,
            _ => BrotliEncoderMode::BROTLI_MODE_GENERIC,
        },
        ..Default::default()
    }
}

fn write_decoder<W: Write>(decoder: &mut W, mut data: &[u8]) -> io::Result<()> {
    while !data.is_empty() {
        let written = decoder.write(data)?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unexpected trailing compressed data",
            ));
        }
        data = &data[written..];
    }
    Ok(())
}

/// Single-member gzip writer that advances to concatenated members and stops at zero padding,
/// matching Node's stream behavior and the existing `read_gzip` loop, using `flate2::write::GzDecoder`.
struct GzipStream {
    inner: GzDecoder<Vec<u8>>,
    padding: bool,
}

impl GzipStream {
    fn new() -> Self {
        Self {
            inner: GzDecoder::new(Vec::with_capacity(MIN_STREAM_OUTPUT_CAP)),
            padding: false,
        }
    }

    fn feed(&mut self, mut data: &[u8]) -> io::Result<()> {
        if self.padding {
            return Ok(());
        }
        while !data.is_empty() {
            let written = self.inner.write(data)?;
            if written == 0 {
                self.rotate()?;
                if data[0] == 0 {
                    self.padding = true;
                    return Ok(());
                }
                continue;
            }
            data = &data[written..];
        }
        Ok(())
    }

    fn rotate(&mut self) -> io::Result<()> {
        self.inner.try_finish()?;
        let output = std::mem::take(self.inner.get_mut());
        self.inner = GzDecoder::new(output);
        Ok(())
    }

    fn flush_output(&mut self) -> io::Result<()> {
        self.inner.flush()
    }

    fn take_output(&mut self) -> Vec<u8> {
        take_output_vec(self.inner.get_mut())
    }

    fn finish_stream(mut self) -> io::Result<Vec<u8>> {
        if !self.padding {
            self.inner.try_finish()?;
        }
        Ok(std::mem::take(self.inner.get_mut()))
    }
}

impl Write for GzipStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.feed(buf)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_output()
    }
}

fn invalid_flush(flush: u32) -> JsErrorBox {
    JsErrorBox::coded("ERR_OUT_OF_RANGE", format!("Invalid flush value: {flush}"))
}

fn compress_flush(flush: u32) -> Result<FlushCompress, JsErrorBox> {
    match flush {
        Z_NO_FLUSH => Ok(FlushCompress::None),
        Z_PARTIAL_FLUSH => Ok(FlushCompress::Partial),
        Z_SYNC_FLUSH | Z_BLOCK => Ok(FlushCompress::Sync),
        Z_FULL_FLUSH => Ok(FlushCompress::Full),
        Z_FINISH => Ok(FlushCompress::Finish),
        other => Err(invalid_flush(other)),
    }
}

fn decompress_flush(flush: u32) -> Result<FlushDecompress, JsErrorBox> {
    match flush {
        Z_NO_FLUSH => Ok(FlushDecompress::None),
        Z_PARTIAL_FLUSH | Z_SYNC_FLUSH | Z_FULL_FLUSH | Z_BLOCK | Z_TREES => {
            Ok(FlushDecompress::Sync)
        }
        Z_FINISH => Ok(FlushDecompress::Finish),
        other => Err(invalid_flush(other)),
    }
}

#[derive(Clone, Copy)]
enum FlateFormat {
    Gzip,
    Zlib,
    Raw,
}

/// Streaming gzip/zlib/raw-deflate compressor backed directly by `flate2::Compress` so every
/// zlib flush mode (`Z_NO_FLUSH`, `Z_PARTIAL_FLUSH`, `Z_SYNC_FLUSH`, `Z_FULL_FLUSH`, `Z_FINISH`)
/// maps faithfully to `FlushCompress`.
struct FlateEncoder {
    format: FlateFormat,
    compress: Compress,
    output: Vec<u8>,
    crc: crc32fast::Hasher,
    bytes_in: u32,
    header_written: bool,
    finished: bool,
}

impl FlateEncoder {
    fn new(format: FlateFormat, level: Compression) -> Self {
        Self::with_capacity(format, level, MIN_STREAM_OUTPUT_CAP)
    }

    fn with_capacity(format: FlateFormat, level: Compression, capacity: usize) -> Self {
        let zlib_header = matches!(format, FlateFormat::Zlib);
        Self {
            format,
            compress: Compress::new(level, zlib_header),
            output: Vec::with_capacity(capacity),
            crc: crc32fast::Hasher::new(),
            bytes_in: 0,
            header_written: false,
            finished: false,
        }
    }

    fn write_header(&mut self) {
        if matches!(self.format, FlateFormat::Gzip) && !self.header_written {
            self.output.extend_from_slice(&GZIP_HEADER);
            self.header_written = true;
        }
    }

    fn write_gzip_trailer(&mut self) {
        if matches!(self.format, FlateFormat::Gzip) {
            let sum = self.crc.clone().finalize();
            self.output.extend_from_slice(&sum.to_le_bytes());
            self.output.extend_from_slice(&self.bytes_in.to_le_bytes());
        }
    }

    fn push(&mut self, mut data: &[u8], flush: FlushCompress) -> io::Result<()> {
        if self.finished || (data.is_empty() && flush == FlushCompress::None) {
            return Ok(());
        }
        if matches!(self.format, FlateFormat::Gzip) {
            self.write_header();
            self.crc.update(data);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "RFC 1952 ISIZE is input length mod 2^32"
            )]
            let len = data.len() as u32;
            self.bytes_in = self.bytes_in.wrapping_add(len);
        }
        loop {
            let before_in = self.compress.total_in();
            let before_out = self.compress.total_out();
            self.output.reserve(
                data.len()
                    .clamp(MIN_STREAM_OUTPUT_CAP, MAX_STREAM_OUTPUT_CAP),
            );
            let status = self
                .compress
                .compress_vec(data, &mut self.output, flush)
                .map_err(io::Error::other)?;
            #[expect(
                clippy::cast_possible_truncation,
                reason = "consumed bytes are bounded by `data.len()`"
            )]
            let consumed = (self.compress.total_in() - before_in) as usize;
            let produced = self.compress.total_out() - before_out;
            data = &data[consumed..];
            let has_spare = self.output.len() < self.output.capacity();
            match flush {
                FlushCompress::Finish => {
                    if status == Status::StreamEnd {
                        self.write_gzip_trailer();
                        self.finished = true;
                        break;
                    }
                    if status == Status::BufError || (consumed == 0 && produced == 0 && has_spare) {
                        break;
                    }
                }
                FlushCompress::None => {
                    if data.is_empty() && (status != Status::Ok || produced == 0 || has_spare) {
                        break;
                    }
                }
                _ => {
                    if data.is_empty() && (has_spare || status == Status::BufError) {
                        break;
                    }
                    if consumed == 0 && produced == 0 && has_spare {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn take_output(&mut self) -> Vec<u8> {
        take_output_vec(&mut self.output)
    }

    fn finish(mut self, flush: FlushCompress) -> io::Result<Vec<u8>> {
        self.push(&[], flush)?;
        Ok(std::mem::take(&mut self.output))
    }
}

enum StreamImpl {
    Flate(Box<FlateEncoder>),
    Gunzip(GzipStream),
    Inflate(ZlibDecoder<Vec<u8>>),
    InflateRaw(DeflateDecoder<Vec<u8>>),
    Unzip(UnzipState),
    Brotli(Box<CompressorWriter<Vec<u8>>>),
    Unbrotli(Box<DecompressorWriter<Vec<u8>>>),
    Zstd(zstd::stream::write::Encoder<'static, Vec<u8>>),
    Unzstd(zstd::stream::write::Decoder<'static, Vec<u8>>),
}

impl StreamImpl {
    fn new(format: &str, level: i32, window: i32, mode: i32) -> Result<Self, JsErrorBox> {
        let clamp_level = || Compression::new(u32::try_from(level).map_or(6, |value| value.min(9)));
        match format {
            "gzip" => Ok(Self::Flate(Box::new(FlateEncoder::new(
                FlateFormat::Gzip,
                clamp_level(),
            )))),
            "deflate" => Ok(Self::Flate(Box::new(FlateEncoder::new(
                FlateFormat::Zlib,
                clamp_level(),
            )))),
            "deflate-raw" => Ok(Self::Flate(Box::new(FlateEncoder::new(
                FlateFormat::Raw,
                clamp_level(),
            )))),
            "ungzip" => Ok(Self::Gunzip(GzipStream::new())),
            "inflate" => Ok(Self::Inflate(ZlibDecoder::new(Vec::with_capacity(
                MIN_STREAM_OUTPUT_CAP,
            )))),
            "inflate-raw" => Ok(Self::InflateRaw(DeflateDecoder::new(Vec::with_capacity(
                MIN_STREAM_OUTPUT_CAP,
            )))),
            "unzip" => Ok(Self::Unzip(UnzipState::new())),
            "brotli" => Ok(Self::Brotli(Box::new(CompressorWriter::with_params(
                Vec::with_capacity(MIN_STREAM_OUTPUT_CAP),
                4096,
                &encoder_params(level, window, mode),
            )))),
            "unbrotli" => Ok(Self::Unbrotli(Box::new(DecompressorWriter::new(
                Vec::with_capacity(MIN_STREAM_OUTPUT_CAP),
                4096,
            )))),
            "zstd" => Ok(Self::Zstd(
                zstd::stream::write::Encoder::new(Vec::with_capacity(MIN_STREAM_OUTPUT_CAP), level)
                    .map_err(zlib_error)?,
            )),
            "unzstd" => Ok(Self::Unzstd(
                zstd::stream::write::Decoder::new(Vec::with_capacity(MIN_STREAM_OUTPUT_CAP))
                    .map_err(zlib_error)?,
            )),
            other => Err(JsErrorBox::coded("ERR_ZLIB_UNKNOWN_FORMAT", other)),
        }
    }

    fn write_into(&mut self, data: &[u8], flush: u32) -> Result<(), JsErrorBox> {
        match self {
            Self::Flate(encoder) => {
                let fc = compress_flush(flush)?;
                encoder.push(data, fc).map_err(zlib_error)
            }
            Self::Gunzip(decoder) => {
                let df = decompress_flush(flush)?;
                decoder.feed(data).map_err(zlib_error)?;
                if df != FlushDecompress::None {
                    decoder.flush_output().map_err(zlib_error)?;
                }
                Ok(())
            }
            Self::Inflate(decoder) => {
                let df = decompress_flush(flush)?;
                write_decoder(decoder, data).map_err(zlib_error)?;
                if df != FlushDecompress::None {
                    decoder.flush().map_err(zlib_error)?;
                }
                Ok(())
            }
            Self::InflateRaw(decoder) => {
                let df = decompress_flush(flush)?;
                write_decoder(decoder, data).map_err(zlib_error)?;
                if df != FlushDecompress::None {
                    decoder.flush().map_err(zlib_error)?;
                }
                Ok(())
            }
            Self::Unzip(decoder) => {
                let df = decompress_flush(flush)?;
                decoder.write(data).map_err(zlib_error)?;
                if df != FlushDecompress::None {
                    decoder.flush().map_err(zlib_error)?;
                }
                Ok(())
            }
            Self::Brotli(encoder) => {
                if flush > BROTLI_OPERATION_FINISH {
                    return Err(invalid_flush(flush));
                }
                encoder.write_all(data).map_err(zlib_error)?;
                if flush != BROTLI_OPERATION_PROCESS {
                    encoder.flush().map_err(zlib_error)?;
                }
                Ok(())
            }
            Self::Unbrotli(decoder) => {
                if flush > BROTLI_OPERATION_FINISH {
                    return Err(invalid_flush(flush));
                }
                write_decoder(decoder, data).map_err(zlib_error)?;
                if flush != BROTLI_OPERATION_PROCESS {
                    decoder.flush().map_err(zlib_error)?;
                }
                Ok(())
            }
            Self::Zstd(encoder) => {
                if flush > ZSTD_E_END {
                    return Err(invalid_flush(flush));
                }
                encoder.write_all(data).map_err(zlib_error)?;
                if flush != ZSTD_E_CONTINUE {
                    encoder.flush().map_err(zlib_error)?;
                }
                Ok(())
            }
            Self::Unzstd(decoder) => {
                if flush > ZSTD_E_END {
                    return Err(invalid_flush(flush));
                }
                write_decoder(decoder, data).map_err(zlib_error)?;
                if flush != ZSTD_E_CONTINUE {
                    decoder.flush().map_err(zlib_error)?;
                }
                Ok(())
            }
        }
    }

    fn take_output(&mut self) -> Vec<u8> {
        match self {
            Self::Flate(encoder) => encoder.take_output(),
            Self::Gunzip(decoder) => decoder.take_output(),
            Self::Inflate(decoder) => take_output_vec(decoder.get_mut()),
            Self::InflateRaw(decoder) => take_output_vec(decoder.get_mut()),
            Self::Unzip(decoder) => decoder.take_output(),
            Self::Brotli(encoder) => take_output_vec(encoder.get_mut()),
            Self::Unbrotli(decoder) => take_output_vec(decoder.get_mut()),
            Self::Zstd(encoder) => take_output_vec(encoder.get_mut()),
            Self::Unzstd(decoder) => take_output_vec(decoder.get_mut()),
        }
    }

    fn write_and_flush(&mut self, data: &[u8], flush: u32) -> Result<Vec<u8>, JsErrorBox> {
        self.write_into(data, flush)?;
        Ok(self.take_output())
    }

    fn write_and_finish(
        mut self,
        data: &[u8],
        flush: u32,
        finish_flush: u32,
    ) -> Result<Vec<u8>, JsErrorBox> {
        self.write_into(data, flush)?;
        self.finish(finish_flush)
    }

    fn finish(self, flush: u32) -> Result<Vec<u8>, JsErrorBox> {
        match self {
            Self::Flate(encoder) => {
                let fc = compress_flush(flush)?;
                (*encoder).finish(fc).map_err(zlib_error)
            }
            Self::Gunzip(mut decoder) => {
                let df = decompress_flush(flush)?;
                if df == FlushDecompress::Finish {
                    return decoder.finish_stream().map_err(zlib_error);
                }
                if df != FlushDecompress::None {
                    decoder.flush_output().map_err(zlib_error)?;
                }
                Ok(decoder.take_output())
            }
            Self::Inflate(mut decoder) => {
                let df = decompress_flush(flush)?;
                if df == FlushDecompress::Finish {
                    return decoder.finish().map_err(zlib_error);
                }
                if df != FlushDecompress::None {
                    decoder.flush().map_err(zlib_error)?;
                }
                Ok(std::mem::take(decoder.get_mut()))
            }
            Self::InflateRaw(mut decoder) => {
                let df = decompress_flush(flush)?;
                if df == FlushDecompress::Finish {
                    return decoder.finish().map_err(zlib_error);
                }
                if df != FlushDecompress::None {
                    decoder.flush().map_err(zlib_error)?;
                }
                Ok(std::mem::take(decoder.get_mut()))
            }
            Self::Unzip(mut decoder) => {
                let df = decompress_flush(flush)?;
                if df == FlushDecompress::Finish {
                    return decoder.finish().map_err(zlib_error);
                }
                if df != FlushDecompress::None {
                    decoder.flush().map_err(zlib_error)?;
                }
                Ok(decoder.take_output())
            }
            Self::Brotli(mut encoder) => match flush {
                BROTLI_OPERATION_PROCESS => Ok(std::mem::take(encoder.get_mut())),
                BROTLI_OPERATION_FLUSH => {
                    encoder.flush().map_err(zlib_error)?;
                    // Take only flushed bytes; `drop` finishes into the discarded empty Vec.
                    Ok(std::mem::take(encoder.get_mut()))
                }
                BROTLI_OPERATION_FINISH => (*encoder).finish().map_err(zlib_error),
                other => Err(invalid_flush(other)),
            },
            Self::Unbrotli(mut decoder) => match flush {
                BROTLI_OPERATION_PROCESS => Ok(std::mem::take(decoder.get_mut())),
                BROTLI_OPERATION_FLUSH => {
                    decoder.flush().map_err(zlib_error)?;
                    Ok(std::mem::take(decoder.get_mut()))
                }
                BROTLI_OPERATION_FINISH => {
                    let mut decoder = *decoder;
                    decoder.close().map_err(zlib_error)?;
                    decoder.into_inner().map_err(|_| {
                        zlib_error(io::Error::new(io::ErrorKind::InvalidData, "brotli"))
                    })
                }
                other => Err(invalid_flush(other)),
            },
            Self::Zstd(mut encoder) => match flush {
                ZSTD_E_CONTINUE => Ok(std::mem::take(encoder.get_mut())),
                ZSTD_E_FLUSH => {
                    encoder.flush().map_err(zlib_error)?;
                    Ok(std::mem::take(encoder.get_mut()))
                }
                ZSTD_E_END => encoder.finish().map_err(zlib_error),
                other => Err(invalid_flush(other)),
            },
            Self::Unzstd(mut decoder) => match flush {
                ZSTD_E_CONTINUE => Ok(std::mem::take(decoder.get_mut())),
                ZSTD_E_FLUSH => {
                    decoder.flush().map_err(zlib_error)?;
                    Ok(std::mem::take(decoder.get_mut()))
                }
                ZSTD_E_END => decoder.finish().map_err(zlib_error),
                other => Err(invalid_flush(other)),
            },
        }
    }
}

struct UnzipState {
    prefix: Vec<u8>,
    inner: Option<UnzipInner>,
}

enum UnzipInner {
    Gzip(GzipStream),
    Deflate(ZlibDecoder<Vec<u8>>),
}

impl Write for UnzipInner {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Gzip(decoder) => decoder.write(buf),
            Self::Deflate(decoder) => decoder.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Gzip(decoder) => decoder.flush(),
            Self::Deflate(decoder) => decoder.flush(),
        }
    }
}

impl UnzipState {
    const fn new() -> Self {
        Self {
            prefix: Vec::new(),
            inner: None,
        }
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        if self.inner.is_none() {
            self.prefix.extend_from_slice(data);
            if self.prefix.len() < 2 {
                return Ok(());
            }
            let prefix = std::mem::take(&mut self.prefix);
            self.inner = Some(if prefix.starts_with(&[0x1f, 0x8b]) {
                UnzipInner::Gzip(GzipStream::new())
            } else {
                UnzipInner::Deflate(ZlibDecoder::new(Vec::with_capacity(MIN_STREAM_OUTPUT_CAP)))
            });
            return write_decoder(self.inner.as_mut().expect("inner set"), &prefix);
        }
        write_decoder(self.inner.as_mut().expect("inner set"), data)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(inner) = &mut self.inner {
            match inner {
                UnzipInner::Gzip(decoder) => decoder.flush(),
                UnzipInner::Deflate(decoder) => decoder.flush(),
            }?;
        }
        Ok(())
    }

    fn take_output(&mut self) -> Vec<u8> {
        match &mut self.inner {
            Some(UnzipInner::Gzip(decoder)) => decoder.take_output(),
            Some(UnzipInner::Deflate(decoder)) => take_output_vec(decoder.get_mut()),
            None => Vec::new(),
        }
    }

    fn finish(mut self) -> io::Result<Vec<u8>> {
        if self.inner.is_none() {
            let prefix = std::mem::take(&mut self.prefix);
            let mut decoder = ZlibDecoder::new(Vec::new());
            if !prefix.is_empty() {
                write_decoder(&mut decoder, &prefix)?;
            }
            return decoder.finish();
        }
        match self.inner.take().expect("inner set") {
            UnzipInner::Gzip(decoder) => decoder.finish_stream(),
            UnzipInner::Deflate(decoder) => decoder.finish(),
        }
    }
}

struct ZlibStream {
    inner: Option<StreamImpl>,
    pending_input: usize,
}

impl ZlibStream {
    fn new(format: &str, level: i32, window: i32, mode: i32) -> Result<Self, JsErrorBox> {
        Ok(Self {
            inner: Some(StreamImpl::new(format, level, window, mode)?),
            pending_input: 0,
        })
    }

    fn write(&mut self, data: &[u8], flush: u32) -> Result<Vec<u8>, JsErrorBox> {
        let inner = self.inner.as_mut().ok_or_else(stream_closed)?;
        let out = inner.write_and_flush(data, flush)?;
        if out.is_empty() {
            self.pending_input = self.pending_input.saturating_add(data.len());
        } else {
            self.pending_input = 0;
        }
        Ok(out)
    }

    fn finish(&mut self, flush: u32) -> Result<Vec<u8>, JsErrorBox> {
        let inner = self.inner.take().ok_or_else(stream_closed)?;
        self.pending_input = 0;
        inner.finish(flush)
    }

    fn write_and_finish(
        &mut self,
        data: &[u8],
        flush: u32,
        finish_flush: u32,
    ) -> Result<Vec<u8>, JsErrorBox> {
        let inner = self.inner.take().ok_or_else(stream_closed)?;
        self.pending_input = 0;
        inner.write_and_finish(data, flush, finish_flush)
    }
}

#[op2]
#[smi]
pub(super) fn op_zlib_stream_create(
    state: &mut OpState,
    #[string] format: &str,
    #[smi] level: i32,
    #[smi] window: i32,
    #[smi] mode: i32,
) -> Result<u32, JsErrorBox> {
    let stream = ZlibStream::new(format, level, window, mode)?;
    Ok(state.insert_resource(Arc::new(Mutex::new(stream))).0)
}

#[op2]
#[buffer]
pub(super) fn op_zlib_stream_write(
    state: &OpState,
    #[smi] id: u32,
    #[buffer] data: &[u8],
    #[smi] flush: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = state
        .get_resource::<SharedZlibStream>(ResourceId(id))
        .cloned()
        .ok_or_else(stream_closed)?;
    let mut guard = lock_stream(&stream)?;
    guard.write(data, flush)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_zlib_stream_write_async(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[buffer(copy)] data: Vec<u8>,
    #[smi] flush: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = {
        let state = state.borrow();
        state
            .get_resource::<SharedZlibStream>(ResourceId(id))
            .cloned()
    }
    .ok_or_else(stream_closed)?;
    if data.len() <= ASYNC_INLINE_LIMIT {
        let mut guard = lock_stream(&stream)?;
        return guard.write(&data, flush);
    }
    blocking(move || {
        let mut guard = lock_stream(&stream)?;
        guard.write(&data, flush)
    })
    .await
}

#[op2]
#[buffer]
pub(super) fn op_zlib_stream_finish(
    state: &mut OpState,
    #[smi] id: u32,
    #[smi] flush: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = state
        .take_resource::<SharedZlibStream>(ResourceId(id))
        .ok_or_else(stream_closed)?;
    let mut guard = lock_stream(&stream)?;
    guard.finish(flush)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_zlib_stream_finish_async(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[smi] flush: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = state
        .borrow_mut()
        .take_resource::<SharedZlibStream>(ResourceId(id))
        .ok_or_else(stream_closed)?;
    {
        let mut guard = lock_stream(&stream)?;
        if guard.pending_input <= ASYNC_INLINE_LIMIT {
            return guard.finish(flush);
        }
    }
    blocking(move || {
        let mut guard = lock_stream(&stream)?;
        guard.finish(flush)
    })
    .await
}

#[op2]
#[buffer]
pub(super) fn op_zlib_stream_write_finish(
    state: &mut OpState,
    #[smi] id: u32,
    #[buffer] data: &[u8],
    #[smi] flush: u32,
    #[smi] finish_flush: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = state
        .take_resource::<SharedZlibStream>(ResourceId(id))
        .ok_or_else(stream_closed)?;
    let mut guard = lock_stream(&stream)?;
    guard.write_and_finish(data, flush, finish_flush)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_zlib_stream_write_finish_async(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[buffer(copy)] data: Vec<u8>,
    #[smi] flush: u32,
    #[smi] finish_flush: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = state
        .borrow_mut()
        .take_resource::<SharedZlibStream>(ResourceId(id))
        .ok_or_else(stream_closed)?;
    if data.len() <= ASYNC_INLINE_LIMIT {
        let mut guard = lock_stream(&stream)?;
        if guard.pending_input <= ASYNC_INLINE_LIMIT {
            return guard.write_and_finish(&data, flush, finish_flush);
        }
    }
    blocking(move || {
        let mut guard = lock_stream(&stream)?;
        guard.write_and_finish(&data, flush, finish_flush)
    })
    .await
}

#[op2]
pub(super) fn op_zlib_stream_destroy(state: &mut OpState, #[smi] id: u32) {
    let _ = state.remove_resource(ResourceId(id));
}

#[cfg(test)]
mod tests {
    use super::{
        BROTLI_OPERATION_FLUSH, BROTLI_OPERATION_PROCESS, Z_FINISH, Z_FULL_FLUSH, Z_NO_FLUSH,
        Z_PARTIAL_FLUSH, Z_SYNC_FLUSH, ZSTD_E_CONTINUE, ZSTD_E_END, ZSTD_E_FLUSH, ZlibStream,
        crc32, transform,
    };

    fn stream_once(format: &str, data: &[u8], flush: u32, finish_flush: u32) -> Vec<u8> {
        let mut stream = ZlibStream::new(format, 6, 22, 0).expect("create stream");
        let mut out = stream.write(data, flush).expect("write");
        out.extend(stream.finish(finish_flush).expect("finish"));
        out
    }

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

    #[test]
    fn zlib_finish_flush_modes_omit_trailer_and_preserve_data() {
        let payload = b"hello finish flush world ".repeat(8);
        for (compress_fmt, decompress_fmt) in [
            ("gzip", "ungzip"),
            ("deflate", "inflate"),
            ("deflate-raw", "inflate-raw"),
        ] {
            let finished = stream_once(compress_fmt, &payload, Z_NO_FLUSH, Z_FINISH);
            assert_eq!(
                finished,
                transform(compress_fmt, &payload, 6, 22, 0).expect("transform")
            );

            let sync = stream_once(compress_fmt, &payload, Z_NO_FLUSH, Z_SYNC_FLUSH);
            assert!(
                sync.ends_with(&[0, 0, 0xff, 0xff]),
                "{compress_fmt} sync flush missing marker"
            );
            assert!(transform(decompress_fmt, &sync, 0, 0, 0).is_err());
            assert_eq!(
                stream_once(decompress_fmt, &sync, Z_SYNC_FLUSH, Z_SYNC_FLUSH),
                payload
            );
            if matches!(compress_fmt, "gzip" | "deflate") {
                assert_eq!(
                    stream_once("unzip", &sync, Z_SYNC_FLUSH, Z_SYNC_FLUSH),
                    payload
                );
            }

            let partial = stream_once(compress_fmt, &payload, Z_NO_FLUSH, Z_PARTIAL_FLUSH);
            assert!(transform(decompress_fmt, &partial, 0, 0, 0).is_err());
            assert_eq!(
                stream_once(decompress_fmt, &partial, Z_SYNC_FLUSH, Z_SYNC_FLUSH),
                payload
            );

            let no_flush = stream_once(compress_fmt, &payload, Z_NO_FLUSH, Z_NO_FLUSH);
            assert!(!no_flush.ends_with(&[0, 0, 0xff, 0xff]));
            assert!(transform(decompress_fmt, &no_flush, 0, 0, 0).is_err());
        }

        // Verify Z_FULL_FLUSH resets the deflate dictionary unlike Z_SYNC_FLUSH.
        let incompressible: Vec<u8> = (0..=255).collect();
        let full_first = {
            let mut stream = ZlibStream::new("deflate-raw", 6, 22, 0).expect("create");
            let mut out = stream.write(&incompressible, Z_FULL_FLUSH).expect("flush");
            out.extend(stream.write(&incompressible, Z_NO_FLUSH).expect("write"));
            out.extend(stream.finish(Z_FINISH).expect("finish"));
            out
        };
        let sync_first = {
            let mut stream = ZlibStream::new("deflate-raw", 6, 22, 0).expect("create");
            let mut out = stream.write(&incompressible, Z_SYNC_FLUSH).expect("flush");
            out.extend(stream.write(&incompressible, Z_NO_FLUSH).expect("write"));
            out.extend(stream.finish(Z_FINISH).expect("finish"));
            out
        };
        assert!(full_first.len() > 520);
        assert!(sync_first.len() < 300);
        assert_eq!(
            transform("inflate-raw", &full_first, 0, 0, 0).expect("inflate full"),
            [&incompressible[..], &incompressible[..]].concat()
        );
    }

    #[test]
    fn brotli_and_zstd_finish_flush_modes_omit_eos() {
        let payload = b"streaming flush semantics payload ".repeat(12);

        let brotli_flushed = stream_once(
            "brotli",
            &payload,
            BROTLI_OPERATION_PROCESS,
            BROTLI_OPERATION_FLUSH,
        );
        assert!(transform("unbrotli", &brotli_flushed, 0, 0, 0).is_err());
        assert_eq!(
            stream_once(
                "unbrotli",
                &brotli_flushed,
                BROTLI_OPERATION_FLUSH,
                BROTLI_OPERATION_FLUSH
            ),
            payload
        );

        let zstd_flushed = stream_once("zstd", &payload, ZSTD_E_CONTINUE, ZSTD_E_FLUSH);
        assert!(transform("unzstd", &zstd_flushed, 0, 0, 0).is_err());
        assert_eq!(
            stream_once("unzstd", &zstd_flushed, ZSTD_E_CONTINUE, ZSTD_E_FLUSH),
            payload
        );

        let zstd_ended = stream_once("zstd", &payload, ZSTD_E_CONTINUE, ZSTD_E_END);
        assert_eq!(
            transform("unzstd", &zstd_ended, 0, 0, 0).expect("unzstd"),
            payload
        );
    }

    #[test]
    fn invalid_flush_flag_is_rejected() {
        for (format, bad) in [("gzip", 99), ("brotli", 3), ("zstd", 3)] {
            let mut stream = ZlibStream::new(format, 6, 22, 0).expect("create");
            let err = stream.finish(bad).expect_err("expected error");
            assert!(
                err.to_string().contains("ERR_OUT_OF_RANGE\0"),
                "format {format}: {err}"
            );
        }
    }
}
