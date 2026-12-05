use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use thinpack_resolve::Format;

pub const MAGIC: u64 = u64::from_le_bytes(*b"THINPACK");

pub const FORMAT_VERSION: u32 = 6;

/// Runtime API level used when selecting templates with the same package version.
pub const TEMPLATE_API: &str = "1";

pub const TRAILER_LEN: usize = 24;
pub const MACHO_PAYLOAD_SEGMENT: &str = "__DATA_CONST";
pub const MACHO_PAYLOAD_SECTION: &str = "__thinpack";

/// Size-oriented flags for the release template build.
pub mod profile {
    /// C flags for templates: no unwind tables.
    pub const C_FLAGS: &str = "-fno-asynchronous-unwind-tables -fno-unwind-tables";

    const UNWIND: &str = "-C force-unwind-tables=no";
    const PACK_RELATIVE_RELOCS: &str = "-C link-arg=-Wl,-z,pack-relative-relocs";

    #[must_use]
    pub fn append(existing: Option<String>, extra: &str) -> String {
        match existing {
            Some(existing) if !existing.trim().is_empty() => format!("{existing} {extra}"),
            _ => extra.to_owned(),
        }
    }

    /// `pack-relative-relocs` is `x86_64` GNU `ld` only, and a static musl `static-pie`
    /// needs musl >= 1.2.4 for `DT_RELR` startup relocation; MSVC rejects
    /// `force-unwind-tables=no`.
    #[must_use]
    pub fn rust_flags_for_target(target: &str) -> String {
        if target.contains("msvc") {
            String::new()
        } else if target.contains("linux") && target.contains("x86_64") && !target.contains("musl")
        {
            format!("{UNWIND} {PACK_RELATIVE_RELOCS}")
        } else {
            UNWIND.to_owned()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Compression {
    None = 0,
    Brotli = 1,
}

impl Compression {
    fn from_byte(byte: u8) -> Result<Self, Error> {
        match byte {
            0 => Ok(Self::None),
            1 => Ok(Self::Brotli),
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

/// A file whose module format packing detected instead of deriving it from its
/// extension and package scope (a typeless `.js` written as an ES module).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatRecord {
    pub path: String,
    pub format: Format,
}

/// The template's JavaScript engine. One definition for the payload header, the
/// CLI, xtask and the generated build wiring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Backend {
    QuickJs,
    V8,
    /// The macOS system `JavaScriptCore` framework; never bundles an engine.
    Jsc,
}

impl Backend {
    pub const ALL: [Self; 3] = [Self::QuickJs, Self::V8, Self::Jsc];

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "quickjs" => Some(Self::QuickJs),
            "v8" => Some(Self::V8),
            "jsc" => Some(Self::Jsc),
            _ => None,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::QuickJs => "quickjs",
            Self::V8 => "v8",
            Self::Jsc => "jsc",
        }
    }

    #[must_use]
    pub const fn feature(self) -> &'static str {
        match self {
            Self::QuickJs => "backend-quickjs",
            Self::V8 => "backend-v8",
            Self::Jsc => "backend-jsc",
        }
    }

    #[must_use]
    pub const fn archive_suffix(self) -> &'static str {
        match self {
            Self::QuickJs => "",
            Self::V8 => "-v8",
            Self::Jsc => "-jsc",
        }
    }

    /// The engine description `thinpack-rt --version` prints.
    #[must_use]
    pub const fn engine(self) -> &'static str {
        match self {
            Self::QuickJs => "QuickJS-ng via v8x",
            Self::V8 => "V8",
            Self::Jsc => "JavaScriptCore (macOS system framework)",
        }
    }
}

impl fmt::Display for Backend {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    pub version: String,
    pub backend: Backend,
    pub capabilities_hash: u64,
}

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
}

