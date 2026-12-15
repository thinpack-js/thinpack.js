use std::borrow::Cow;
use std::io::Read;
use std::ops::Range;
use std::sync::OnceLock;

use crate::{Error, Reader};

#[cfg(feature = "encode")]
pub(crate) const CHUNK_SIZE: usize = 128 * 1024;

#[derive(Debug)]
pub(crate) struct ChunkedBlob {
    bytes: Box<[u8]>,
    chunks: Box<[Range<usize>]>,
    decoded: Vec<OnceLock<Box<[u8]>>>,
    chunk_size: usize,
    len: usize,
}

impl ChunkedBlob {
    pub(crate) fn read(bytes: &[u8]) -> Result<Self, Error> {
        let invalid = || Error::Invalid("invalid Brotli chunk table".to_owned());
        let mut reader = Reader { bytes, index: 0 };
        let chunk_size = reader.u32()? as usize;
        let len = usize::try_from(reader.u64()?).map_err(|_| invalid())?;
        let count = reader.u32()? as usize;
        if chunk_size == 0 || count != len.div_ceil(chunk_size) {
            return Err(invalid());
        }
        let table = reader.take(count.checked_mul(4).ok_or_else(invalid)?)?;
        let bytes = &bytes[reader.index..];
        let mut chunks = Vec::with_capacity(count);
        let mut start = 0usize;
        for &length in table.as_chunks::<4>().0 {
            let length = u32::from_le_bytes(length) as usize;
            let end = start.checked_add(length).ok_or_else(invalid)?;
            if length == 0 || end > bytes.len() {
                return Err(invalid());
            }
            chunks.push(start..end);
            start = end;
        }
        if start != bytes.len() {
            return Err(invalid());
        }
        Ok(Self {
            bytes: bytes.into(),
            chunks: chunks.into_boxed_slice(),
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
            let compressed = &self.bytes[self.chunks[index].clone()];
            let mut output = Vec::new();
            let decoded = brotli_decompressor::Decompressor::new(compressed, 4096)
                .take(expected as u64 + 1)
                .read_to_end(&mut output);
            if decoded.is_ok() && output.len() == expected {
                output.into_boxed_slice()
            } else {
                // A valid chunk is never empty.
                Box::default()
            }
        });
        (!bytes.is_empty()).then_some(bytes)
    }
}

/// Compresses a solid Brotli stream using a 22-bit window.
///
/// Quality is capped at Brotli's maximum of 11.
///
/// # Panics
///
/// Panics if the Brotli encoder fails to write to an in-memory buffer.
#[cfg(feature = "encode")]
#[must_use]
pub fn compress_brotli(blob: &[u8], quality: u32) -> Vec<u8> {
    compress(blob, quality, 22)
}

#[cfg(feature = "encode")]
fn compress(blob: &[u8], quality: u32, lgwin: i32) -> Vec<u8> {
    let mut output = Vec::new();
    brotli::enc::BrotliCompress(
        &mut std::io::Cursor::new(blob),
        &mut output,
        &brotli::enc::BrotliEncoderParams {
            quality: i32::try_from(quality.min(11)).expect("quality is at most 11"),
            lgwin,
            ..Default::default()
        },
    )
    .expect("Brotli writes to an in-memory buffer");
    output
}

/// Encodes independently compressed 128 KiB chunks in payload order.
///
/// # Panics
///
/// Panics if the chunk count exceeds the format's limit or a Brotli worker panics.
#[cfg(feature = "encode")]
#[must_use]
pub fn compress_chunked(blob: &[u8], quality: u32) -> Vec<u8> {
    let count = blob.len().div_ceil(CHUNK_SIZE);
    let count_field = u32::try_from(count).expect("chunk count fits in u32");
    let workers = if count > 1 {
        std::thread::available_parallelism()
            .map_or(1, usize::from)
            .min(count)
    } else {
        1
    };
    let encode = |group: &[u8]| {
        group
            .chunks(CHUNK_SIZE)
            .map(|chunk| compress(chunk, quality, 17))
            .collect::<Vec<_>>()
    };
    let chunks: Vec<_> = if workers > 1 {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let chunks_per_worker = count.div_ceil(workers);
        let active_workers = count.div_ceil(chunks_per_worker);
        let claim_size = if active_workers == 2 {
            chunks_per_worker
        } else {
            1
        };
        let cursor = AtomicUsize::new(0);
        let results: Vec<_> = (0..count).map(|_| OnceLock::new()).collect();
        let slots = results.chunks(claim_size);
        let batches = blob.chunks(claim_size * CHUNK_SIZE);
        std::thread::scope(|scope| {
            for _ in 0..active_workers {
                scope.spawn(|| {
                    loop {
                        let index = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some(bytes) = batches.clone().nth(index) else {
                            break;
                        };
                        let slots = slots.clone().nth(index).expect("Brotli batch slots");
                        for (slot, chunk) in slots.iter().zip(bytes.chunks(CHUNK_SIZE)) {
                            slot.get_or_init(|| compress(chunk, quality, 17));
                        }
                    }
                });
            }
        });
        results
            .into_iter()
            .map(|result| result.into_inner().expect("Brotli worker completed"))
            .collect()
    } else {
        encode(blob)
    };

    let compressed_len = chunks.iter().map(Vec::len).sum::<usize>();
    let mut framed = Vec::with_capacity(16 + chunks.len() * 4 + compressed_len);
    framed.extend_from_slice(
        &u32::try_from(CHUNK_SIZE)
            .expect("chunk size fits in u32")
            .to_le_bytes(),
    );
    framed.extend_from_slice(&(blob.len() as u64).to_le_bytes());
    framed.extend_from_slice(&count_field.to_le_bytes());
    for chunk in &chunks {
        framed.extend_from_slice(
            &u32::try_from(chunk.len())
                .expect("compressed chunk length fits in u32")
                .to_le_bytes(),
        );
    }
    for chunk in chunks {
        framed.extend_from_slice(&chunk);
    }
    framed
}
