use std::borrow::Cow;
use std::fmt;
use std::fs::File;
#[cfg(all(feature = "encode", unix))]
use std::fs::Permissions;
#[cfg(feature = "encode")]
use std::io::{BufWriter, IoSlice, Write};
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::Path;

mod chunked;
mod elf;
#[cfg(any(target_os = "macos", feature = "encode", test))]
mod macho;

use chunked::ChunkedBlob;
#[cfg(feature = "encode")]
pub use chunked::{compress_brotli, compress_chunked, try_compress_brotli, try_compress_chunked};

pub const MAGIC: u64 = u64::from_le_bytes(*b"THINPACK");

/// Payload format version 8 moves the VFS root to `/__thinpack__` and adds a
/// 1-byte manifest flags field (starting with `bytecode_cache`).
pub const FORMAT_VERSION: u32 = 8;

/// Maximum uncompressed payload blob length accepted by solid and unchunked
/// writers and readers.
///
/// Solid Brotli frames also carry their exact uncompressed length; this caps
/// legacy streams and rejects declared lengths that would exhaust memory.
pub const MAX_BLOB_LEN: u64 = 256 * 1024 * 1024;

/// Maximum uncompressed payload blob length accepted by chunked Brotli writers
/// and readers.
///
/// Individual chunks remain bounded by [`MAX_BLOB_LEN`], so lazy chunk
/// decompression stays memory-safe.
pub const MAX_CHUNKED_BLOB_LEN: u64 = 1024 * 1024 * 1024;

/// Checks that an uncompressed payload blob of `length` bytes fits the
/// payload format.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when `length` exceeds [`MAX_BLOB_LEN`].
pub fn check_blob_len(length: usize) -> Result<(), Error> {
    check_blob_len_u64(u64::try_from(length).unwrap_or(u64::MAX))
}

/// Checks that an uncompressed chunked payload blob of `length` bytes fits the
/// payload format.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when `length` exceeds [`MAX_CHUNKED_BLOB_LEN`].
pub fn check_chunked_blob_len(length: usize) -> Result<(), Error> {
    check_chunked_blob_len_u64(u64::try_from(length).unwrap_or(u64::MAX))
}

fn check_blob_len_u64(length: u64) -> Result<(), Error> {
    if length > MAX_BLOB_LEN {
        return Err(Error::Invalid(format!(
            "payload blob length {length} exceeds the {MAX_BLOB_LEN} byte (256 MiB) limit"
        )));
    }
    Ok(())
}

fn check_chunked_blob_len_u64(length: u64) -> Result<(), Error> {
    if length > MAX_CHUNKED_BLOB_LEN {
        return Err(Error::Invalid(format!(
            "payload blob length {length} exceeds the {MAX_CHUNKED_BLOB_LEN} byte (1 GiB) limit"
        )));
    }
    Ok(())
}

/// Runtime API level used when selecting templates with the same package version.
///
/// Level 2 added support for chunked Brotli payloads; level 3 requires payload
/// format version 8 (`/__thinpack__` VFS root and manifest flags); level 4 adds
/// optional VFS symlink records (`MANIFEST_FLAG_SYMLINKS`) and precompiled
/// `QuickJS` bytecode records (`MANIFEST_FLAG_BYTECODE`).
pub const TEMPLATE_API: &str = "4";

pub const TRAILER_LEN: usize = 24;
/// Dedicated ELF note section created by post-link payload injection.
pub const ELF_PAYLOAD_SECTION: &str = ".note.thinpack";
/// Dedicated Mach-O segment created by post-link payload injection.
pub const MACHO_INJECTED_SEGMENT: &str = "__THINPACK";
/// Legacy Mach-O segment populated by linker `-sectcreate`.
pub const MACHO_PAYLOAD_SEGMENT: &str = "__DATA_CONST";
pub const MACHO_PAYLOAD_SECTION: &str = "__thinpack";

/// Asset keys under this prefix belong to the runtime, not the user app.
pub const INTERNAL_ASSET_PREFIX: &str = "__thinpack/";
/// Payload asset carrying the WAMR shared library for WebAssembly apps.
pub const WASM_LIBRARY_ASSET: &str = "__thinpack/wasm/wamr";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Compression {
    None = 0,
    /// Solid Brotli stream prefixed with its uncompressed length.
    /// The value differs from the legacy un-prefixed stream (1).
    Brotli = 3,
    ChunkedBrotli = 2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PayloadCompression {
    None,
    Brotli,
    LegacyBrotli,
    ChunkedBrotli,
}

impl PayloadCompression {
    fn from_byte(byte: u8) -> Result<Self, Error> {
        match byte {
            0 => Ok(Self::None),
            1 => Ok(Self::LegacyBrotli),
            2 => Ok(Self::ChunkedBrotli),
            3 => Ok(Self::Brotli),
            other => Err(Error::Invalid(format!("unknown compression {other}"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileRecord {
    pub path: String,
    pub offset: u64,
    pub length: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRecord {
    pub key: String,
    pub offset: u64,
    pub length: u32,
}

/// Module format recorded in a payload [`FormatRecord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    CommonJs,
    Esm,
    Json,
    /// A Node-API native addon (`.node`) loaded as a shared library.
    Native,
}

impl Format {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::CommonJs => "commonjs",
            Self::Esm => "esm",
            Self::Json => "json",
            Self::Native => "native",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "commonjs" => Some(Self::CommonJs),
            "esm" => Some(Self::Esm),
            "json" => Some(Self::Json),
            "native" => Some(Self::Native),
            _ => None,
        }
    }
}

/// A file whose module format packing detected instead of deriving it from its
/// extension and package scope (a typeless `.js` written as an ES module).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatRecord {
    pub path: String,
    pub format: Format,
}

/// A symbolic link inside the virtual payload file system.
///
/// Both `path` and `target` are canonical POSIX paths under `/__thinpack__`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymlinkRecord {
    pub path: String,
    pub target: String,
}

/// Kind of precompiled `QuickJS` bytecode recorded in a payload [`BytecodeRecord`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BytecodeKind {
    /// Classic wrapped `CommonJS` factory script (`JS_TAG_FUNCTION_BYTECODE`).
    Script = 0,
    /// ECMAScript module (`JS_TAG_MODULE`).
    Module = 1,
}

impl BytecodeKind {
    fn from_byte(byte: u8) -> Result<Self, Error> {
        match byte {
            0 => Ok(Self::Script),
            1 => Ok(Self::Module),
            other => Err(Error::Invalid(format!("unknown bytecode kind {other}"))),
        }
    }
}

/// Precompiled `QuickJS` bytecode stored in the payload blob for a packed file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BytecodeRecord {
    pub path: String,
    pub kind: BytecodeKind,
    pub offset: u64,
    pub length: u32,
}

/// The template's JavaScript engine. One definition for the payload header, the
/// CLI, xtask and the generated build wiring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Backend {
    QuickJs = 0,
}

impl Backend {
    pub const ALL: [Self; 1] = [Self::QuickJs];

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        (value == "quickjs").then_some(Self::QuickJs)
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::QuickJs => "quickjs",
        }
    }

    #[must_use]
    pub const fn feature(self) -> &'static str {
        match self {
            Self::QuickJs => "backend-quickjs",
        }
    }

    #[must_use]
    pub const fn archive_suffix(self) -> &'static str {
        match self {
            Self::QuickJs => "",
        }
    }

    /// The engine description `thinpack-rt --version` prints.
    #[must_use]
    pub const fn engine(self) -> &'static str {
        match self {
            Self::QuickJs => "QuickJS-NG via rquickjs",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.pad(self.name())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub version: String,
    pub backend: Backend,
    pub capabilities_hash: u64,
}

/// Manifest flag bit indicating that packed executables enable on-disk `.qbc`
/// bytecode caching by default.
const MANIFEST_FLAG_BYTECODE_CACHE: u8 = 1 << 0;
/// Manifest flag bit indicating that a symlink table follows the flags byte.
const MANIFEST_FLAG_SYMLINKS: u8 = 1 << 1;
/// Manifest flag bit indicating that a precompiled bytecode table follows.
const MANIFEST_FLAG_BYTECODE: u8 = 1 << 2;
const MANIFEST_KNOWN_FLAGS: u8 =
    MANIFEST_FLAG_BYTECODE_CACHE | MANIFEST_FLAG_SYMLINKS | MANIFEST_FLAG_BYTECODE;

#[derive(Clone, Debug)]
pub struct Manifest {
    pub entry: String,
    pub capabilities: Vec<String>,
    /// Custom package `exports`/`imports` conditions (`--conditions`).
    pub conditions: Vec<String>,
    pub template: Template,
    pub files: Vec<FileRecord>,
    pub formats: Vec<FormatRecord>,
    pub assets: Vec<AssetRecord>,
    /// Virtual symbolic links resolved by the VFS at run time.
    pub symlinks: Vec<SymlinkRecord>,
    /// Precompiled `QuickJS` bytecode records embedded in the payload blob.
    pub bytecode: Vec<BytecodeRecord>,
    /// Whether packed executables enable on-disk `.qbc` bytecode caching by default.
    pub bytecode_cache: bool,
}

/// Minimum encoded byte sizes used to cap upfront `Vec::with_capacity`
/// allocations against remaining manifest bytes.
const MIN_STRING_BYTES: usize = 2;
const MIN_FILE_RECORD_BYTES: usize = MIN_STRING_BYTES + 8 + 4;
const MIN_FORMAT_RECORD_BYTES: usize = MIN_STRING_BYTES * 2;
const MIN_ASSET_RECORD_BYTES: usize = MIN_STRING_BYTES + 8 + 4;
const MIN_SYMLINK_RECORD_BYTES: usize = MIN_STRING_BYTES * 2;
const MIN_BYTECODE_RECORD_BYTES: usize = MIN_STRING_BYTES + 1 + 8 + 4;

