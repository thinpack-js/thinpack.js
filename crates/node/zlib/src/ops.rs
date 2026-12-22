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
use flate2::Compression;
use flate2::bufread::GzDecoder as GzReadDecoder;
use flate2::read::{DeflateDecoder as DeflateReadDecoder, ZlibDecoder as ZlibReadDecoder};
use flate2::write::{
    DeflateDecoder, DeflateEncoder, GzDecoder, GzEncoder, ZlibDecoder, ZlibEncoder,
};
use thinpack_engine::ResourceId;
use thinpack_ops::{JsBuffer, JsErrorBox, OpDecl, OpState, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_zlib_transform(),
    op_zlib_transform_async(),
    op_zlib_stream_create(),
    op_zlib_stream_write(),
    op_zlib_stream_write_async(),
    op_zlib_stream_finish(),
    op_zlib_stream_finish_async(),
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
    #[buffer] data: JsBuffer,
    #[smi] level: i32,
    #[smi] window: i32,
    #[smi] mode: i32,
) -> Result<Vec<u8>, JsErrorBox> {
    let data = data.into_vec();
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
            inner: GzDecoder::new(Vec::new()),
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
        std::mem::take(self.inner.get_mut())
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

enum StreamImpl {
    Gzip(GzEncoder<Vec<u8>>),
    Deflate(ZlibEncoder<Vec<u8>>),
    DeflateRaw(DeflateEncoder<Vec<u8>>),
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
            "gzip" => Ok(Self::Gzip(GzEncoder::new(Vec::new(), clamp_level()))),
            "deflate" => Ok(Self::Deflate(ZlibEncoder::new(Vec::new(), clamp_level()))),
            "deflate-raw" => Ok(Self::DeflateRaw(DeflateEncoder::new(
                Vec::new(),
                clamp_level(),
            ))),
            "ungzip" => Ok(Self::Gunzip(GzipStream::new())),
            "inflate" => Ok(Self::Inflate(ZlibDecoder::new(Vec::new()))),
            "inflate-raw" => Ok(Self::InflateRaw(DeflateDecoder::new(Vec::new()))),
            "unzip" => Ok(Self::Unzip(UnzipState::new())),
            "brotli" => Ok(Self::Brotli(Box::new(CompressorWriter::with_params(
                Vec::new(),
                4096,
                &encoder_params(level, window, mode),
            )))),
            "unbrotli" => Ok(Self::Unbrotli(Box::new(DecompressorWriter::new(
                Vec::new(),
                4096,
            )))),
            "zstd" => Ok(Self::Zstd(
                zstd::stream::write::Encoder::new(Vec::new(), level).map_err(zlib_error)?,
            )),
            "unzstd" => Ok(Self::Unzstd(
                zstd::stream::write::Decoder::new(Vec::new()).map_err(zlib_error)?,
            )),
            other => Err(JsErrorBox::coded("ERR_ZLIB_UNKNOWN_FORMAT", other)),
        }
    }

    fn write(&mut self, data: &[u8]) -> Result<(), JsErrorBox> {
        match self {
            Self::Gzip(encoder) => encoder.write_all(data),
            Self::Deflate(encoder) => encoder.write_all(data),
            Self::DeflateRaw(encoder) => encoder.write_all(data),
            Self::Gunzip(decoder) => decoder.feed(data),
            Self::Inflate(decoder) => write_decoder(decoder, data),
            Self::InflateRaw(decoder) => write_decoder(decoder, data),
            Self::Unzip(decoder) => return decoder.write(data).map_err(zlib_error),
            Self::Brotli(encoder) => encoder.write_all(data),
            Self::Unbrotli(decoder) => write_decoder(decoder, data),
            Self::Zstd(encoder) => encoder.write_all(data),
            Self::Unzstd(decoder) => write_decoder(decoder, data),
        }
        .map_err(zlib_error)
    }

    fn flush(&mut self) -> Result<(), JsErrorBox> {
        match self {
            Self::Gzip(encoder) => encoder.flush(),
            Self::Deflate(encoder) => encoder.flush(),
            Self::DeflateRaw(encoder) => encoder.flush(),
            Self::Gunzip(decoder) => decoder.flush_output(),
            Self::Inflate(decoder) => decoder.flush(),
            Self::InflateRaw(decoder) => decoder.flush(),
            Self::Unzip(decoder) => return decoder.flush().map_err(zlib_error),
            Self::Brotli(encoder) => encoder.flush(),
            Self::Unbrotli(decoder) => decoder.flush(),
            Self::Zstd(encoder) => encoder.flush(),
            Self::Unzstd(decoder) => decoder.flush(),
        }
        .map_err(zlib_error)
    }

    fn take_output(&mut self) -> Vec<u8> {
        match self {
            Self::Gzip(encoder) => std::mem::take(encoder.get_mut()),
            Self::Deflate(encoder) => std::mem::take(encoder.get_mut()),
            Self::DeflateRaw(encoder) => std::mem::take(encoder.get_mut()),
            Self::Gunzip(decoder) => decoder.take_output(),
            Self::Inflate(decoder) => std::mem::take(decoder.get_mut()),
            Self::InflateRaw(decoder) => std::mem::take(decoder.get_mut()),
            Self::Unzip(decoder) => decoder.take_output(),
            Self::Brotli(encoder) => std::mem::take(encoder.get_mut()),
            Self::Unbrotli(decoder) => std::mem::take(decoder.get_mut()),
            Self::Zstd(encoder) => std::mem::take(encoder.get_mut()),
            Self::Unzstd(decoder) => std::mem::take(decoder.get_mut()),
        }
    }

    fn finish(self) -> Result<Vec<u8>, JsErrorBox> {
        match self {
            Self::Gzip(encoder) => encoder.finish(),
            Self::Deflate(encoder) => encoder.finish(),
            Self::DeflateRaw(encoder) => encoder.finish(),
            Self::Gunzip(decoder) => decoder.finish_stream(),
            Self::Inflate(decoder) => decoder.finish(),
            Self::InflateRaw(decoder) => decoder.finish(),
            Self::Unzip(decoder) => decoder.finish(),
            Self::Brotli(encoder) => (*encoder).finish(),
            Self::Unbrotli(decoder) => {
                let mut decoder = *decoder;
                decoder.close().map_err(zlib_error)?;
                return decoder
                    .into_inner()
                    .map_err(|_| zlib_error(io::Error::new(io::ErrorKind::InvalidData, "brotli")));
            }
            Self::Zstd(encoder) => encoder.finish(),
            Self::Unzstd(decoder) => decoder.finish(),
        }
        .map_err(zlib_error)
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
                UnzipInner::Deflate(ZlibDecoder::new(Vec::new()))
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
            Some(UnzipInner::Deflate(decoder)) => std::mem::take(decoder.get_mut()),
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
}

