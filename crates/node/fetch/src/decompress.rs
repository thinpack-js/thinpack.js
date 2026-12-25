//! Streaming `Content-Encoding` decoder chain (`gzip`, `deflate`, `br`).
//!
//! Handles RFC 9110 stacked encodings (e.g. `Content-Encoding: deflate, gzip`
//! unwrapped right-to-left) and both RFC 1950 zlib-wrapped and RFC 1951 raw
//! `deflate` streams per the WHATWG Fetch specification.

use std::io::{self, Write as _};

use brotli_decompressor::DecompressorWriter;
use flate2::write::{DeflateDecoder, MultiGzDecoder, ZlibDecoder};

const BROTLI_BUF_SIZE: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Gzip,
    Deflate,
    Brotli,
}

enum DeflateState {
    Probing(Vec<u8>),
    /// Zlib-wrapped stream that still keeps its initial bytes so a false-positive
    /// RFC 1950 header check on a raw deflate payload falls back cleanly.
    ZlibFirst {
        decoder: Box<ZlibDecoder<Vec<u8>>>,
        initial: Vec<u8>,
    },
    Zlib(Box<ZlibDecoder<Vec<u8>>>),
    Raw(Box<DeflateDecoder<Vec<u8>>>),
}

impl DeflateState {
    const fn new() -> Self {
        Self::Probing(Vec::new())
    }

    fn has_valid_zlib_header(bytes: &[u8]) -> bool {
        if bytes.len() < 2 {
            return false;
        }
        let cmf = bytes[0];
        let flg = bytes[1];
        let method_ok = (cmf & 0x0f) == 8;
        let window_ok = (cmf >> 4) <= 7;
        let check_ok = ((u16::from(cmf) << 8) | u16::from(flg)).is_multiple_of(31);
        method_ok && window_ok && check_ok
    }

    fn push(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        if input.is_empty() {
            return Ok(Vec::new());
        }
        match self {
            Self::Probing(buf) => {
                buf.extend_from_slice(input);
                if buf.len() < 2 {
                    return Ok(Vec::new());
                }
                let buffered = std::mem::take(buf);
                if Self::has_valid_zlib_header(&buffered) {
                    let mut decoder = Box::new(ZlibDecoder::new(Vec::new()));
                    if decoder.write_all(&buffered).is_ok() {
                        let out = std::mem::take(decoder.get_mut());
                        if out.is_empty() {
                            *self = Self::ZlibFirst {
                                decoder,
                                initial: buffered,
                            };
                        } else {
                            *self = Self::Zlib(decoder);
                        }
                        Ok(out)
                    } else {
                        let mut raw = Box::new(DeflateDecoder::new(Vec::new()));
                        raw.write_all(&buffered)?;
                        let out = std::mem::take(raw.get_mut());
                        *self = Self::Raw(raw);
                        Ok(out)
                    }
                } else {
                    let mut raw = Box::new(DeflateDecoder::new(Vec::new()));
                    raw.write_all(&buffered)?;
                    let out = std::mem::take(raw.get_mut());
                    *self = Self::Raw(raw);
                    Ok(out)
                }
            }
            Self::ZlibFirst { decoder, initial } => {
                if decoder.write_all(input).is_ok() {
                    let out = std::mem::take(decoder.get_mut());
                    if out.is_empty() {
                        initial.extend_from_slice(input);
                    } else {
                        let dec =
                            std::mem::replace(decoder, Box::new(ZlibDecoder::new(Vec::new())));
                        *self = Self::Zlib(dec);
                    }
                    Ok(out)
                } else {
                    let mut replay = std::mem::take(initial);
                    replay.extend_from_slice(input);
                    let mut raw = Box::new(DeflateDecoder::new(Vec::new()));
                    raw.write_all(&replay)?;
                    let out = std::mem::take(raw.get_mut());
                    *self = Self::Raw(raw);
                    Ok(out)
                }
            }
            Self::Zlib(decoder) => {
                decoder.write_all(input)?;
                Ok(std::mem::take(decoder.get_mut()))
            }
            Self::Raw(decoder) => {
                decoder.write_all(input)?;
                Ok(std::mem::take(decoder.get_mut()))
            }
        }
    }