impl Manifest {
    #[cfg(feature = "encode")]
    fn encoded_len(&self) -> usize {
        let mut total = 4
            + 4
            + 2
            + self.entry.len()
            + 2
            + self.template.version.len()
            + 2
            + self.template.backend.name().len()
            + 8;
        for capability in &self.capabilities {
            total += 2 + capability.len();
        }
        total += 4;
        for condition in &self.conditions {
            total += 2 + condition.len();
        }
        for file in &self.files {
            total += 2 + file.path.len() + 8 + 4;
        }
        total += 4;
        for format in &self.formats {
            total += 2 + format.path.len() + 2 + format.format.name().len();
        }
        total += 4;
        for asset in &self.assets {
            total += 2 + asset.key.len() + 8 + 4;
        }
        // Format version 8: 1-byte manifest flags field.
        total += 1;
        if !self.symlinks.is_empty() {
            total += 4;
            for symlink in &self.symlinks {
                total += 2 + symlink.path.len() + 2 + symlink.target.len();
            }
        }
        if !self.bytecode.is_empty() {
            total += 4;
            for record in &self.bytecode {
                total += 2 + record.path.len() + 1 + 8 + 4;
            }
        }
        total
    }

    /// # Errors
    ///
    /// Returns [`Error::Invalid`] when the manifest has more entries or a longer
    /// string than the payload format can encode.
    #[cfg(feature = "encode")]
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::with_capacity(self.encoded_len());
        push_count(&mut bytes, self.files.len(), "files")?;
        push_count(&mut bytes, self.capabilities.len(), "capabilities")?;
        push_string(&mut bytes, &self.entry)?;
        push_string(&mut bytes, &self.template.version)?;
        push_string(&mut bytes, self.template.backend.name())?;
        bytes.extend_from_slice(&self.template.capabilities_hash.to_le_bytes());
        for capability in &self.capabilities {
            push_string(&mut bytes, capability)?;
        }
        push_count(&mut bytes, self.conditions.len(), "conditions")?;
        for condition in &self.conditions {
            push_string(&mut bytes, condition)?;
        }
        for file in &self.files {
            push_string(&mut bytes, &file.path)?;
            bytes.extend_from_slice(&file.offset.to_le_bytes());
            bytes.extend_from_slice(&file.length.to_le_bytes());
        }
        push_count(&mut bytes, self.formats.len(), "formats")?;
        for format in &self.formats {
            push_string(&mut bytes, &format.path)?;
            push_string(&mut bytes, format.format.name())?;
        }
        push_count(&mut bytes, self.assets.len(), "assets")?;
        for asset in &self.assets {
            push_string(&mut bytes, &asset.key)?;
            bytes.extend_from_slice(&asset.offset.to_le_bytes());
            bytes.extend_from_slice(&asset.length.to_le_bytes());
        }
        let mut flags = 0u8;
        if self.bytecode_cache {
            flags |= MANIFEST_FLAG_BYTECODE_CACHE;
        }
        if !self.symlinks.is_empty() {
            flags |= MANIFEST_FLAG_SYMLINKS;
        }
        if !self.bytecode.is_empty() {
            flags |= MANIFEST_FLAG_BYTECODE;
        }
        bytes.push(flags);
        if !self.symlinks.is_empty() {
            push_count(&mut bytes, self.symlinks.len(), "symlinks")?;
            for symlink in &self.symlinks {
                push_string(&mut bytes, &symlink.path)?;
                push_string(&mut bytes, &symlink.target)?;
            }
        }
        if !self.bytecode.is_empty() {
            push_count(&mut bytes, self.bytecode.len(), "bytecode")?;
            for record in &self.bytecode {
                push_string(&mut bytes, &record.path)?;
                bytes.push(record.kind as u8);
                bytes.extend_from_slice(&record.offset.to_le_bytes());
                bytes.extend_from_slice(&record.length.to_le_bytes());
            }
        }
        Ok(bytes)
    }

    /// # Errors
    ///
    /// Returns [`Error::Invalid`] when the bytes are truncated, carry trailing
    /// data or encode a string that is not valid UTF-8.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut reader = Reader { bytes, index: 0 };
        let file_count = reader.u32()? as usize;
        let capability_count = reader.u32()? as usize;
        let entry = reader.string()?;
        let version = reader.string()?;
        let backend = reader.string()?;
        let backend = Backend::parse(&backend)
            .ok_or_else(|| Error::Invalid(format!("unknown backend `{backend}`")))?;
        let template = Template {
            version,
            backend,
            capabilities_hash: reader.u64()?,
        };

        let mut capabilities =
            Vec::with_capacity(capability_count.min(reader.remaining() / MIN_STRING_BYTES));
        for _ in 0..capability_count {
            capabilities.push(reader.string()?);
        }

        let condition_count = reader.u32()? as usize;
        let mut conditions =
            Vec::with_capacity(condition_count.min(reader.remaining() / MIN_STRING_BYTES));
        for _ in 0..condition_count {
            conditions.push(reader.string()?);
        }

        let mut files =
            Vec::with_capacity(file_count.min(reader.remaining() / MIN_FILE_RECORD_BYTES));
        for _ in 0..file_count {
            files.push(FileRecord {
                path: reader.string()?,
                offset: reader.u64()?,
                length: reader.u32()?,
            });
        }

        let format_count = reader.u32()? as usize;
        let mut formats =
            Vec::with_capacity(format_count.min(reader.remaining() / MIN_FORMAT_RECORD_BYTES));
        for _ in 0..format_count {
            let path = reader.string()?;
            let name = reader.string()?;
            let format = Format::parse(&name)
                .ok_or_else(|| Error::Invalid(format!("unknown format `{name}`")))?;
            formats.push(FormatRecord { path, format });
        }

        let asset_count = reader.u32()? as usize;
        let mut assets =
            Vec::with_capacity(asset_count.min(reader.remaining() / MIN_ASSET_RECORD_BYTES));
        for _ in 0..asset_count {
            assets.push(AssetRecord {
                key: reader.string()?,
                offset: reader.u64()?,
                length: reader.u32()?,
            });
        }

        let flags = reader.byte()?;
        if flags & !MANIFEST_KNOWN_FLAGS != 0 {
            return Err(Error::Invalid(format!(
                "unknown manifest flags {flags:#04x}"
            )));
        }
        let bytecode_cache = (flags & MANIFEST_FLAG_BYTECODE_CACHE) != 0;
        let symlinks = if (flags & MANIFEST_FLAG_SYMLINKS) != 0 {
            decode_symlinks(&mut reader)?
        } else {
            Vec::new()
        };
        let bytecode = if (flags & MANIFEST_FLAG_BYTECODE) != 0 {
            decode_bytecode(&mut reader)?
        } else {
            Vec::new()
        };

        if reader.index != bytes.len() {
            return Err(Error::Invalid("trailing manifest bytes".to_owned()));
        }
        Ok(Self {
            entry,
            capabilities,
            conditions,
            template,
            files,
            formats,
            assets,
            symlinks,
            bytecode,
            bytecode_cache,
        })
    }
}

fn decode_symlinks(reader: &mut Reader<'_>) -> Result<Vec<SymlinkRecord>, Error> {
    let symlink_count = reader.u32()? as usize;
    let mut symlinks =
        Vec::with_capacity(symlink_count.min(reader.remaining() / MIN_SYMLINK_RECORD_BYTES));
    for _ in 0..symlink_count {
        symlinks.push(SymlinkRecord {
            path: reader.string()?,
            target: reader.string()?,
        });
    }
    Ok(symlinks)
}

fn decode_bytecode(reader: &mut Reader<'_>) -> Result<Vec<BytecodeRecord>, Error> {
    let bytecode_count = reader.u32()? as usize;
    let mut bytecode =
        Vec::with_capacity(bytecode_count.min(reader.remaining() / MIN_BYTECODE_RECORD_BYTES));
    for _ in 0..bytecode_count {
        bytecode.push(BytecodeRecord {
            path: reader.string()?,
            kind: BytecodeKind::from_byte(reader.byte()?)?,
            offset: reader.u64()?,
            length: reader.u32()?,
        });
    }
    Ok(bytecode)
}

#[derive(Debug)]
pub struct Pack {
    pub manifest: Manifest,
    blob: PackBlob,
}

#[derive(Debug)]
enum PackBlob {
    Solid(Vec<u8>),
    Chunked(ChunkedBlob),
}

