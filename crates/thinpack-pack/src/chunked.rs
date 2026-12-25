use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::ops::Range;
use std::sync::OnceLock;

use crate::{Error, MAX_BLOB_LEN, Reader, check_chunked_blob_len_u64};
#[cfg(feature = "encode")]
use crate::{check_blob_len, check_chunked_blob_len};

#[cfg(feature = "encode")]
pub(crate) const CHUNK_SIZE: usize = 128 * 1024;

const HEADER_LEN: usize = 16;
pub(crate) const SOLID_HEADER_LEN: usize = 8;
const MAX_CHUNK_DECODE_STEP: usize = 4 * 1024 * 1024;

#[derive(Debug)]
enum ChunkSource {
    Memory(Box<[u8]>),
    File {
        #[cfg(any(unix, windows))]
        file: File,
        #[cfg(not(any(unix, windows)))]
        file: std::sync::Mutex<File>,
        data_offset: u64,
    },
}

#[derive(Debug)]
pub(crate) struct ChunkedBlob {
    source: ChunkSource,
    chunks: Box<[Range<usize>]>,
    decoded: Box<[OnceLock<Box<[u8]>>]>,
    chunk_size: usize,
    len: usize,
}

fn invalid_table() -> Error {
    Error::Invalid("invalid Brotli chunk table".to_owned())
}

pub(super) fn parse_header(header: &[u8]) -> Result<(usize, usize, usize), Error> {
    let mut reader = Reader {
        bytes: header,
        index: 0,
    };
    let chunk_size = u64::from(reader.u32()?);
    let len = reader.u64()?;
    let count = usize::try_from(reader.u32()?).map_err(|_| invalid_table())?;
    if chunk_size == 0 || chunk_size > MAX_BLOB_LEN {
        return Err(invalid_table());
    }
    check_chunked_blob_len_u64(len)?;
    let chunk_size = usize::try_from(chunk_size).map_err(|_| invalid_table())?;
    let len = usize::try_from(len).map_err(|_| invalid_table())?;
    if count != len.div_ceil(chunk_size) {
        return Err(invalid_table());
    }
    Ok((chunk_size, len, count))
}

fn parse_table(table: &[u8], data_len: usize, count: usize) -> Result<Box<[Range<usize>]>, Error> {
    let mut chunks = Vec::with_capacity(count);
    let mut start = 0usize;
    for &length in table.as_chunks::<4>().0 {
        let length = u32::from_le_bytes(length) as usize;
        let end = start.checked_add(length).ok_or_else(invalid_table)?;
        if length == 0 || end > data_len {
            return Err(invalid_table());
        }
        chunks.push(start..end);
        start = end;
    }
    if start != data_len {
        return Err(invalid_table());
    }
    Ok(chunks.into_boxed_slice())
}