impl Manifest {
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] when the manifest has more entries or a longer
    /// string than the payload format can encode.
    pub fn encode(&self) -> Result<Vec<u8>, Error> {
        let mut bytes = Vec::with_capacity(64 + (self.files.len() + self.assets.len()) * 48);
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

        let mut capabilities = Vec::with_capacity(capability_count);
        for _ in 0..capability_count {
            capabilities.push(reader.string()?);
        }

        let condition_count = reader.u32()? as usize;
        let mut conditions = Vec::with_capacity(condition_count);
        for _ in 0..condition_count {
            conditions.push(reader.string()?);
        }

        let mut files = Vec::with_capacity(file_count);
        for _ in 0..file_count {
            files.push(FileRecord {
                path: reader.string()?,
                offset: reader.u64()?,
                length: reader.u32()?,
            });
        }

        let format_count = reader.u32()? as usize;
        let mut formats = Vec::with_capacity(format_count);
        for _ in 0..format_count {
            let path = reader.string()?;
            let name = reader.string()?;
            let format = Format::parse(&name)
                .ok_or_else(|| Error::Invalid(format!("unknown format `{name}`")))?;
            formats.push(FormatRecord { path, format });
        }

        let asset_count = reader.u32()? as usize;
        let mut assets = Vec::with_capacity(asset_count);
        for _ in 0..asset_count {
            assets.push(AssetRecord {
                key: reader.string()?,
                offset: reader.u64()?,
                length: reader.u32()?,
            });
        }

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
        })
    }
}

#[derive(Debug)]
pub struct Pack {
    pub manifest: Manifest,
    pub blob: Vec<u8>,
}

impl Pack {
    /// # Errors
    ///
    /// Returns [`Error::Invalid`] when the payload framing is truncated or
    /// carries trailing data, and when the manifest or brotli blob is invalid.
    pub fn read(payload: &[u8]) -> Result<Self, Error> {
        let (compression, manifest_bytes, blob_bytes) = split_payload(payload)?;
        let blob = match compression {
            Compression::None => blob_bytes.to_vec(),
            Compression::Brotli => {
                let mut output = Vec::new();
                brotli_decompressor::BrotliDecompress(
                    &mut std::io::Cursor::new(blob_bytes),
                    &mut output,
                )
                .map_err(|error| Error::Invalid(format!("brotli: {error}")))?;
                output
            }
        };

        Ok(Self {
            manifest: Manifest::decode(manifest_bytes)?,
            blob,
        })
    }
    #[must_use]
    pub fn slice_of(&self, file: &FileRecord) -> Option<&[u8]> {
        self.slice(file.offset, file.length)
    }

    #[must_use]
    pub fn asset(&self, key: &str) -> Option<&[u8]> {
        let asset = self.manifest.assets.iter().find(|asset| asset.key == key)?;
        self.slice(asset.offset, asset.length)
    }

    pub fn asset_keys(&self) -> impl Iterator<Item = &str> {
        self.manifest.assets.iter().map(|asset| asset.key.as_str())
    }

    fn slice(&self, offset: u64, length: u32) -> Option<&[u8]> {
        let start = usize::try_from(offset).ok()?;
        self.blob.get(start..start + length as usize)
    }
}

fn push_payload_prefix(
    bytes: &mut Vec<u8>,
    manifest: &Manifest,
    blob_len: usize,
    compression: Compression,
) -> Result<(), Error> {
    let blob_len =
        u32::try_from(blob_len).map_err(|_| Error::Invalid("blob too large".to_owned()))?;
    let manifest_bytes = manifest.encode()?;
    let manifest_len = u32::try_from(manifest_bytes.len())
        .map_err(|_| Error::Invalid("manifest too large".to_owned()))?;
    bytes.push(compression as u8);
    push_u32(bytes, manifest_len);
    bytes.extend_from_slice(&manifest_bytes);
    push_u32(bytes, blob_len);
    Ok(())
}

fn trailer(payload_len: u64) -> [u8; TRAILER_LEN] {
    let mut trailer = [0u8; TRAILER_LEN];
    trailer[0..8].copy_from_slice(&payload_len.to_le_bytes());
    trailer[8..16].copy_from_slice(&MAGIC.to_le_bytes());
    trailer[16..20].copy_from_slice(&FORMAT_VERSION.to_le_bytes());
    trailer
}