impl Pack {
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] when the payload framing is truncated or
    /// carries trailing data, or the manifest, solid Brotli stream or chunk
    /// table is invalid. Chunk contents are validated when read.
    pub fn read(payload: &[u8]) -> Result<Self, Error> {
        let (compression, manifest_bytes, blob_bytes) = split_payload(payload)?;
        let blob = match compression {
            PayloadCompression::None => {
                check_blob_len(blob_bytes.len())?;
                PackBlob::Solid(blob_bytes.to_vec())
            }
            PayloadCompression::Brotli => {
                let (declared_len, compressed) = split_brotli_frame(blob_bytes)?;
                PackBlob::Solid(decompress_brotli(
                    compressed,
                    compressed.len(),
                    Some(declared_len),
                )?)
            }
            PayloadCompression::LegacyBrotli => {
                PackBlob::Solid(decompress_brotli(blob_bytes, blob_bytes.len(), None)?)
            }
            PayloadCompression::ChunkedBrotli => PackBlob::Chunked(ChunkedBlob::read(blob_bytes)?),
        };

        Ok(Self {
            manifest: Manifest::decode(manifest_bytes)?,
            blob,
        })
    }

    #[must_use]
    pub fn slice_of(&self, file: &FileRecord) -> Option<Cow<'_, [u8]>> {
        self.slice(file.offset, file.length)
    }

    #[must_use]
    pub fn bytecode_slice(&self, record: &BytecodeRecord) -> Option<Cow<'_, [u8]>> {
        self.slice(record.offset, record.length)
    }

    #[must_use]
    pub fn asset(&self, key: &str) -> Option<Cow<'_, [u8]>> {
        let asset = self.manifest.assets.iter().find(|asset| asset.key == key)?;
        self.slice(asset.offset, asset.length)
    }

    pub fn asset_keys(&self) -> impl Iterator<Item = &str> {
        self.manifest.assets.iter().map(|asset| asset.key.as_str())
    }

    #[must_use]
    pub const fn blob_len(&self) -> usize {
        match &self.blob {
            PackBlob::Solid(bytes) => bytes.len(),
            PackBlob::Chunked(blob) => blob.len(),
        }
    }

    #[must_use]
    pub fn read_range(&self, range: Range<usize>) -> Option<Cow<'_, [u8]>> {
        match &self.blob {
            PackBlob::Solid(bytes) => bytes.get(range).map(Cow::Borrowed),
            PackBlob::Chunked(blob) => blob.slice(range),
        }
    }

    fn slice(&self, offset: u64, length: u32) -> Option<Cow<'_, [u8]>> {
        let start = usize::try_from(offset).ok()?;
        self.read_range(start..start.checked_add(length as usize)?)
    }
}

#[cfg(feature = "encode")]
struct PreparedPayload {
    header: [u8; 5],
    manifest: Vec<u8>,
    blob_len: [u8; 4],
    payload_len: u64,
}

#[cfg(feature = "encode")]
fn prepare_payload(
    manifest: &Manifest,
    blob: &[u8],
    compression: Compression,
) -> Result<PreparedPayload, Error> {
    check_payload_blob_len(blob, compression)?;
    let blob_len =
        u32::try_from(blob.len()).map_err(|_| Error::Invalid("blob too large".to_owned()))?;
    let manifest_bytes = manifest.encode()?;
    let manifest_len = u32::try_from(manifest_bytes.len())
        .map_err(|_| Error::Invalid("manifest too large".to_owned()))?;
    let mut header = [0u8; 5];
    header[0] = compression as u8;
    header[1..5].copy_from_slice(&manifest_len.to_le_bytes());
    let payload_len = (5usize + 4usize)
        .checked_add(manifest_bytes.len())
        .and_then(|length| length.checked_add(blob.len()))
        .and_then(|length| u64::try_from(length).ok())
        .ok_or_else(|| Error::Invalid("payload too large".to_owned()))?;
    Ok(PreparedPayload {
        header,
        manifest: manifest_bytes,
        blob_len: blob_len.to_le_bytes(),
        payload_len,
    })
}

#[cfg(feature = "encode")]
fn write_all_vectored(
    writer: &mut impl Write,
    mut bufs: &mut [IoSlice<'_>],
) -> std::io::Result<()> {
    IoSlice::advance_slices(&mut bufs, 0);
    while !bufs.is_empty() {
        match writer.write_vectored(bufs) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "failed to write whole payload buffer",
                ));
            }
            Ok(written) => IoSlice::advance_slices(&mut bufs, written),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(feature = "encode")]
fn trailer(payload_len: u64) -> [u8; TRAILER_LEN] {
    let mut trailer = [0u8; TRAILER_LEN];
    trailer[0..8].copy_from_slice(&payload_len.to_le_bytes());
    trailer[8..16].copy_from_slice(&MAGIC.to_le_bytes());
    trailer[16..20].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    trailer
}

/// The number of payload and artifact bytes a [`write_artifact`] call wrote.
#[cfg(feature = "encode")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArtifactSize {
    pub payload: u64,
    pub total: u64,
}

/// Assembles a payload from a manifest and its encoded blob. A
/// [`Compression::Brotli`] blob must be a framed stream from [`compress_brotli`].
///
/// # Errors
///
/// Returns [`Error::Invalid`] when the blob or the encoded manifest does not fit
/// the payload format, including an uncompressed [`Compression::None`] blob
/// larger than [`MAX_BLOB_LEN`].
#[cfg(feature = "encode")]
pub fn assemble(
    manifest: &Manifest,
    blob: &[u8],
    compression: Compression,
) -> Result<Vec<u8>, Error> {
    let prepared = prepare_payload(manifest, blob, compression)?;
    let capacity = usize::try_from(prepared.payload_len)
        .map_err(|_| Error::Invalid("payload too large".to_owned()))?;
    let mut payload = Vec::with_capacity(capacity);
    payload.extend_from_slice(&prepared.header);
    payload.extend_from_slice(&prepared.manifest);
    payload.extend_from_slice(&prepared.blob_len);
    payload.extend_from_slice(blob);
    Ok(payload)
}

#[cfg(feature = "encode")]
fn check_payload_blob_len(blob: &[u8], compression: Compression) -> Result<(), Error> {
    match compression {
        Compression::None => check_blob_len(blob.len()),
        Compression::Brotli => {
            let (declared, _) = split_brotli_frame(blob)?;
            check_blob_len_u64(declared)
        }
        Compression::ChunkedBrotli => {
            let header = blob
                .get(..16)
                .ok_or_else(|| Error::Invalid("invalid Brotli chunk table".to_owned()))?;
            let chunk_size = u64::from(u32::from_le_bytes(
                header[..4].try_into().expect("four bytes"),
            ));
            if chunk_size == 0 || chunk_size > MAX_BLOB_LEN {
                return Err(Error::Invalid("invalid Brotli chunk table".to_owned()));
            }
            let declared = u64::from_le_bytes(header[4..12].try_into().expect("eight bytes"));
            check_chunked_blob_len_u64(declared)
        }
    }
}

/// Writes a payload (header prefix and encoded blob, without a trailer) to `output`.
///
/// Streams directly without copying the blob or manifest into a second buffer.
/// A [`Compression::Brotli`] blob must be a framed stream from [`compress_brotli`].
///
/// # Errors
///
/// Returns [`Error::Invalid`] when the manifest or blob does not fit the payload
/// format, or when writing to `output` fails.
#[cfg(feature = "encode")]
pub fn write_payload(
    manifest: &Manifest,
    blob: &[u8],
    compression: Compression,
    output: &mut impl Write,
) -> Result<u64, Error> {
    let prepared = prepare_payload(manifest, blob, compression)?;
    let mut slices = [
        IoSlice::new(&prepared.header),
        IoSlice::new(&prepared.manifest),
        IoSlice::new(&prepared.blob_len),
        IoSlice::new(blob),
    ];
    write_all_vectored(output, &mut slices)
        .map_err(|error| Error::Invalid(format!("cannot write payload: {error}")))?;
    Ok(prepared.payload_len)
}

/// # Errors
///
/// Returns [`Error::Invalid`] when the payload is larger than `u64::MAX` bytes.
#[cfg(feature = "encode")]
pub fn append_to_binary(runtime: &[u8], payload: &[u8]) -> Result<Vec<u8>, Error> {
    let payload_len =
        u64::try_from(payload.len()).map_err(|_| Error::Invalid("payload too large".to_owned()))?;
    let mut binary = Vec::with_capacity(runtime.len() + 8 + payload.len() + TRAILER_LEN);
    binary.extend_from_slice(runtime);
    while binary.len() % 8 != 0 {
        binary.push(0);
    }
    binary.extend_from_slice(payload);
    binary.extend_from_slice(&trailer(payload_len));
    Ok(binary)
}

#[cfg(feature = "encode")]
const PACKED_MARKER_PREFIX_LEN: usize = 31;
/// XOR-masked copy of `"THINPACK_PACKED_MODE_MARKER_V1\0"` so the raw sentinel
/// never appears in `thinpack-pack`'s own `.rodata`.
#[cfg(feature = "encode")]
const PACKED_MARKER_MASK: u8 = 0x5A;
#[cfg(feature = "encode")]
const PACKED_MARKER_MASKED: [u8; PACKED_MARKER_PREFIX_LEN] = [
    b'T' ^ PACKED_MARKER_MASK,
    b'H' ^ PACKED_MARKER_MASK,
    b'I' ^ PACKED_MARKER_MASK,
    b'N' ^ PACKED_MARKER_MASK,
    b'P' ^ PACKED_MARKER_MASK,
    b'A' ^ PACKED_MARKER_MASK,
    b'C' ^ PACKED_MARKER_MASK,
    b'K' ^ PACKED_MARKER_MASK,
    b'_' ^ PACKED_MARKER_MASK,
    b'P' ^ PACKED_MARKER_MASK,
    b'A' ^ PACKED_MARKER_MASK,
    b'C' ^ PACKED_MARKER_MASK,
    b'K' ^ PACKED_MARKER_MASK,
    b'E' ^ PACKED_MARKER_MASK,
    b'D' ^ PACKED_MARKER_MASK,
    b'_' ^ PACKED_MARKER_MASK,
    b'M' ^ PACKED_MARKER_MASK,
    b'O' ^ PACKED_MARKER_MASK,
    b'D' ^ PACKED_MARKER_MASK,
    b'E' ^ PACKED_MARKER_MASK,
    b'_' ^ PACKED_MARKER_MASK,
    b'M' ^ PACKED_MARKER_MASK,
    b'A' ^ PACKED_MARKER_MASK,
    b'R' ^ PACKED_MARKER_MASK,
    b'K' ^ PACKED_MARKER_MASK,
    b'E' ^ PACKED_MARKER_MASK,
    b'R' ^ PACKED_MARKER_MASK,
    b'_' ^ PACKED_MARKER_MASK,
    b'V' ^ PACKED_MARKER_MASK,
    b'1' ^ PACKED_MARKER_MASK,
    PACKED_MARKER_MASK,
];

