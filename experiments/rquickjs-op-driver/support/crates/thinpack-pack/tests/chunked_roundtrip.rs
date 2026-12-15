#![allow(
    unused_crate_dependencies,
    reason = "integration tests leave library-only deps unused unless `encode` is enabled"
)]
#![cfg(feature = "encode")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use thinpack_pack::{
    AssetRecord, Backend, Compression, FileRecord, Manifest, Pack, Template, assemble,
    compress_brotli, compress_chunked, read_from_executable, read_manifest_from_executable,
    write_artifact,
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
        entry: "/app/main.js".to_owned(),
        capabilities: vec!["console".to_owned()],
        conditions: Vec::new(),
        template: Template {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            backend: Backend::QuickJs,
            capabilities_hash: 42,
        },
        files: vec![FileRecord {
            path: "/app/boundary.bin".to_owned(),
            offset: u64::try_from(BOUNDARY_OFFSET).expect("fixture offset fits in u64"),
            length: u32::try_from(BOUNDARY_LENGTH).expect("fixture length fits in u32"),
        }],
        formats: Vec::new(),
        assets: vec![AssetRecord {
            key: "second-chunk".to_owned(),
            offset: u64::try_from(SECOND_CHUNK_OFFSET).expect("fixture offset fits in u64"),
            length: u32::try_from(SECOND_CHUNK_LENGTH).expect("fixture length fits in u32"),
        }],
    }
}
