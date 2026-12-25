#![allow(
    unused_crate_dependencies,
    reason = "integration tests leave library-only deps unused unless `encode` is enabled"
)]
#![cfg(feature = "encode")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use thinpack_pack::{
    AssetRecord, Backend, Compression, FileRecord, Manifest, Pack, Template, append_to_binary,
    assemble, compress_brotli, compress_chunked, read_from_executable,
    read_manifest_from_executable, write_artifact,
};

const CHUNK_SIZE: usize = 128 * 1024;
const BOUNDARY_OFFSET: usize = CHUNK_SIZE - 512;
const BOUNDARY_LENGTH: usize = 1024;
const SECOND_CHUNK_OFFSET: usize = CHUNK_SIZE + 2048;
const SECOND_CHUNK_LENGTH: usize = 4096;

static NEXT_TEMP_DIRECTORY: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let serial = NEXT_TEMP_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "thinpack-pack-chunked-{}-{serial}",
            std::process::id()
        ));
        fs::create_dir(&path).expect("create temporary directory");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn packed_payloads_read_selected_ranges_with_each_compression_mode() {
    let directory = TempDir::new();
    let template_path = directory.path().join("runtime-template");
    fs::write(&template_path, b"thinpack runtime template").expect("write runtime template");

    let bytes = fixture_bytes();
    assert!(bytes.len() > 300 * 1024);
    assert!(bytes.len().div_ceil(CHUNK_SIZE) >= 3);
    let manifest = fixture_manifest();

    check_artifact(
        directory.path(),
        &template_path,
        &manifest,
        &bytes,
        "none",
        Compression::None,
        &bytes,
    );

    for quality in [4, 11] {
        check_artifact(
            directory.path(),
            &template_path,
            &manifest,
            &bytes,
            &format!("brotli-{quality}"),
            Compression::Brotli,
            &compress_brotli(&bytes, quality),
        );
        check_artifact(
            directory.path(),
            &template_path,
            &manifest,
            &bytes,
            &format!("chunked-{quality}"),
            Compression::ChunkedBrotli,
            &compress_chunked(&bytes, quality),
        );
    }
}

#[test]
fn solid_brotli_rejects_declared_length_mismatches_without_unbounded_output() {
    let directory = TempDir::new();
    let template_path = directory.path().join("runtime-template");
    fs::write(&template_path, b"thinpack runtime template").expect("write runtime template");
    let manifest = fixture_manifest();
    let data = vec![b'x'; 256 * 1024];
    let framed = compress_brotli(&data, 1);

    // A compressed bomb whose declared length stops the decoder after 33 bytes.
    let mut short = framed.clone();
    short[..8].copy_from_slice(&32u64.to_le_bytes());
    assert_solid_brotli_rejected(
        directory.path(),
        &template_path,
        &manifest,
        &short,
        "packed-short",
        "does not match declared length",
    );

    let mut long = framed.clone();
    long[..8].copy_from_slice(&u64::try_from(data.len() + 1).unwrap().to_le_bytes());
    assert_solid_brotli_rejected(
        directory.path(),
        &template_path,
        &manifest,
        &long,
        "packed-long",
        "does not match declared length",
    );

    let mut oversized = framed.clone();
    oversized[..8].copy_from_slice(&u64::MAX.to_le_bytes());
    let error = assemble(&manifest, &oversized, Compression::Brotli)
        .expect_err("oversized Brotli header must be rejected before writing")
        .to_string();
    assert!(error.contains("exceeds the"), "{error}");
    let output_path = directory.path().join("packed-oversized");
    let error = write_artifact(
        &template_path,
        &manifest,
        &oversized,
        Compression::Brotli,
        &output_path,
    )
    .expect_err("oversized Brotli artifact must not be written")
    .to_string();
    assert!(error.contains("exceeds the"), "{error}");
    assert!(!output_path.exists());

    let error = assemble(&manifest, &framed[..4], Compression::Brotli)
        .expect_err("truncated Brotli payload must not be assembled")
        .to_string();
    assert!(
        error.contains("unexpected end of brotli payload"),
        "{error}"
    );
    let error = write_artifact(
        &template_path,
        &manifest,
        &framed[..4],
        Compression::Brotli,
        &output_path,
    )
    .expect_err("truncated Brotli artifact must not be written")
    .to_string();
    assert!(
        error.contains("unexpected end of brotli payload"),
        "{error}"
    );
    assert!(!output_path.exists());

    let manifest_bytes = manifest.encode().expect("encode fixture manifest");
    let mut raw_truncated = Vec::new();
    raw_truncated.push(Compression::Brotli as u8);
    raw_truncated.extend_from_slice(
        &u32::try_from(manifest_bytes.len())
            .expect("manifest length fits in u32")
            .to_le_bytes(),
    );
    raw_truncated.extend_from_slice(&manifest_bytes);
    raw_truncated.extend_from_slice(&4u32.to_le_bytes());
    raw_truncated.extend_from_slice(&framed[..4]);
    let error = Pack::read(&raw_truncated)
        .expect_err("accepted truncated solid Brotli payload")
        .to_string();
    assert!(
        error.contains("unexpected end of brotli payload"),
        "{error}"
    );
}