#[cfg(feature = "encode")]
pub(crate) fn packed_marker_prefix() -> [u8; PACKED_MARKER_PREFIX_LEN] {
    let mut out = [0u8; PACKED_MARKER_PREFIX_LEN];
    for (dst, &byte) in out.iter_mut().zip(&PACKED_MARKER_MASKED) {
        *dst = byte ^ PACKED_MARKER_MASK;
    }
    out
}

/// Locates the unique 32-byte packed-mode sentinel (`[prefix_31, state_byte]`)
/// inside `0..limit` and returns the file offset of its state byte (index 31).
#[cfg(feature = "encode")]
pub(crate) fn find_packed_marker_offset(
    file: &mut (impl Read + Seek),
    limit: u64,
) -> Result<Option<u64>, Error> {
    const CHUNK_LEN: usize = 64 * 1024;
    let prefix = packed_marker_prefix();
    let finder = memchr::memmem::Finder::new(&prefix);
    let needle_len = PACKED_MARKER_PREFIX_LEN + 1;
    if limit < needle_len as u64 {
        return Ok(None);
    }

    file.rewind()
        .map_err(|error| Error::Invalid(format!("cannot rewind template: {error}")))?;
    let mut remaining = limit;
    let mut offset = 0u64;
    let mut window = Vec::with_capacity(CHUNK_LEN + PACKED_MARKER_PREFIX_LEN);
    let mut buf = vec![0u8; CHUNK_LEN];
    let mut found: Option<u64> = None;

    while remaining > 0 {
        let to_read = usize::try_from(remaining.min(CHUNK_LEN as u64)).expect("chunk fits usize");
        let n = file
            .read(&mut buf[..to_read])
            .map_err(|error| Error::Invalid(format!("cannot scan template: {error}")))?;
        if n == 0 {
            break;
        }
        let window_start = offset - window.len() as u64;
        window.extend_from_slice(&buf[..n]);
        offset += n as u64;
        remaining -= n as u64;

        if window.len() >= needle_len {
            let scan_end = window.len() - 1;
            for idx in finder.find_iter(&window[..scan_end]) {
                if matches!(window[idx + PACKED_MARKER_PREFIX_LEN], 0 | 1) {
                    let state_offset = window_start + (idx + PACKED_MARKER_PREFIX_LEN) as u64;
                    if found.is_some() {
                        return Err(Error::Invalid(
                            "template contains multiple packed mode markers".to_owned(),
                        ));
                    }
                    found = Some(state_offset);
                }
            }
            let drop_len = window.len() - PACKED_MARKER_PREFIX_LEN;
            window.drain(..drop_len);
        }
    }
    Ok(found)
}

/// Streaming reader wrapper that flips the single packed-mode state byte to `1`
/// as the template bytes pass through it.
#[cfg(feature = "encode")]
pub(crate) struct PatchingReader<R> {
    inner: R,
    pos: u64,
    patch_offset: Option<u64>,
}

#[cfg(feature = "encode")]
impl<R> PatchingReader<R> {
    pub(crate) const fn new(inner: R, start_pos: u64, patch_offset: Option<u64>) -> Self {
        Self {
            inner,
            pos: start_pos,
            patch_offset,
        }
    }
}

#[cfg(feature = "encode")]
impl<R: Read> Read for PatchingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        if let Some(target) = self.patch_offset {
            let end = self.pos.saturating_add(n as u64);
            if target >= self.pos && target < end {
                let idx = usize::try_from(target - self.pos).expect("offset within read chunk");
                buf[idx] = 1;
            }
        }
        self.pos = self.pos.saturating_add(n as u64);
        Ok(n)
    }
}

/// Creates a sibling [`tempfile::NamedTempFile`] next to `output` with atomic
/// umask-respecting executable permissions (`0o777 & !umask` on Unix).
#[cfg(feature = "encode")]
pub(crate) fn create_temp_output(output: &Path) -> Result<tempfile::NamedTempFile, Error> {
    let dir = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".thinpack-").suffix(".tmp");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // `tempfile::Builder::permissions` passes mode to `open(2)`, so the kernel
        // applies `0o777 & !umask` atomically without chmod TOCTOU or umask races.
        builder.permissions(Permissions::from_mode(0o777));
    }
    builder.tempfile_in(dir).map_err(|error| {
        Error::Invalid(format!(
            "cannot create temporary output in {}: {error}",
            dir.display()
        ))
    })
}

/// Atomically replaces `output` with `temp`.
#[cfg(feature = "encode")]
pub(crate) fn persist_temp_output(
    temp: tempfile::NamedTempFile,
    output: &Path,
) -> Result<(), Error> {
    temp.persist(output).map(|_| ()).map_err(|error| {
        Error::Invalid(format!(
            "cannot write output {}: {}",
            output.display(),
            error.error
        ))
    })
}

/// Writes a runtime template and its payload atomically to `output` without
/// buffering the runtime binary. A [`Compression::Brotli`] blob must be a framed
/// stream from [`compress_brotli`].
///
/// - For 64-bit Mach-O templates (`MH_MAGIC_64`), the payload is injected into a
///   dedicated `__THINPACK,__thinpack` segment immediately before `__LINKEDIT`
///   and signed with a fresh SHA-256 ad-hoc `LC_CODE_SIGNATURE`.
/// - For 64-bit ELF templates (`\x7fELF`, `ELFCLASS64`), the payload is injected
///   into a dedicated non-alloc `SHT_NOTE` `.note.thinpack` section so `strip`
///   and `eu-strip` preserve the payload intact.
/// - For PE and other templates, the payload and trailer are appended.
///
/// In all cases, the packed-mode marker inside the template (if present) is
/// flipped to packed state and the output is written atomically via a sibling
/// temporary file and `rename`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when the manifest or blob does not fit the payload
/// format, an uncompressed [`Compression::None`] blob exceeds [`MAX_BLOB_LEN`],
/// a Mach-O or ELF template is malformed, or when a file cannot be opened, read,
/// written, or renamed.
#[cfg(feature = "encode")]
pub fn write_artifact(
    template: &Path,
    manifest: &Manifest,
    blob: &[u8],
    compression: Compression,
    output: &Path,
) -> Result<ArtifactSize, Error> {
    let prepared = prepare_payload(manifest, blob, compression)?;

    let mut template_file = File::open(template).map_err(|error| {
        Error::Invalid(format!(
            "cannot open template {}: {error}",
            template.display()
        ))
    })?;
    let slices = [
        IoSlice::new(&prepared.header),
        IoSlice::new(&prepared.manifest),
        IoSlice::new(&prepared.blob_len),
        IoSlice::new(blob),
    ];
    match detect_template_format(&mut template_file, template)? {
        TemplateFormat::Macho64 => {
            return macho::write_artifact_atomic(
                template,
                template_file,
                &slices,
                prepared.payload_len,
                output,
            );
        }
        TemplateFormat::Elf64 => {
            return elf::write_artifact_atomic(
                template,
                template_file,
                &slices,
                prepared.payload_len,
                output,
            );
        }
        TemplateFormat::Other => {}
    }

    let template_len = template_file
        .metadata()
        .map_err(|error| {
            Error::Invalid(format!(
                "cannot stat template {}: {error}",
                template.display()
            ))
        })?
        .len();
    let marker_offset = find_packed_marker_offset(&mut template_file, template_len)?;
    template_file.rewind().map_err(|error| {
        Error::Invalid(format!(
            "cannot read template {}: {error}",
            template.display()
        ))
    })?;

    let mut temp = create_temp_output(output)?;
    let write_error = |error: std::io::Error| {
        Error::Invalid(format!("cannot write output {}: {error}", output.display()))
    };
    let padding = ((8 - template_len % 8) % 8) as usize;
    {
        let mut writer = BufWriter::with_capacity(64 * 1024, &mut temp);
        let mut reader = PatchingReader::new(&mut template_file, 0, marker_offset);
        let copied = std::io::copy(&mut reader, &mut writer).map_err(|error| {
            Error::Invalid(format!(
                "cannot copy template {} to output {}: {error}",
                template.display(),
                output.display()
            ))
        })?;
        if copied != template_len {
            return Err(Error::Invalid(format!(
                "template {} was truncated while copying",
                template.display()
            )));
        }

        let pad_bytes = [0u8; 8];
        let trailer_bytes = trailer(prepared.payload_len);
        let mut trailer_slices = [
            IoSlice::new(&pad_bytes[..padding]),
            IoSlice::new(&prepared.header),
            IoSlice::new(&prepared.manifest),
            IoSlice::new(&prepared.blob_len),
            IoSlice::new(blob),
            IoSlice::new(&trailer_bytes),
        ];
        write_all_vectored(&mut writer, &mut trailer_slices).map_err(write_error)?;
        writer.flush().map_err(write_error)?;
    }
    drop(template_file);
    persist_temp_output(temp, output)?;

    let total = template_len
        .checked_add(padding as u64)
        .and_then(|total| total.checked_add(prepared.payload_len))
        .and_then(|total| total.checked_add(TRAILER_LEN as u64))
        .ok_or_else(|| Error::Invalid("artifact too large".to_owned()))?;
    Ok(ArtifactSize {
        payload: prepared.payload_len,
        total,
    })
}