/// The number of payload and artifact bytes a [`write_artifact`] call wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArtifactSize {
    pub payload: u64,
    pub total: u64,
}

/// # Errors
///
/// Returns [`Error::Invalid`] when the blob or the encoded manifest does not fit
/// the payload format.
pub fn assemble(
    manifest: &Manifest,
    blob: &[u8],
    compression: Compression,
) -> Result<Vec<u8>, Error> {
    let mut payload = Vec::with_capacity(64 + blob.len());
    push_payload_prefix(&mut payload, manifest, blob.len(), compression)?;
    payload.extend_from_slice(blob);
    Ok(payload)
}

/// # Errors
///
/// Returns [`Error::Invalid`] when the payload is larger than `u64::MAX` bytes.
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

/// Writes a runtime template, its payload and the trailer to `output` without
/// buffering either file.
///
/// `output` may name the template itself, including through a symbolic or hard
/// link: the template is read before its previous contents are replaced.
///
/// # Errors
///
/// Returns [`Error::Invalid`] when the manifest or blob does not fit the payload
/// format, or when a file cannot be opened, read, resized or written.
pub fn write_artifact(
    template: &Path,
    manifest: &Manifest,
    blob: &[u8],
    compression: Compression,
    output: &Path,
) -> Result<ArtifactSize, Error> {
    let mut prefix = Vec::new();
    push_payload_prefix(&mut prefix, manifest, blob.len(), compression)?;
    let payload_len = prefix
        .len()
        .checked_add(blob.len())
        .and_then(|length| u64::try_from(length).ok())
        .ok_or_else(|| Error::Invalid("payload too large".to_owned()))?;

    let mut template_file = File::open(template).map_err(|error| {
        Error::Invalid(format!(
            "cannot open template {}: {error}",
            template.display()
        ))
    })?;
    let mut output_file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(output)
        .map_err(|error| {
            Error::Invalid(format!("cannot open output {}: {error}", output.display()))
        })?;

    let source: &mut dyn Read = &mut template_file;
    let template_len = std::io::copy(source, &mut output_file).map_err(|error| {
        Error::Invalid(format!(
            "cannot copy template {} to output {}: {error}",
            template.display(),
            output.display()
        ))
    })?;
    let write_error = |error: std::io::Error| {
        Error::Invalid(format!("cannot write output {}: {error}", output.display()))
    };
    output_file.set_len(template_len).map_err(write_error)?;

    let padding = (8 - template_len % 8) % 8;
    for _ in 0..padding {
        output_file.write_all(&[0]).map_err(write_error)?;
    }
    output_file
        .write_all(&prefix)
        .and_then(|()| output_file.write_all(blob))
        .and_then(|()| output_file.write_all(&trailer(payload_len)))
        .map_err(write_error)?;

    let total = template_len
        .checked_add(padding)
        .and_then(|total| total.checked_add(payload_len))
        .and_then(|total| total.checked_add(TRAILER_LEN as u64))
        .ok_or_else(|| Error::Invalid("artifact too large".to_owned()))?;
    Ok(ArtifactSize {
        payload: payload_len,
        total,
    })
}

/// # Errors
///
/// Returns [`Error::Invalid`] when the executable cannot be opened or read, when
/// its trailer points past the end of the file or when the embedded payload does
/// not decode.
pub fn read_from_executable(path: &Path) -> Result<Option<Pack>, Error> {
    payload_from_executable(path)?
        .map(|payload| Pack::read(&payload))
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
    payload_from_executable(path)?
        .map(|payload| manifest_from_payload(&payload))
        .transpose()
}