impl ZlibStream {
    fn new(format: &str, level: i32, window: i32, mode: i32) -> Result<Self, JsErrorBox> {
        Ok(Self {
            inner: Some(StreamImpl::new(format, level, window, mode)?),
        })
    }

    fn write(&mut self, data: &[u8], flush: bool) -> Result<Vec<u8>, JsErrorBox> {
        let inner = self.inner.as_mut().ok_or_else(stream_closed)?;
        inner.write(data)?;
        if flush {
            inner.flush()?;
        }
        Ok(inner.take_output())
    }

    fn finish(&mut self) -> Result<Vec<u8>, JsErrorBox> {
        let inner = self.inner.take().ok_or_else(stream_closed)?;
        inner.finish()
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
    guard.write(data, flush != 0)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_zlib_stream_write_async(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
    #[buffer] data: JsBuffer,
    #[smi] flush: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = {
        let state = state.borrow();
        state
            .get_resource::<SharedZlibStream>(ResourceId(id))
            .cloned()
    }
    .ok_or_else(stream_closed)?;
    let data = data.into_vec();
    blocking(move || {
        let mut guard = lock_stream(&stream)?;
        guard.write(&data, flush != 0)
    })
    .await
}

#[op2]
#[buffer]
pub(super) fn op_zlib_stream_finish(
    state: &mut OpState,
    #[smi] id: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = state
        .take_resource::<SharedZlibStream>(ResourceId(id))
        .ok_or_else(stream_closed)?;
    let mut guard = lock_stream(&stream)?;
    guard.finish()
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_zlib_stream_finish_async(
    state: Rc<RefCell<OpState>>,
    #[smi] id: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let stream = state
        .borrow_mut()
        .take_resource::<SharedZlibStream>(ResourceId(id))
        .ok_or_else(stream_closed)?;
    blocking(move || {
        let mut guard = lock_stream(&stream)?;
        guard.finish()
    })
    .await
}

#[op2]
pub(super) fn op_zlib_stream_destroy(state: &mut OpState, #[smi] id: u32) {
    let _ = state.remove_resource(ResourceId(id));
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