/// Writes a signed 64-bit Mach-O executable with an embedded payload.
///
/// Injects `payload` into a dedicated `__THINPACK,__thinpack` segment, shifts
/// all `__LINKEDIT` offsets, appends a pure-Rust SHA-256 ad-hoc
/// `LC_CODE_SIGNATURE`, and writes the result atomically to `output`.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when `template` is not a supported 64-bit Mach-O
/// executable, lacks sufficient header padding for the new load command, or
/// cannot be read or written.
#[cfg(feature = "encode")]
pub fn write_macho_artifact(
    template: &Path,
    payload: &[u8],
    output: &Path,
) -> Result<ArtifactSize, Error> {
    let payload_len =
        u64::try_from(payload.len()).map_err(|_| Error::Invalid("payload too large".to_owned()))?;
    let template_file = File::open(template).map_err(|error| {
        Error::Invalid(format!(
            "cannot open template {}: {error}",
            template.display()
        ))
    })?;
    let slices = [IoSlice::new(payload)];
    macho::write_artifact_atomic(template, template_file, &slices, payload_len, output)
}

/// Pure-Rust in-memory Mach-O 64-bit payload injection and SHA-256 ad-hoc
/// signing.
///
/// Inserts a read-only `__THINPACK,__thinpack` segment right before
/// `__LINKEDIT`, strips any existing trailing `LC_CODE_SIGNATURE`, updates all
/// `__LINKEDIT` offsets across load commands, and appends a fresh SHA-256
/// ad-hoc `LC_CODE_SIGNATURE` using `identifier` as the `CodeDirectory`
/// identifier.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when `template` is not a supported 64-bit Mach-O
/// binary, already contains a thinpack payload, or lacks header padding.
#[cfg(feature = "encode")]
pub fn inject_macho_payload(
    template: &[u8],
    payload: &[u8],
    identifier: &str,
) -> Result<Vec<u8>, Error> {
    macho::inject_bytes(template, payload, identifier)
}

#[cfg(feature = "encode")]
enum TemplateFormat {
    Macho64,
    Elf64,
    Other,
}

#[cfg(feature = "encode")]
fn detect_template_format(file: &mut File, path: &Path) -> Result<TemplateFormat, Error> {
    let read_error = |error: std::io::Error| {
        Error::Invalid(format!("cannot read template {}: {error}", path.display()))
    };
    let len = file.metadata().map_err(read_error)?.len();
    if len < 6 {
        return Ok(TemplateFormat::Other);
    }
    let mut prefix = [0u8; 6];
    file.read_exact(&mut prefix).map_err(read_error)?;
    file.rewind().map_err(read_error)?;
    if u32::from_le_bytes(prefix[0..4].try_into().expect("4 bytes")) == macho::MH_MAGIC_64 {
        return Ok(TemplateFormat::Macho64);
    }
    if prefix[0..4] == object::elf::ELFMAG
        && prefix[4] == object::elf::ELFCLASS64.0
        && (prefix[5] == object::elf::ELFDATA2LSB.0 || prefix[5] == object::elf::ELFDATA2MSB.0)
    {
        return Ok(TemplateFormat::Elf64);
    }
    Ok(TemplateFormat::Other)
}

/// Reads the embedded payload from the currently executing binary.
///
/// On Linux this opens `/proc/self/exe` directly, avoiding `readlink` + path
/// reopen TOCTOU and working transparently for `memfd_create`/`fexecve` binaries.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when the current executable cannot be opened or
/// read, or when its embedded payload is malformed.
pub fn read_from_current_executable() -> Result<Option<Pack>, Error> {
    #[cfg(target_os = "linux")]
    {
        let proc_exe = Path::new("/proc/self/exe");
        match open_executable(proc_exe) {
            Ok((file, payload)) => {
                return payload
                    .map(|payload| read_payload_from_file(file, payload, proc_exe))
                    .transpose();
            }
            Err(_) if !proc_exe.exists() => {}
            Err(error) => return Err(error),
        }
    }
    let path = std::env::current_exe()
        .map_err(|error| Error::Invalid(format!("cannot locate current executable: {error}")))?;
    read_from_executable(&path)
}

/// Reads the raw payload compression header byte from a packed executable.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when the executable cannot be opened or read, or
/// its embedded payload framing is malformed.
pub fn read_payload_compression(path: &Path) -> Result<Option<u8>, Error> {
    let (mut file, Some(payload)) = open_executable(path)? else {
        return Ok(None);
    };
    if payload.len == 0 {
        return Err(Error::Invalid("unexpected end of payload".to_owned()));
    }
    let mut byte = [0u8; 1];
    file.seek(SeekFrom::Start(payload.start))
        .and_then(|_| file.read_exact(&mut byte))
        .map_err(|error| executable_error(path, &error))?;
    Ok(Some(byte[0]))
}

/// # Errors
///
/// Returns [`Error::Invalid`] when the executable cannot be opened or read, when
/// its trailer points past the end of the file or when the embedded payload does
/// not decode.
pub fn read_from_executable(path: &Path) -> Result<Option<Pack>, Error> {
    let (file, payload) = open_executable(path)?;
    payload
        .map(|payload| read_payload_from_file(file, payload, path))
        .transpose()
}

/// Reads only the manifest embedded in an executable.
///
/// This is for callers that need the template identity or capability list, not
/// the module sources; unlike [`read_from_executable`] it does not decompress the
/// blob.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when the executable cannot be opened or read, when
/// its trailer or payload framing is invalid, or when the manifest does not decode.
pub fn read_manifest_from_executable(path: &Path) -> Result<Option<Manifest>, Error> {
    let (mut file, payload) = open_executable(path)?;
    payload
        .map(|payload| read_payload_manifest(&mut file, payload, path))
        .transpose()
}

/// Reads only the manifest and stored payload length from an already-open
/// packed artifact without reopening the file or decompressing the blob.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when no embedded payload is found, the payload
/// framing is truncated or invalid, reading fails, or the manifest does not decode.
pub fn read_manifest_summary_from_file(
    file: &mut File,
    file_len: u64,
) -> Result<(Manifest, u64), Error> {
    let io_error = |error: &std::io::Error| Error::Invalid(error.to_string());
    let payload = locate_payload(file, file_len, io_error)?
        .ok_or_else(|| Error::Invalid("no thinpack payload".to_owned()))?;
    let (_, manifest, _, _) = read_payload_header(file, payload, io_error)?;
    Ok((manifest, payload.len))
}

fn read_payload_header(
    file: &mut (impl Read + Seek),
    payload: PayloadLocation,
    io_error: impl Fn(&std::io::Error) -> Error,
) -> Result<(PayloadCompression, Manifest, u64, u64), Error> {
    let mut header = [0; 5];
    if payload.len < (header.len() + 4) as u64 {
        return Err(Error::Invalid("unexpected end of payload".to_owned()));
    }
    file.seek(SeekFrom::Start(payload.start))
        .and_then(|_| file.read_exact(&mut header))
        .map_err(|error| io_error(&error))?;
    let compression = PayloadCompression::from_byte(header[0])?;
    let manifest_len = u32::from_le_bytes(header[1..].try_into().expect("4 bytes"));
    let blob_length_offset = header.len() as u64 + u64::from(manifest_len);
    let blob_offset = blob_length_offset + 4;
    if blob_offset > payload.len {
        return Err(Error::Invalid(
            "manifest exceeds the payload size".to_owned(),
        ));
    }

    let manifest_len = manifest_len as usize;
    let mut manifest_and_blob_len = vec![0; manifest_len + 4];
    file.read_exact(&mut manifest_and_blob_len)
        .map_err(|error| io_error(&error))?;
    let (manifest_bytes, blob_length) = manifest_and_blob_len.split_at(manifest_len);
    let blob_len = u64::from(u32::from_le_bytes(blob_length.try_into().expect("4 bytes")));
    if payload.len - blob_offset != blob_len {
        return Err(Error::Invalid(
            "blob length does not match the payload size".to_owned(),
        ));
    }

    let absolute_blob_offset = payload
        .start
        .checked_add(blob_offset)
        .ok_or_else(|| Error::Invalid("payload offset overflow".to_owned()))?;
    Ok((
        compression,
        Manifest::decode(manifest_bytes)?,
        blob_len,
        absolute_blob_offset,
    ))
}

fn read_payload_manifest(
    file: &mut (impl Read + Seek),
    payload: PayloadLocation,
    path: &Path,
) -> Result<Manifest, Error> {
    read_payload_header(file, payload, |error| executable_error(path, error))
        .map(|(_, manifest, _, _)| manifest)
}

fn read_payload_from_file(
    mut file: File,
    payload: PayloadLocation,
    path: &Path,
) -> Result<Pack, Error> {
    let io_error = |error| executable_error(path, &error);
    let (compression, manifest, blob_len, blob_offset) =
        read_payload_header(&mut file, payload, |error| executable_error(path, error))?;
    let blob_len_usize = usize::try_from(blob_len)
        .map_err(|_| Error::Invalid("payload is too large for this platform".to_owned()))?;
    let blob = match compression {
        PayloadCompression::None => {
            check_blob_len_u64(blob_len)?;
            let mut bytes = vec![0; blob_len_usize];
            file.read_exact(&mut bytes).map_err(io_error)?;
            PackBlob::Solid(bytes)
        }
        PayloadCompression::Brotli => {
            if blob_len < chunked::SOLID_HEADER_LEN as u64 {
                return Err(Error::Invalid(
                    "unexpected end of brotli payload".to_owned(),
                ));
            }
            let mut length = [0; chunked::SOLID_HEADER_LEN];
            file.read_exact(&mut length).map_err(io_error)?;
            let declared_len = u64::from_le_bytes(length);
            let compressed_len = blob_len - chunked::SOLID_HEADER_LEN as u64;
            let compressed_len_usize = usize::try_from(compressed_len).unwrap_or(usize::MAX);
            PackBlob::Solid(decompress_brotli(
                file.take(compressed_len),
                compressed_len_usize,
                Some(declared_len),
            )?)
        }
        PayloadCompression::LegacyBrotli => PackBlob::Solid(decompress_brotli(
            file.take(blob_len),
            blob_len_usize,
            None,
        )?),
        PayloadCompression::ChunkedBrotli => PackBlob::Chunked(ChunkedBlob::read_from_file(
            file,
            blob_offset,
            blob_len_usize,
            io_error,
        )?),
    };
    Ok(Pack { manifest, blob })
}