fn payload_from_executable(path: &Path) -> Result<Option<Vec<u8>>, Error> {
    let mut file =
        File::open(path).map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    let length = file
        .metadata()
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?
        .len();
    if length < TRAILER_LEN as u64 {
        return Ok(None);
    }

    let mut trailer = [0u8; TRAILER_LEN];
    let trailer_len = i64::try_from(TRAILER_LEN)
        .map_err(|_| Error::Invalid("trailer is too large".to_owned()))?;
    file.seek(SeekFrom::End(-trailer_len))
        .and_then(|_| file.read_exact(&mut trailer))
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    let Some(payload_len) = trailer_payload_len(&trailer) else {
        #[cfg(target_os = "macos")]
        return macho_payload(file, path);
        #[cfg(not(target_os = "macos"))]
        return Ok(None);
    };
    if payload_len
        .checked_add(TRAILER_LEN as u64)
        .is_none_or(|total| length < total)
    {
        return Err(Error::Invalid(
            "payload length exceeds the executable size".to_owned(),
        ));
    }

    file.seek(SeekFrom::Start(length - payload_len - TRAILER_LEN as u64))
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    let payload_len = usize::try_from(payload_len)
        .map_err(|_| Error::Invalid("payload is too large for this platform".to_owned()))?;
    let mut payload = vec![0u8; payload_len];
    file.read_exact(&mut payload)
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    Ok(Some(payload))
}

#[cfg(any(target_os = "macos", test))]
fn macho_payload(mut file: impl Read + Seek, path: &Path) -> Result<Option<Vec<u8>>, Error> {
    use object::read::macho::MachOFile64;
    use object::{Object, ObjectSection, ReadCache};

    let io_error = |error| Error::Invalid(format!("{}: {error}", path.display()));
    let mut magic = [0; 4];
    file.rewind()
        .and_then(|()| file.read_exact(&mut magic))
        .map_err(io_error)?;
    if u32::from_le_bytes(magic) != object::macho::MH_MAGIC_64 {
        return Ok(None);
    }

    let cached = ReadCache::new(file);
    let object = MachOFile64::<object::LittleEndian, _>::parse(&cached)
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    let Some(section) = object.sections().find(|section| {
        section.name() == Ok(MACHO_PAYLOAD_SECTION)
            && section.segment_name() == Ok(Some(MACHO_PAYLOAD_SEGMENT))
    }) else {
        return Ok(None);
    };
    let data = section
        .data()
        .map_err(|error| Error::Invalid(format!("{}: {error}", path.display())))?;
    Ok(Some(data.to_vec()))
}

fn split_payload(payload: &[u8]) -> Result<(Compression, &[u8], &[u8]), Error> {
    let mut reader = Reader {
        bytes: payload,
        index: 0,
    };
    let compression = Compression::from_byte(reader.byte()?)?;
    let manifest_len = reader.u32()? as usize;
    let manifest_bytes = reader.take(manifest_len)?;
    let blob_len = reader.u32()? as usize;
    let blob_bytes = reader.take(blob_len)?;
    if reader.index != payload.len() {
        return Err(Error::Invalid("trailing payload bytes".to_owned()));
    }
    Ok((compression, manifest_bytes, blob_bytes))
}

fn manifest_from_payload(payload: &[u8]) -> Result<Manifest, Error> {
    let (_, manifest_bytes, _) = split_payload(payload)?;
    Manifest::decode(manifest_bytes)
}

#[must_use]
pub fn trailer_payload_len(trailer: &[u8]) -> Option<u64> {
    if trailer.len() != TRAILER_LEN {
        return None;
    }
    let length = u64::from_le_bytes(trailer[0..8].try_into().ok()?);
    let magic = u64::from_le_bytes(trailer[8..16].try_into().ok()?);
    let version = u32::from_le_bytes(trailer[16..20].try_into().ok()?);
    (magic == MAGIC && version == FORMAT_VERSION).then_some(length)
}