    fn finish(self) -> io::Result<Vec<u8>> {
        match self {
            Self::Probing(buf) => {
                if buf.is_empty() {
                    return Ok(Vec::new());
                }
                let mut raw = DeflateDecoder::new(Vec::new());
                raw.write_all(&buf)?;
                raw.finish()
            }
            Self::ZlibFirst { decoder, initial } => {
                if let Ok(out) = decoder.finish() {
                    Ok(out)
                } else {
                    let mut raw = DeflateDecoder::new(Vec::new());
                    raw.write_all(&initial)?;
                    raw.finish()
                }
            }
            Self::Zlib(decoder) => decoder.finish(),
            Self::Raw(decoder) => decoder.finish(),
        }
    }
}

enum Stage {
    Gzip(Box<MultiGzDecoder<Vec<u8>>>),
    Deflate(DeflateState),
    Brotli(Box<DecompressorWriter<Vec<u8>>>),
}

impl Stage {
    fn from_encoding(encoding: Encoding) -> Self {
        match encoding {
            Encoding::Gzip => Self::Gzip(Box::new(MultiGzDecoder::new(Vec::new()))),
            Encoding::Deflate => Self::Deflate(DeflateState::new()),
            Encoding::Brotli => Self::Brotli(Box::new(DecompressorWriter::new(
                Vec::new(),
                BROTLI_BUF_SIZE,
            ))),
        }
    }

    fn push(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        if input.is_empty() {
            return Ok(Vec::new());
        }
        match self {
            Self::Gzip(decoder) => {
                decoder.write_all(input)?;
                Ok(std::mem::take(decoder.get_mut()))
            }
            Self::Deflate(state) => state.push(input),
            Self::Brotli(decoder) => {
                decoder.write_all(input)?;
                Ok(std::mem::take(decoder.get_mut()))
            }
        }
    }

    fn finish(self) -> io::Result<Vec<u8>> {
        match self {
            Self::Gzip(decoder) => decoder.finish(),
            Self::Deflate(state) => state.finish(),
            Self::Brotli(mut decoder) => {
                decoder.close()?;
                decoder.into_inner().map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "incomplete brotli stream")
                })
            }
        }
    }
}

/// Ordered pipeline of streaming content-encoding decoders.
pub(crate) struct DecoderChain {
    stages: Vec<Stage>,
    saw_bytes: bool,
}

impl DecoderChain {
    /// Parses `Content-Encoding` header values into a right-to-left decoder chain.
    ///
    /// Returns `None` if no encoding is present, all encodings are `identity`, or
    /// any coding token is unrecognized (pass-through per Fetch spec).
    pub(crate) fn from_headers<'a>(values: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let mut encodings = Vec::new();
        for header in values {
            for token in header.split(',') {
                let name = token.trim();
                if name.is_empty() || name.eq_ignore_ascii_case("identity") {
                    continue;
                }
                let encoding =
                    if name.eq_ignore_ascii_case("gzip") || name.eq_ignore_ascii_case("x-gzip") {
                        Encoding::Gzip
                    } else if name.eq_ignore_ascii_case("deflate") {
                        Encoding::Deflate
                    } else if name.eq_ignore_ascii_case("br") {
                        Encoding::Brotli
                    } else {
                        return None;
                    };
                encodings.push(encoding);
            }
        }
        if encodings.is_empty() {
            return None;
        }
        // Unwrap the outermost coding (last in the header list) first.
        encodings.reverse();
        let stages = encodings.into_iter().map(Stage::from_encoding).collect();
        Some(Self {
            stages,
            saw_bytes: false,
        })
    }

    /// Feeds compressed wire bytes through every stage and returns any newly
    /// available decoded output.
    pub(crate) fn push(&mut self, input: &[u8]) -> io::Result<Vec<u8>> {
        if input.is_empty() {
            return Ok(Vec::new());
        }
        self.saw_bytes = true;
        let mut current = self.stages[0].push(input)?;
        for stage in &mut self.stages[1..] {
            if current.is_empty() {
                break;
            }
            current = stage.push(&current)?;
        }
        Ok(current)
    }

    /// Finalizes all stages at stream EOF and returns any trailing buffered bytes.
    pub(crate) fn finish(self) -> io::Result<Vec<u8>> {
        if !self.saw_bytes {
            return Ok(Vec::new());
        }
        let mut carried = Vec::new();
        for mut stage in self.stages {
            let mut out = if carried.is_empty() {
                Vec::new()
            } else {
                stage.push(&carried)?
            };
            let tail = stage.finish()?;
            if out.is_empty() {
                out = tail;
            } else if !tail.is_empty() {
                out.extend_from_slice(&tail);
            }
            carried = out;
        }
        Ok(carried)
    }
}