fn split_brotli_frame(blob: &[u8]) -> Result<(u64, &[u8]), Error> {
    let Some((length, compressed)) = blob.split_at_checked(chunked::SOLID_HEADER_LEN) else {
        return Err(Error::Invalid(
            "unexpected end of brotli payload".to_owned(),
        ));
    };
    let length = u64::from_le_bytes(length.try_into().expect("8 bytes"));
    Ok((length, compressed))
}

fn decompress_brotli(
    compressed: impl Read,
    compressed_len: usize,
    declared_len: Option<u64>,
) -> Result<Vec<u8>, Error> {
    let limit = declared_len.unwrap_or(MAX_BLOB_LEN);
    if limit > MAX_BLOB_LEN {
        return Err(Error::Invalid(format!(
            "brotli blob length {limit} exceeds the {MAX_BLOB_LEN} byte (256 MiB) limit"
        )));
    }
    let expected = usize::try_from(limit)
        .map_err(|_| Error::Invalid("brotli blob is too large for this platform".to_owned()))?;
    let initial_capacity = if declared_len.is_some() {
        expected.min(compressed_len.saturating_mul(16).max(4 * 1024 * 1024))
    } else {
        compressed_len.saturating_mul(4).min(expected)
    };
    let mut output = Vec::with_capacity(initial_capacity);
    brotli_decompressor::Decompressor::new(compressed, 65536)
        .take(limit + 1)
        .read_to_end(&mut output)
        .map_err(|error| Error::Invalid(format!("brotli: {error}")))?;
    if let Some(declared_len) = declared_len {
        if output.len() != expected {
            return Err(Error::Invalid(format!(
                "brotli blob length {} does not match declared length {declared_len}",
                output.len()
            )));
        }
    } else if output.len() > expected {
        return Err(Error::Invalid(format!(
            "brotli blob exceeds the {MAX_BLOB_LEN} byte (256 MiB) limit"
        )));
    }
    Ok(output)
}

#[derive(Clone, Copy, Debug)]
struct PayloadLocation {
    start: u64,
    len: u64,
}

fn read_trailer_payload_location(
    file: &mut (impl Read + Seek),
    file_len: u64,
    io_error: impl Fn(&std::io::Error) -> Error,
) -> Result<Option<PayloadLocation>, Error> {
    let Some(trailer_start) = file_len.checked_sub(TRAILER_LEN as u64) else {
        return Ok(None);
    };
    let mut trailer = [0u8; TRAILER_LEN];
    file.seek(SeekFrom::Start(trailer_start))
        .and_then(|_| file.read_exact(&mut trailer))
        .map_err(|error| io_error(&error))?;
    let Some(payload_len) = parse_trailer(&trailer)? else {
        return Ok(None);
    };
    let start = trailer_start
        .checked_sub(payload_len)
        .ok_or_else(|| Error::Invalid("payload length exceeds the executable size".to_owned()))?;
    Ok(Some(PayloadLocation {
        start,
        len: payload_len,
    }))
}

fn locate_payload(
    file: &mut (impl Read + Seek),
    length: u64,
    io_error: impl Fn(&std::io::Error) -> Error + Copy,
) -> Result<Option<PayloadLocation>, Error> {
    if let Some(payload) = elf::payload_location(file, length, io_error)? {
        return Ok(Some(payload));
    }
    if let Some(payload) = read_trailer_payload_location(file, length, io_error)? {
        return Ok(Some(payload));
    }
    #[cfg(any(target_os = "macos", feature = "encode", test))]
    if let Some(payload) = macho::payload_location(file, length, io_error)? {
        return Ok(Some(payload));
    }
    Ok(None)
}

fn open_executable(path: &Path) -> Result<(File, Option<PayloadLocation>), Error> {
    let io_error = |error: &std::io::Error| executable_error(path, error);
    let mut file = File::open(path).map_err(|error| io_error(&error))?;
    let length = file.metadata().map_err(|error| io_error(&error))?.len();
    if length < TRAILER_LEN as u64 {
        return Ok((file, None));
    }
    let payload = locate_payload(&mut file, length, io_error)?;
    Ok((file, payload))
}

fn executable_error(path: &Path, error: &std::io::Error) -> Error {
    Error::Invalid(format!("{}: {error}", path.display()))
}

fn split_payload(payload: &[u8]) -> Result<(PayloadCompression, &[u8], &[u8]), Error> {
    let mut reader = Reader {
        bytes: payload,
        index: 0,
    };
    let compression = PayloadCompression::from_byte(reader.byte()?)?;
    let manifest_len = reader.u32()? as usize;
    let manifest_bytes = reader.take(manifest_len)?;
    let blob_len = reader.u32()? as usize;
    let blob_bytes = reader.take(blob_len)?;
    if reader.index != payload.len() {
        return Err(Error::Invalid("trailing payload bytes".to_owned()));
    }
    Ok((compression, manifest_bytes, blob_bytes))
}

fn parse_trailer(trailer: &[u8]) -> Result<Option<u64>, Error> {
    if trailer.len() != TRAILER_LEN {
        return Ok(None);
    }
    let length = u64::from_le_bytes(trailer[0..8].try_into().expect("8 bytes"));
    let magic = u64::from_le_bytes(trailer[8..16].try_into().expect("8 bytes"));
    if magic != MAGIC {
        return Ok(None);
    }
    let version = u32::from_le_bytes(trailer[16..20].try_into().expect("4 bytes"));
    if version != FORMAT_VERSION {
        return Err(Error::Invalid(format!(
            "unsupported payload format version {version} (expected {FORMAT_VERSION}); \
             re-pack the application with the matching thinpack version"
        )));
    }
    Ok(Some(length))
}

#[must_use]
pub fn trailer_payload_len(trailer: &[u8]) -> Option<u64> {
    parse_trailer(trailer).ok().flatten()
}

#[derive(Debug)]
pub enum Error {
    Invalid(String),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

struct Reader<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> Reader<'a> {
    const fn remaining(&self) -> usize {
        self.bytes.len() - self.index
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], Error> {
        let end = self
            .index
            .checked_add(length)
            .filter(|end| *end <= self.bytes.len())
            .ok_or_else(|| Error::Invalid("unexpected end of payload".to_owned()))?;
        let slice = &self.bytes[self.index..end];
        self.index = end;
        Ok(slice)
    }

    fn byte(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, Error> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes(bytes.try_into().expect("4 bytes")))
    }

    fn u64(&mut self) -> Result<u64, Error> {
        let bytes = self.take(8)?;
        Ok(u64::from_le_bytes(bytes.try_into().expect("8 bytes")))
    }

    fn string(&mut self) -> Result<String, Error> {
        let length = u16::from_le_bytes(self.take(2)?.try_into().expect("2 bytes")) as usize;
        let bytes = self.take(length)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| Error::Invalid("path is not valid UTF-8".to_owned()))
    }
}

#[cfg(feature = "encode")]
fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

#[cfg(feature = "encode")]
fn push_count(bytes: &mut Vec<u8>, count: usize, field: &str) -> Result<(), Error> {
    let count = u32::try_from(count)
        .map_err(|_| Error::Invalid(format!("too many {field} for the manifest format")))?;
    push_u32(bytes, count);
    Ok(())
}