/// # Errors
///
/// Returns [`Error::Invalid`] when none of `THINPACK_CACHE`, `XDG_CACHE_HOME` and
/// `HOME` is set.
pub fn cache_root() -> Result<PathBuf, Error> {
    if let Some(root) = std::env::var_os("THINPACK_CACHE") {
        return Ok(PathBuf::from(root));
    }
    if let Some(root) = std::env::var_os("XDG_CACHE_HOME") {
        return Ok(PathBuf::from(root).join("thinpack"));
    }
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("LOCALAPPDATA") {
        return Ok(PathBuf::from(root).join("thinpack").join("cache"));
    }
    let home = std::env::var_os("HOME").ok_or_else(|| {
        Error::Invalid("none of THINPACK_CACHE, XDG_CACHE_HOME, HOME is set".to_owned())
    })?;
    Ok(PathBuf::from(home).join(".cache/thinpack"))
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
        String::from_utf8(bytes.to_vec())
            .map_err(|_| Error::Invalid("path is not valid UTF-8".to_owned()))
    }
}

fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn push_count(bytes: &mut Vec<u8>, count: usize, field: &str) -> Result<(), Error> {
    let count = u32::try_from(count)
        .map_err(|_| Error::Invalid(format!("too many {field} for the manifest format")))?;
    push_u32(bytes, count);
    Ok(())
}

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

    fn manifest() -> Manifest {
        Manifest {
            entry: "/app/main.js".to_owned(),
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
                    path: "/app/main.js".to_owned(),
                    offset: 0,
                    length: 4,
                },
                FileRecord {
                    path: "/app/package.json".to_owned(),
                    offset: 4,
                    length: 2,
                },
            ],
            assets: vec![AssetRecord {
                key: "greeting".to_owned(),
                offset: 6,
                length: 5,
            }],
        }
    }

    #[test]
    fn payload_roundtrip() {
        let manifest = manifest();
        let payload = assemble(&manifest, b"main{}hello", Compression::None).unwrap();
        let pack = Pack::read(&payload).unwrap();
        assert_eq!(pack.manifest.entry, "/app/main.js");
        let files = &pack.manifest.files;
        assert_eq!(pack.slice_of(&files[0]), Some(&b"main"[..]));
        assert_eq!(pack.slice_of(&files[1]), Some(&b"{}"[..]));
        assert_eq!(pack.asset("greeting"), Some(&b"hello"[..]));
        assert_eq!(pack.asset_keys().collect::<Vec<_>>(), vec!["greeting"]);
    }

    #[test]
    fn manifest_read_ignores_the_blob() {
        let manifest = manifest();
        let payload = assemble(&manifest, b"main{}hello", Compression::None).unwrap();
        assert_eq!(
            manifest_from_payload(&payload).unwrap().encode().unwrap(),
            manifest.encode().unwrap()
        );
    }

    #[test]
    fn reads_an_in_section_macho_payload() {
        use object::write::Object;
        use object::{Architecture, BinaryFormat, Endianness, SectionKind};

        let payload = assemble(&manifest(), b"main{}hello", Compression::None).unwrap();
        let mut object = Object::new(
            BinaryFormat::MachO,
            Architecture::Aarch64,
            Endianness::Little,
        );
        let section = object.add_section(
            MACHO_PAYLOAD_SEGMENT.as_bytes().to_vec(),
            MACHO_PAYLOAD_SECTION.as_bytes().to_vec(),
            SectionKind::ReadOnlyData,
        );
        object.append_section_data(section, &payload, 8);
        let file = std::io::Cursor::new(object.write().unwrap());
        assert_eq!(
            macho_payload(file, Path::new("app")).unwrap(),
            Some(payload)
        );
    }

    #[test]
    fn trailer_roundtrip() {
        let payload = b"payload-bytes".to_vec();
        let binary = append_to_binary(b"ELF-runtime", &payload).unwrap();
        let trailer = &binary[binary.len() - TRAILER_LEN..];
        assert_eq!(trailer_payload_len(trailer), Some(payload.len() as u64));
        assert!(trailer_payload_len(b"short").is_none());
        assert!(trailer_payload_len(&[0u8; TRAILER_LEN]).is_none());
    }

    #[test]
    fn manifest_rejects_trailing_bytes() {
        let mut bytes = manifest().encode().expect("manifest fits the format");
        bytes.push(0);
        assert!(Manifest::decode(&bytes).is_err());
    }
}