#[cfg(unix)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt as _;

    while !buf.is_empty() {
        let count = file.read_at(buf, offset)?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        buf = &mut buf[count..];
        offset = offset
            .checked_add(count as u64)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    }
    Ok(())
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt as _;

    while !buf.is_empty() {
        let count = file.seek_read(buf, offset)?;
        if count == 0 {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        buf = &mut buf[count..];
        offset = offset
            .checked_add(count as u64)
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn read_exact_at(file: &std::sync::Mutex<File>, buf: &mut [u8], offset: u64) -> io::Result<()> {
    use std::io::{Seek as _, SeekFrom};

    let mut file = file
        .lock()
        .map_err(|_| io::Error::other("chunk reader lock poisoned"))?;
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(buf)
}

fn decompress_chunk(compressed: &[u8], expected: usize) -> Box<[u8]> {
    use brotli_decompressor::{BrotliDecompressStream, BrotliResult, BrotliState, StandardAlloc};

    let mut state = BrotliState::new(
        StandardAlloc::default(),
        StandardAlloc::default(),
        StandardAlloc::default(),
    );
    let mut output = Vec::with_capacity(expected.min(MAX_CHUNK_DECODE_STEP));
    let mut available_in = compressed.len();
    let mut input_offset = 0;
    let mut total_out = 0;

    loop {
        if total_out == expected {
            // Confirm the stream terminates without emitting another byte.
            let mut probe = [0u8; 1];
            let mut available_out = 1;
            let mut output_offset = 0;
            let result = BrotliDecompressStream(
                &mut available_in,
                &mut input_offset,
                compressed,
                &mut available_out,
                &mut output_offset,
                &mut probe,
                &mut total_out,
                &mut state,
            );
            if matches!(result, BrotliResult::ResultSuccess) && output_offset == 0 {
                return output.into_boxed_slice();
            }
            return Box::default();
        }

        let target = total_out
            .saturating_add(MAX_CHUNK_DECODE_STEP)
            .min(expected);
        output.resize(target, 0);
        let mut output_offset = total_out;
        let mut available_out = target - output_offset;
        let result = BrotliDecompressStream(
            &mut available_in,
            &mut input_offset,
            compressed,
            &mut available_out,
            &mut output_offset,
            &mut output,
            &mut total_out,
            &mut state,
        );
        match result {
            BrotliResult::ResultSuccess => {
                if total_out == expected {
                    output.truncate(total_out);
                    return output.into_boxed_slice();
                }
                return Box::default();
            }
            BrotliResult::NeedsMoreOutput => {}
            BrotliResult::NeedsMoreInput | BrotliResult::ResultFailure => return Box::default(),
        }
    }
}

impl ChunkedBlob {
    pub(crate) fn read(bytes: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader { bytes, index: 0 };
        let header = reader.take(HEADER_LEN)?;
        let (chunk_size, len, count) = parse_header(header)?;
        let table_len = count.checked_mul(4).ok_or_else(invalid_table)?;
        let table = reader.take(table_len)?;
        let data = &bytes[reader.index..];
        let chunks = parse_table(table, data.len(), count)?;
        Ok(Self {
            source: ChunkSource::Memory(data.into()),
            chunks,
            decoded: (0..count).map(|_| OnceLock::new()).collect(),
            chunk_size,
            len,
        })
    }

    /// Reads only the chunked header and chunk-length table, keeping compressed
    /// chunk payloads on disk until individually accessed.
    pub(crate) fn read_from_file(
        mut file: File,
        blob_offset: u64,
        blob_len: usize,
        io_error: impl Fn(io::Error) -> Error,
    ) -> Result<Self, Error> {
        if blob_len < HEADER_LEN {
            return Err(Error::Invalid("unexpected end of payload".to_owned()));
        }
        let mut header = [0u8; HEADER_LEN];
        file.read_exact(&mut header).map_err(&io_error)?;
        let (chunk_size, len, count) = parse_header(&header)?;
        let table_len = count.checked_mul(4).ok_or_else(invalid_table)?;
        let header_and_table = HEADER_LEN
            .checked_add(table_len)
            .ok_or_else(invalid_table)?;
        if header_and_table > blob_len {
            return Err(Error::Invalid("unexpected end of payload".to_owned()));
        }
        let mut table = vec![0u8; table_len];
        file.read_exact(&mut table).map_err(&io_error)?;
        let data_len = blob_len - header_and_table;
        let chunks = parse_table(&table, data_len, count)?;
        let data_offset = blob_offset
            .checked_add(header_and_table as u64)
            .ok_or_else(invalid_table)?;
        Ok(Self {
            source: ChunkSource::File {
                #[cfg(any(unix, windows))]
                file,
                #[cfg(not(any(unix, windows)))]
                file: std::sync::Mutex::new(file),
                data_offset,
            },
            chunks,
            decoded: (0..count).map(|_| OnceLock::new()).collect(),
            chunk_size,
            len,
        })
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn slice(&self, range: Range<usize>) -> Option<Cow<'_, [u8]>> {
        let Range { start, end } = range;
        if start > end || end > self.len {
            return None;
        }
        if range.is_empty() {
            return Some(Cow::Borrowed(&[]));
        }
        let first = start / self.chunk_size;
        let last = (end - 1) / self.chunk_size;
        let start = start % self.chunk_size;
        let end = (end - 1) % self.chunk_size + 1;
        if first == last {
            return Some(Cow::Borrowed(self.chunk(first)?.get(start..end)?));
        }

        let first_bytes = self.chunk(first)?;
        let last_bytes = self.chunk(last)?;
        let mut joined = Vec::with_capacity(range.len());
        joined.extend_from_slice(&first_bytes[start..]);
        for index in first + 1..last {
            joined.extend_from_slice(self.chunk(index)?);
        }
        joined.extend_from_slice(&last_bytes[..end]);
        Some(Cow::Owned(joined))
    }

    fn chunk(&self, index: usize) -> Option<&[u8]> {
        let expected = (self.len - index * self.chunk_size).min(self.chunk_size);
        let bytes = self.decoded[index].get_or_init(|| {
            let range = self.chunks[index].clone();
            match &self.source {
                ChunkSource::Memory(bytes) => decompress_chunk(&bytes[range], expected),
                ChunkSource::File { file, data_offset } => {
                    let Some(offset) = data_offset.checked_add(range.start as u64) else {
                        return Box::default();
                    };
                    let mut compressed = vec![0u8; range.len()];
                    if read_exact_at(file, &mut compressed, offset).is_err() {
                        return Box::default();
                    }
                    decompress_chunk(&compressed, expected)
                }
            }
        });
        (!bytes.is_empty()).then_some(bytes)
    }
}

/// Compresses a solid Brotli stream using a 22-bit window, prefixed with the
/// uncompressed length so readers can bound decompression.
///
/// Quality is capped at Brotli's maximum of 11.
///
/// # Panics
///
/// Panics if `blob` exceeds [`MAX_BLOB_LEN`] bytes or the Brotli encoder fails
/// to write to an in-memory buffer. Call [`try_compress_brotli`] for a fallible
/// size check.
#[cfg(feature = "encode")]
#[must_use]
pub fn compress_brotli(blob: &[u8], quality: u32) -> Vec<u8> {
    try_compress_brotli(blob, quality).unwrap_or_else(|error| panic!("{error}"))
}

/// Compresses a solid Brotli stream like [`compress_brotli`], rejecting blobs
/// larger than [`MAX_BLOB_LEN`] before compressing.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when `blob` exceeds [`MAX_BLOB_LEN`] bytes.
#[cfg(feature = "encode")]
pub fn try_compress_brotli(blob: &[u8], quality: u32) -> Result<Vec<u8>, Error> {
    check_blob_len(blob.len())?;
    let length = u64::try_from(blob.len())
        .map_err(|_| Error::Invalid("blob length is too large".to_owned()))?;
    let mut framed =
        Vec::with_capacity(SOLID_HEADER_LEN + (blob.len() / 2).clamp(256, 4 * 1024 * 1024));
    framed.extend_from_slice(&length.to_le_bytes());
    compress_into(blob, quality, 22, &mut framed);
    Ok(framed)
}

#[cfg(feature = "encode")]
fn compress_into(blob: &[u8], quality: u32, lgwin: i32, output: &mut Vec<u8>) {
    brotli::enc::BrotliCompress(
        &mut io::Cursor::new(blob),
        output,
        &brotli::enc::BrotliEncoderParams {
            quality: i32::try_from(quality.min(11)).expect("quality is at most 11"),
            lgwin,
            ..Default::default()
        },
    )
    .expect("Brotli writes to an in-memory buffer");
}

#[cfg(feature = "encode")]
fn compress(blob: &[u8], quality: u32, lgwin: i32) -> Vec<u8> {
    let mut output = Vec::with_capacity((blob.len() / 2).clamp(256, 4 * 1024 * 1024));
    compress_into(blob, quality, lgwin, &mut output);
    output
}

/// Encodes independently compressed 128 KiB chunks in payload order.
///
/// # Panics
///
/// Panics if `blob` exceeds [`crate::MAX_CHUNKED_BLOB_LEN`] bytes, the chunk
/// count exceeds the format's limit, or Brotli encoding fails. Call
/// [`try_compress_chunked`] for a fallible size check.
#[cfg(feature = "encode")]
#[must_use]
pub fn compress_chunked(blob: &[u8], quality: u32) -> Vec<u8> {
    try_compress_chunked(blob, quality).unwrap_or_else(|error| panic!("{error}"))
}

/// Encodes independently compressed 128 KiB chunks like [`compress_chunked`],
/// rejecting blobs larger than [`crate::MAX_CHUNKED_BLOB_LEN`] before
/// compressing.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when `blob` exceeds
/// [`crate::MAX_CHUNKED_BLOB_LEN`] bytes.
///
/// # Panics
///
/// Panics only if the platform cannot represent a 1 GiB blob or its chunks in
/// the format's 32-bit fields.
#[cfg(feature = "encode")]
pub fn try_compress_chunked(blob: &[u8], quality: u32) -> Result<Vec<u8>, Error> {
    check_chunked_blob_len(blob.len())?;
    let length = u64::try_from(blob.len()).expect("MAX_CHUNKED_BLOB_LEN fits in u64");
    let count = blob.len().div_ceil(CHUNK_SIZE);
    let count_field = u32::try_from(count).expect("MAX_CHUNKED_BLOB_LEN bounds the chunk count");
    let chunk_size = u32::try_from(CHUNK_SIZE).expect("CHUNK_SIZE fits in u32");
    let chunks: Vec<Vec<u8>> = if blob.is_empty() {
        Vec::new()
    } else if blob.len() <= CHUNK_SIZE {
        vec![compress(blob, quality, 17)]
    } else {
        use rayon::prelude::*;

        blob.par_chunks(CHUNK_SIZE)
            .map(|chunk| compress(chunk, quality, 17))
            .collect()
    };

    let compressed_len = chunks.iter().map(Vec::len).sum::<usize>();
    let mut framed = Vec::with_capacity(HEADER_LEN + chunks.len() * 4 + compressed_len);
    framed.extend_from_slice(&chunk_size.to_le_bytes());
    framed.extend_from_slice(&length.to_le_bytes());
    framed.extend_from_slice(&count_field.to_le_bytes());
    for chunk in &chunks {
        let chunk_len = u32::try_from(chunk.len()).expect("compressed chunk fits in u32");
        framed.extend_from_slice(&chunk_len.to_le_bytes());
    }
    for chunk in chunks {
        framed.extend_from_slice(&chunk);
    }
    Ok(framed)
}