#[cfg(feature = "encode")]
fn push_string(bytes: &mut Vec<u8>, value: &str) -> Result<(), Error> {
    let length = u16::try_from(value.len())
        .map_err(|_| Error::Invalid(format!("`{value}` is longer than 64 KiB")))?;
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(value.as_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "encode")]
    fn manifest() -> Manifest {
        Manifest {
            entry: "/__thinpack__/main.js".to_owned(),
            capabilities: vec!["console".to_owned(), "process".to_owned()],
            conditions: Vec::new(),
            template: Template {
                version: "0.1.0".to_owned(),
                backend: Backend::QuickJs,
                capabilities_hash: 42,
            },
            formats: Vec::new(),
            files: vec![
                FileRecord {
                    path: "/__thinpack__/main.js".to_owned(),
                    offset: 0,
                    length: 4,
                },
                FileRecord {
                    path: "/__thinpack__/package.json".to_owned(),
                    offset: 4,
                    length: 2,
                },
            ],
            assets: vec![AssetRecord {
                key: "greeting".to_owned(),
                offset: 6,
                length: 5,
            }],
            symlinks: Vec::new(),
            bytecode: Vec::new(),
            bytecode_cache: true,
        }
    }

    #[cfg(feature = "encode")]
    #[test]
    fn payload_roundtrip() {
        let manifest = manifest();
        let payload = assemble(&manifest, b"main{}hello", Compression::None).unwrap();
        let pack = Pack::read(&payload).unwrap();
        assert_eq!(pack.manifest.entry, "/__thinpack__/main.js");
        assert!(pack.manifest.bytecode_cache);
        let files = &pack.manifest.files;
        assert_eq!(pack.slice_of(&files[0]), Some(Cow::Borrowed(&b"main"[..])));
        assert_eq!(pack.slice_of(&files[1]), Some(Cow::Borrowed(&b"{}"[..])));
        assert_eq!(pack.asset("greeting"), Some(Cow::Borrowed(&b"hello"[..])));
        assert_eq!(pack.asset_keys().collect::<Vec<_>>(), vec!["greeting"]);

        let mut no_cache = manifest.clone();
        no_cache.bytecode_cache = false;
        let payload = assemble(&no_cache, b"main{}hello", Compression::None).unwrap();
        let pack = Pack::read(&payload).unwrap();
        assert!(!pack.manifest.bytecode_cache);
        assert_eq!(pack.manifest.symlinks, Vec::new());

        // Empty symlink list writes no trailing table; non-empty sets the flag and roundtrips.
        let without_symlinks = manifest.encode().unwrap();
        assert_eq!(
            *without_symlinks.last().unwrap(),
            MANIFEST_FLAG_BYTECODE_CACHE
        );

        let mut with_symlinks = manifest;
        with_symlinks.symlinks = vec![
            SymlinkRecord {
                path: "/__thinpack__/node_modules/shared".to_owned(),
                target: "/__thinpack__/node_modules/.pnpm/shared@1.0.0/node_modules/shared"
                    .to_owned(),
            },
            SymlinkRecord {
                path: "/__thinpack__/link.js".to_owned(),
                target: "/__thinpack__/real/target.js".to_owned(),
            },
        ];
        let encoded = with_symlinks.encode().unwrap();
        let decoded = Manifest::decode(&encoded).unwrap();
        assert_eq!(decoded.symlinks, with_symlinks.symlinks);
        assert!(decoded.bytecode_cache);

        // Corrupted symlink count must be rejected without OOM.
        let mut truncated = without_symlinks.clone();
        *truncated.last_mut().unwrap() = MANIFEST_FLAG_BYTECODE_CACHE | MANIFEST_FLAG_SYMLINKS;
        truncated.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(Manifest::decode(&truncated).is_err());

        // Bytecode table roundtrips both alone and alongside symlinks, and stays OOM-safe.
        let mut with_bytecode = with_symlinks;
        with_bytecode.bytecode = vec![
            BytecodeRecord {
                path: "/__thinpack__/main.js".to_owned(),
                kind: BytecodeKind::Script,
                offset: 0,
                length: 4,
            },
            BytecodeRecord {
                path: "/__thinpack__/esm.mjs".to_owned(),
                kind: BytecodeKind::Module,
                offset: 4,
                length: 2,
            },
        ];
        let encoded = with_bytecode.encode().unwrap();
        let decoded = Manifest::decode(&encoded).unwrap();
        assert_eq!(decoded.bytecode, with_bytecode.bytecode);
        assert_eq!(decoded.symlinks, with_bytecode.symlinks);

        let mut bc_only = self::manifest();
        bc_only.bytecode = vec![BytecodeRecord {
            path: "/__thinpack__/main.js".to_owned(),
            kind: BytecodeKind::Script,
            offset: 0,
            length: 4,
        }];
        let payload = assemble(&bc_only, b"main{}hello", Compression::None).unwrap();
        let pack = Pack::read(&payload).unwrap();
        assert_eq!(pack.manifest.bytecode, bc_only.bytecode);
        assert_eq!(
            pack.bytecode_slice(&pack.manifest.bytecode[0]),
            Some(Cow::Borrowed(&b"main"[..]))
        );

        let mut truncated_bc = without_symlinks;
        *truncated_bc.last_mut().unwrap() = MANIFEST_FLAG_BYTECODE_CACHE | MANIFEST_FLAG_BYTECODE;
        truncated_bc.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(Manifest::decode(&truncated_bc).is_err());

        let mut bad_kind = bc_only.encode().unwrap();
        // Flip the single BytecodeKind byte inside the first bytecode record.
        let kind_index = bad_kind.len() - 13;
        assert_eq!(bad_kind[kind_index], BytecodeKind::Script as u8);
        bad_kind[kind_index] = 99;
        let err = Manifest::decode(&bad_kind)
            .expect_err("unknown bytecode kind must fail")
            .to_string();
        assert!(err.contains("unknown bytecode kind 99"), "{err}");
    }

    #[cfg(feature = "encode")]
    #[test]
    fn manifest_rejects_unknown_flags() {
        let mut bytes = manifest().encode().expect("manifest fits the format");
        *bytes.last_mut().expect("flags byte") = 0x80;
        let error = Manifest::decode(&bytes)
            .expect_err("unknown manifest flags must be rejected")
            .to_string();
        assert!(error.contains("unknown manifest flags"), "{error}");
    }

    #[test]
    fn backend_display_honors_width_and_alignment() {
        assert_eq!(format!("{}", Backend::QuickJs), "quickjs");
        assert_eq!(format!("{:<8}", Backend::QuickJs), "quickjs ");
        assert_eq!(format!("{:>8}", Backend::QuickJs), " quickjs");
        assert_eq!(format!("{:.5}", Backend::QuickJs), "quick");
    }

    #[cfg(feature = "encode")]
    #[test]
    fn chunked_reads_borrow_within_chunks_and_copy_across_them() {
        use chunked::CHUNK_SIZE;

        let bytes = [
            vec![b'a'; CHUNK_SIZE],
            vec![b'b'; CHUNK_SIZE],
            vec![b'c'; 5],
        ]
        .concat();
        let framed = compress_chunked(&bytes, 2);
        let payload = assemble(&manifest(), &framed, Compression::ChunkedBrotli).unwrap();
        let pack = Pack::read(&payload).unwrap();
        assert_eq!(pack.blob_len(), bytes.len());
        let first = pack.read_range(CHUNK_SIZE - 2..CHUNK_SIZE).unwrap();
        assert!(matches!(first, Cow::Borrowed(b"aa")));
        let across = pack.read_range(CHUNK_SIZE - 2..bytes.len()).unwrap();
        assert!(matches!(across, Cow::Owned(_)));
        assert_eq!(&*across, &bytes[CHUNK_SIZE - 2..]);
        assert!(matches!(
            pack.read_range(bytes.len()..bytes.len()),
            Some(Cow::Borrowed(b""))
        ));
        assert!(pack.read_range(bytes.len()..bytes.len() + 1).is_none());

        let empty = compress_chunked(&[], 6);
        let payload = assemble(&manifest(), &empty, Compression::ChunkedBrotli).unwrap();
        let pack = Pack::read(&payload).unwrap();
        assert_eq!(pack.blob_len(), 0);
        assert!(matches!(pack.read_range(0..0), Some(Cow::Borrowed(b""))));
    }

    #[cfg(feature = "encode")]
    #[test]
    fn bad_chunk_streams_are_detected_on_access() {
        use chunked::CHUNK_SIZE;

        let bytes = vec![b'x'; CHUNK_SIZE + 1];
        let mut framed = compress_chunked(&bytes, 6);
        let first_chunk_len = u32::from_le_bytes(framed[16..20].try_into().unwrap()) as usize;
        framed[24 + first_chunk_len..].fill(0xff);
        let payload = assemble(&manifest(), &framed, Compression::ChunkedBrotli).unwrap();
        let pack = Pack::read(&payload).unwrap();
        assert_eq!(pack.read_range(0..1).as_deref(), Some(&b"x"[..]));
        assert!(pack.read_range(CHUNK_SIZE..CHUNK_SIZE + 1).is_none());
    }

    #[cfg(feature = "encode")]
    #[test]
    fn manifest_read_ignores_the_blob() {
        let manifest = manifest();
        let blob = b"unread blob";
        let payload = assemble(&manifest, blob, Compression::None).unwrap();
        let location = PayloadLocation {
            start: 0,
            len: payload.len() as u64,
        };
        let prefix = &payload[..payload.len() - blob.len()];
        assert_eq!(
            read_payload_manifest(
                &mut std::io::Cursor::new(prefix),
                location,
                Path::new("app")
            )
            .unwrap()
            .encode()
            .unwrap(),
            manifest.encode().unwrap()
        );
    }

    #[test]
    fn reads_an_in_section_macho_payload() {
        use object::write::Object;
        use object::{Architecture, BinaryFormat, Endianness, SectionKind};

        for segment in [MACHO_INJECTED_SEGMENT, MACHO_PAYLOAD_SEGMENT] {
            let payload = b"macho-payload-bytes";
            let mut object = Object::new(
                BinaryFormat::MachO,
                Architecture::Aarch64,
                Endianness::Little,
            );
            let section = object.add_section(
                segment.as_bytes().to_vec(),
                MACHO_PAYLOAD_SECTION.as_bytes().to_vec(),
                SectionKind::ReadOnlyData,
            );
            object.append_section_data(section, payload, 8);
            let file = object.write().unwrap();
            let location = macho_payload_location(
                std::io::Cursor::new(&file),
                file.len() as u64,
                Path::new("app"),
            )
            .unwrap()
            .unwrap();
            let start = usize::try_from(location.start).unwrap();
            assert_eq!(location.len, payload.len() as u64);
            assert_eq!(&file[start..start + payload.len()], payload);
        }
    }

    fn macho_payload_location(
        mut reader: impl Read + Seek,
        length: u64,
        path: &Path,
    ) -> Result<Option<PayloadLocation>, Error> {
        macho::payload_location(&mut reader, length, |error| executable_error(path, error))
    }

    #[test]
    fn macho_payload_reader_validates_bounds_alignment_and_section_type() {
        use object::write::Object;
        use object::{Architecture, BinaryFormat, Endianness, SectionKind};

        let payload = b"macho-payload-bytes";
        let mut object = Object::new(
            BinaryFormat::MachO,
            Architecture::Aarch64,
            Endianness::Little,
        );
        let section = object.add_section(
            MACHO_INJECTED_SEGMENT.as_bytes().to_vec(),
            MACHO_PAYLOAD_SECTION.as_bytes().to_vec(),
            SectionKind::ReadOnlyData,
        );
        object.append_section_data(section, payload, 8);
        let valid = object.write().unwrap();
        let location = macho_payload_location(
            std::io::Cursor::new(&valid),
            valid.len() as u64,
            Path::new("app"),
        )
        .unwrap()
        .unwrap();

        // Truncated executable cutting into the payload section must fail bounds validation.
        let cut = usize::try_from(location.start + location.len - 4).unwrap();
        let truncated = &valid[..cut];
        let err = macho_payload_location(
            std::io::Cursor::new(truncated),
            truncated.len() as u64,
            Path::new("app"),
        )
        .expect_err("truncated Mach-O payload must be rejected")
        .to_string();
        assert!(err.contains("exceeds the executable size"), "{err}");

        // Misaligned offset inside the section_64 header must be rejected.
        // Locate the section_64 entry for "__thinpack" inside LC_SEGMENT_64.
        let sect_pos = valid
            .windows(MACHO_PAYLOAD_SECTION.len())
            .position(|window| window == MACHO_PAYLOAD_SECTION.as_bytes())
            .expect("section name in Mach-O");
        let mut misaligned = valid.clone();
        let old_offset =
            u32::from_le_bytes(misaligned[sect_pos + 48..sect_pos + 52].try_into().unwrap());
        misaligned[sect_pos + 48..sect_pos + 52].copy_from_slice(&(old_offset + 1).to_le_bytes());
        // Keep size within segment bounds so alignment check specifically triggers.
        misaligned[sect_pos + 40..sect_pos + 48]
            .copy_from_slice(&((payload.len() - 1) as u64).to_le_bytes());
        let align_err = macho_payload_location(
            std::io::Cursor::new(&misaligned),
            misaligned.len() as u64,
            Path::new("app"),
        )
        .expect_err("misaligned Mach-O payload must be rejected")
        .to_string();
        assert!(align_err.contains("aligned"), "{align_err}");

        // Zerofill payload section must be rejected.
        let mut zerofill = valid;
        zerofill[sect_pos + 64..sect_pos + 68].copy_from_slice(&1u32.to_le_bytes()); // S_ZEROFILL
        let zf_err = macho_payload_location(
            std::io::Cursor::new(&zerofill),
            zerofill.len() as u64,
            Path::new("app"),
        )
        .expect_err("zerofill Mach-O payload must be rejected")
        .to_string();
        assert!(zf_err.contains("zerofill"), "{zf_err}");
    }

    #[cfg(feature = "encode")]
    #[test]
    fn trailer_roundtrip() {
        let payload = b"payload-bytes".to_vec();
        let binary = append_to_binary(b"ELF-runtime", &payload).unwrap();
        let trailer = &binary[binary.len() - TRAILER_LEN..];
        assert_eq!(trailer_payload_len(trailer), Some(payload.len() as u64));
        assert!(trailer_payload_len(b"short").is_none());
        assert!(trailer_payload_len(&[0u8; TRAILER_LEN]).is_none());

        for mismatched_version in [6u32, 7u32, FORMAT_VERSION + 1] {
            let mut mismatched = trailer.to_vec();
            mismatched[16..20].copy_from_slice(&mismatched_version.to_le_bytes());
            assert!(trailer_payload_len(&mismatched).is_none());
            let error = parse_trailer(&mismatched)
                .expect_err("mismatched format version must return an error")
                .to_string();
            assert!(
                error.contains(&format!(
                    "unsupported payload format version {mismatched_version} (expected {FORMAT_VERSION})"
                )),
                "{error}"
            );
        }
    }

    #[cfg(feature = "encode")]
    #[test]
    fn manifest_rejects_trailing_bytes() {
        let mut bytes = manifest().encode().expect("manifest fits the format");
        bytes.push(0);
        assert!(Manifest::decode(&bytes).is_err());
    }

    #[test]
    fn manifest_decode_rejects_corrupted_counts_without_oom() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&u32::MAX.to_le_bytes()); // file_count
        bytes.extend_from_slice(&u32::MAX.to_le_bytes()); // capability_count
        // entry = ""
        bytes.extend_from_slice(&0u16.to_le_bytes());
        // version = ""
        bytes.extend_from_slice(&0u16.to_le_bytes());
        // backend = "quickjs"
        bytes.extend_from_slice(&7u16.to_le_bytes());
        bytes.extend_from_slice(b"quickjs");
        // capabilities_hash = 0
        bytes.extend_from_slice(&0u64.to_le_bytes());
        assert!(Manifest::decode(&bytes).is_err());
    }

    #[test]
    fn format_name_and_parse_roundtrip() {
        for (format, expected) in [
            (Format::CommonJs, "commonjs"),
            (Format::Esm, "esm"),
            (Format::Json, "json"),
            (Format::Native, "native"),
        ] {
            assert_eq!(format.name(), expected);
            assert_eq!(Format::parse(format.name()), Some(format));
        }
        assert_eq!(Format::parse(""), None);
        assert_eq!(Format::parse("module"), None);
        assert_eq!(Format::parse("ESM"), None);
    }

    #[test]
    fn reader_rejects_invalid_utf8_strings() {
        let mut reader = Reader {
            bytes: &[2, 0, 0xff, 0xfe],
            index: 0,
        };
        assert!(reader.string().is_err());
    }

    #[test]
    fn blob_length_limit_boundary_is_exact() {
        let limit = usize::try_from(MAX_BLOB_LEN).expect("payload limit fits usize");
        assert!(check_blob_len(limit).is_ok());
        let error = check_blob_len(limit + 1)
            .expect_err("length over the payload limit must be rejected")
            .to_string();
        assert_eq!(
            error,
            format!(
                "payload blob length {} exceeds the {MAX_BLOB_LEN} byte (256 MiB) limit",
                limit + 1
            )
        );
    }

    #[test]
    fn chunked_blob_length_limit_boundary_is_exact() {
        let solid_limit = usize::try_from(MAX_BLOB_LEN).expect("solid limit fits usize");
        let chunked_limit =
            usize::try_from(MAX_CHUNKED_BLOB_LEN).expect("chunked limit fits usize");
        assert!(check_chunked_blob_len(solid_limit + 1).is_ok());
        assert!(check_chunked_blob_len(chunked_limit).is_ok());
        let error = check_chunked_blob_len(chunked_limit + 1)
            .expect_err("length over the chunked payload limit must be rejected")
            .to_string();
        assert_eq!(
            error,
            format!(
                "payload blob length {} exceeds the {MAX_CHUNKED_BLOB_LEN} byte (1 GiB) limit",
                chunked_limit + 1
            )
        );

        let chunk_size = 128 * 1024u32;
        let header = |size: u32, len: u64, count: u32| {
            let mut bytes = Vec::with_capacity(16);
            bytes.extend_from_slice(&size.to_le_bytes());
            bytes.extend_from_slice(&len.to_le_bytes());
            bytes.extend_from_slice(&count.to_le_bytes());
            bytes
        };
        assert_eq!(
            chunked::parse_header(&header(
                chunk_size,
                MAX_CHUNKED_BLOB_LEN,
                u32::try_from(MAX_CHUNKED_BLOB_LEN / u64::from(chunk_size)).unwrap()
            ))
            .unwrap(),
            (
                chunk_size as usize,
                chunked_limit,
                chunked_limit / chunk_size as usize
            )
        );
        let over_error = chunked::parse_header(&header(chunk_size, MAX_CHUNKED_BLOB_LEN + 1, 0))
            .expect_err("chunked reader header over 1 GiB must be rejected")
            .to_string();
        assert!(over_error.contains("1 GiB"), "{over_error}");
        assert!(
            ChunkedBlob::read(&header(chunk_size, MAX_CHUNKED_BLOB_LEN + 1, 0))
                .expect_err("ChunkedBlob::read must reject lengths over 1 GiB")
                .to_string()
                .contains("1 GiB")
        );
        assert!(chunked::parse_header(&header(0, 1, 1)).is_err());
        assert!(
            chunked::parse_header(&header(u32::try_from(MAX_BLOB_LEN).unwrap() + 1, 1, 1)).is_err()
        );
    }

    #[cfg(feature = "encode")]
    #[test]
    fn compressed_frames_over_the_limit_are_rejected_by_header() {
        let limit = MAX_BLOB_LEN;
        let chunked_limit = MAX_CHUNKED_BLOB_LEN;
        assert!(check_payload_blob_len(&[], Compression::None).is_ok());

        let over_brotli = (limit + 1).to_le_bytes();
        let error = check_payload_blob_len(&over_brotli, Compression::Brotli)
            .expect_err("oversized solid Brotli header must be rejected")
            .to_string();
        assert!(error.contains("exceeds"), "{error}");
        assert!(check_payload_blob_len(&limit.to_le_bytes(), Compression::Brotli).is_ok());

        let mut chunked_header = Vec::new();
        chunked_header.extend_from_slice(&(128 * 1024u32).to_le_bytes());
        chunked_header.extend_from_slice(&(chunked_limit + 1).to_le_bytes());
        chunked_header.extend_from_slice(&0u32.to_le_bytes());
        let error = check_payload_blob_len(&chunked_header, Compression::ChunkedBrotli)
            .expect_err("oversized chunked header must be rejected")
            .to_string();
        assert!(error.contains("exceeds"), "{error}");
        chunked_header[4..12].copy_from_slice(&(limit + 1).to_le_bytes());
        assert!(check_payload_blob_len(&chunked_header, Compression::ChunkedBrotli).is_ok());
        chunked_header[4..12].copy_from_slice(&chunked_limit.to_le_bytes());
        assert!(check_payload_blob_len(&chunked_header, Compression::ChunkedBrotli).is_ok());
        chunked_header[..4].copy_from_slice(&0u32.to_le_bytes());
        assert!(check_payload_blob_len(&chunked_header, Compression::ChunkedBrotli).is_err());
        chunked_header[..4].copy_from_slice(&(u32::try_from(limit).unwrap() + 1).to_le_bytes());
        assert!(check_payload_blob_len(&chunked_header, Compression::ChunkedBrotli).is_err());
    }
}