/// One-shot helper used by the optional HTTP/2 fallback path.
pub(crate) fn decompress_all(encoding_header: &str, input: &[u8]) -> io::Result<Vec<u8>> {
    let Some(mut chain) = DecoderChain::from_headers([encoding_header]) else {
        return Ok(input.to_vec());
    };
    let mut out = chain.push(input)?;
    let tail = chain.finish()?;
    out.extend_from_slice(&tail);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use flate2::Compression;
    use flate2::write::{DeflateEncoder, GzEncoder, ZlibEncoder};

    use super::{DecoderChain, decompress_all};

    fn gzip_bytes(data: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn zlib_bytes(data: &[u8]) -> Vec<u8> {
        let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    fn raw_deflate_bytes(data: &[u8]) -> Vec<u8> {
        let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn decodes_gzip_multi_member_zlib_raw_deflate_brotli_and_stacked_streaming() {
        let payload = b"hello streaming fetch decompression! ".repeat(64);

        let mut multi_gz = gzip_bytes(&payload[..100]);
        multi_gz.extend_from_slice(&gzip_bytes(&payload[100..]));

        // Valid RFC 7932 uncompressed brotli stream encoding "hello brotli".
        let brotli_hello: Vec<u8> = vec![
            0x8b, 0x05, 0x80, b'h', b'e', b'l', b'l', b'o', b' ', b'b', b'r', b'o', b't', b'l',
            b'i', 0x03,
        ];

        let cases: &[(&str, Vec<u8>, &[u8])] = &[
            ("gzip", gzip_bytes(&payload), &payload),
            ("x-gzip", gzip_bytes(&payload), &payload),
            ("gzip", multi_gz, &payload),
            ("deflate", zlib_bytes(&payload), &payload),
            ("deflate", raw_deflate_bytes(&payload), &payload),
            ("deflate, gzip", gzip_bytes(&zlib_bytes(&payload)), &payload),
            ("br", brotli_hello, b"hello brotli"),
        ];

        for (header, wire, expected) in cases {
            assert_eq!(decompress_all(header, wire).unwrap(), *expected, "{header}");

            let mut chain = DecoderChain::from_headers([*header]).unwrap();
            let mut out = Vec::new();
            for chunk in wire.chunks(3) {
                out.extend_from_slice(&chain.push(chunk).unwrap());
            }
            out.extend_from_slice(&chain.finish().unwrap());
            assert_eq!(out, *expected, "streaming {header}");
        }
    }

    #[test]
    fn handles_empty_and_unknown_encodings() {
        assert!(DecoderChain::from_headers(["identity"]).is_none());
        assert!(DecoderChain::from_headers(["zstd"]).is_none());

        let chain = DecoderChain::from_headers(["gzip"]).unwrap();
        assert_eq!(chain.finish().unwrap(), b"");
    }
}