fn assert_solid_brotli_rejected(
    directory: &Path,
    template_path: &Path,
    manifest: &Manifest,
    blob: &[u8],
    name: &str,
    expected: &str,
) {
    let payload = assemble(manifest, blob, Compression::Brotli).expect("assemble payload");
    let error = Pack::read(&payload)
        .expect_err("accepted malformed solid Brotli payload")
        .to_string();
    assert!(error.contains(expected), "{name}: {error}");

    let output_path = directory.join(name);
    write_artifact(
        template_path,
        manifest,
        blob,
        Compression::Brotli,
        &output_path,
    )
    .expect("write packed executable");
    let error = read_from_executable(&output_path)
        .expect_err("accepted malformed solid Brotli executable")
        .to_string();
    assert!(error.contains(expected), "{name}: {error}");
}

#[test]
fn legacy_solid_brotli_payloads_remain_readable() {
    let directory = TempDir::new();
    let manifest = fixture_manifest();
    let bytes = vec![b'z'; 4096];
    let mut framed = compress_brotli(&bytes, 4);
    let compressed = framed.split_off(8);
    let manifest_bytes = manifest.encode().expect("encode fixture manifest");
    let mut payload = Vec::new();
    payload.push(1); // legacy un-prefixed solid Brotli
    payload.extend_from_slice(
        &u32::try_from(manifest_bytes.len())
            .expect("manifest length fits in u32")
            .to_le_bytes(),
    );
    payload.extend_from_slice(&manifest_bytes);
    payload.extend_from_slice(
        &u32::try_from(compressed.len())
            .expect("compressed length fits in u32")
            .to_le_bytes(),
    );
    payload.extend_from_slice(&compressed);

    let pack = Pack::read(&payload).expect("decode legacy solid Brotli payload");
    assert_eq!(pack.blob_len(), bytes.len());
    assert_eq!(
        pack.read_range(0..bytes.len()).as_deref(),
        Some(bytes.as_slice())
    );

    let mut binary = append_to_binary(b"thinpack runtime template", &payload)
        .expect("append legacy payload to runtime");
    let trailer = binary.len() - thinpack_pack::TRAILER_LEN;
    binary[trailer + 16..trailer + 20].copy_from_slice(&7u32.to_le_bytes());
    let artifact = directory.path().join("packed-legacy");
    fs::write(&artifact, binary).expect("write legacy artifact");
    let error = read_from_executable(&artifact)
        .expect_err("older trailer format version must be rejected with a diagnostic")
        .to_string();
    assert!(
        error.contains("unsupported payload format version 7 (expected 8)"),
        "{error}"
    );
}

fn check_artifact(
    directory: &Path,
    template_path: &Path,
    manifest: &Manifest,
    bytes: &[u8],
    name: &str,
    compression: Compression,
    encoded_blob: &[u8],
) {
    let output_path = directory.join(format!("packed-{name}"));
    write_artifact(
        template_path,
        manifest,
        encoded_blob,
        compression,
        &output_path,
    )
    .expect("write packed executable");

    let executable_manifest = read_manifest_from_executable(&output_path)
        .expect("read executable manifest")
        .expect("packed executable has a manifest");
    assert_eq!(
        executable_manifest.encode().expect("encode read manifest"),
        manifest.encode().expect("encode fixture manifest"),
        "{name}"
    );

    let executable_pack = read_from_executable(&output_path)
        .expect("read executable pack")
        .expect("packed executable has a payload");
    assert_selected_ranges(&executable_pack, manifest, bytes, name);

    let payload = assemble(manifest, encoded_blob, compression).expect("assemble payload");
    let pack = Pack::read(&payload).expect("decode payload with Pack::read");
    assert_selected_ranges(&pack, manifest, bytes, name);
}

fn assert_selected_ranges(pack: &Pack, manifest: &Manifest, bytes: &[u8], name: &str) {
    let boundary = &manifest.files[0];
    let boundary_range = BOUNDARY_OFFSET..BOUNDARY_OFFSET + BOUNDARY_LENGTH;
    assert_eq!(
        pack.slice_of(boundary).as_deref(),
        Some(&bytes[boundary_range]),
        "boundary-crossing file in {name}"
    );

    let second_chunk = &manifest.assets[0];
    let second_chunk_range = SECOND_CHUNK_OFFSET..SECOND_CHUNK_OFFSET + SECOND_CHUNK_LENGTH;
    assert_eq!(
        pack.asset(&second_chunk.key).as_deref(),
        Some(&bytes[second_chunk_range]),
        "asset wholly inside chunk 2 in {name}"
    );
}

fn fixture_bytes() -> Vec<u8> {
    let length = CHUNK_SIZE * 3 - 733;
    (0..length)
        .map(|index| {
            let mixed = index.wrapping_mul(73) ^ (index >> 6) ^ (index >> 15);
            u8::try_from(mixed & 0xff).expect("masked fixture byte fits in u8")
        })
        .collect()
}

fn fixture_manifest() -> Manifest {
    Manifest {
        entry: "/__thinpack__/main.js".to_owned(),
        capabilities: vec!["console".to_owned()],
        conditions: Vec::new(),
        template: Template {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            backend: Backend::QuickJs,
            capabilities_hash: 42,
        },
        files: vec![FileRecord {
            path: "/__thinpack__/boundary.bin".to_owned(),
            offset: u64::try_from(BOUNDARY_OFFSET).expect("fixture offset fits in u64"),
            length: u32::try_from(BOUNDARY_LENGTH).expect("fixture length fits in u32"),
        }],
        formats: Vec::new(),
        assets: vec![AssetRecord {
            key: "second-chunk".to_owned(),
            offset: u64::try_from(SECOND_CHUNK_OFFSET).expect("fixture offset fits in u64"),
            length: u32::try_from(SECOND_CHUNK_LENGTH).expect("fixture length fits in u32"),
        }],
        symlinks: Vec::new(),
        bytecode: Vec::new(),
        bytecode_cache: true,
    }
}
