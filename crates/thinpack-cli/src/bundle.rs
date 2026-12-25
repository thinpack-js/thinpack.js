use std::collections::HashSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow, bail};
use rayon::prelude::*;
use thinpack_analyze::{Analysis, PayloadFile, PayloadSource, virtual_path};
use thinpack_caps::Module;
use thinpack_pack::{AssetRecord, Compression, FileRecord, FormatRecord, Manifest};
use thinpack_resolve::HostFs;

use crate::link_kit::Selection;
use crate::options::{AssetInput, CompressionLevel, Options};
use crate::templates::{ResolvedTemplate, TemplateInfo};
use thinpack_link::Target;

/// Host files at or above this threshold stream directly into the payload blob
/// rather than buffering in a temporary `Vec<u8>`.
const STREAM_THRESHOLD: u64 = 1024 * 1024;

/// Maximum files processed per parallel read batch to bound transient memory.
const READ_BATCH: usize = 64;

pub(crate) enum Runtime {
    Template(ResolvedTemplate),
    MachO(Selection),
}

impl Runtime {
    pub(crate) fn resolve(
        options: &Options,
        target: Target,
        required: &[&'static Module],
    ) -> Result<(Self, Option<PathBuf>)> {
        let selected = Selection::open(
            target,
            options.backend,
            options.link_kit.as_deref(),
            required,
        )?;
        let wasm_library = selected.wasm_library();
        if selected.packs_macho() {
            return Ok((Self::MachO(selected), wasm_library));
        }
        let cache = thinpack_secure_fs::cache_root()?;
        Ok((selected.resolve(&cache).map(Self::Template)?, wasm_library))
    }

    pub(crate) const fn info(&self) -> &TemplateInfo {
        match self {
            Self::Template(template) => &template.info,
            Self::MachO(selected) => &selected.info,
        }
    }
}

pub(crate) struct Bundle {
    pub manifest: Manifest,
    pub blob: Vec<u8>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal bundle builder keeps all pack inputs explicit without an extra wrapper struct"
)]
pub(crate) fn build(
    root: &Path,
    entry: &Path,
    capabilities: &[&'static Module],
    info: &TemplateInfo,
    analysis: &Analysis,
    assets: &[AssetInput],
    conditions: &[String],
    strict: bool,
    level: CompressionLevel,
) -> Result<Bundle> {
    let mut warnings = Vec::new();
    let files = analysis.payload_files(root, &HostFs, |message| warnings.push(message))?;
    for message in &warnings {
        crate::capabilities::report_warning(message, strict)?;
    }
    let (manifest, blob) = build_manifest(
        root,
        entry,
        capabilities,
        info,
        files,
        analysis,
        assets,
        conditions,
        level,
    )?;
    Ok(Bundle { manifest, blob })
}

fn check_blob_len_for_level(length: usize, level: CompressionLevel) -> Result<()> {
    match level {
        CompressionLevel::Fast | CompressionLevel::Balanced => {
            thinpack_pack::check_chunked_blob_len(length)?;
        }
        CompressionLevel::Max => {
            thinpack_pack::check_blob_len(length)?;
        }
    }
    Ok(())
}

pub(crate) fn write(
    runtime: &Runtime,
    manifest: &Manifest,
    blob: &[u8],
    level: CompressionLevel,
    output: &Path,
) -> Result<(u64, u64)> {
    check_blob_len_for_level(blob.len(), level)?;
    let report_progress = blob.len() >= 1024 * 1024;
    if report_progress {
        let _ = writeln!(
            io::stderr(),
            "thinpack: compressing {} bytes...",
            blob.len()
        );
    }
    let started = Instant::now();
    let (compression, compressed) = match level {
        CompressionLevel::Fast => (
            Compression::ChunkedBrotli,
            thinpack_pack::try_compress_chunked(blob, 2)?,
        ),
        CompressionLevel::Balanced => (
            Compression::ChunkedBrotli,
            thinpack_pack::try_compress_chunked(blob, 10)?,
        ),
        CompressionLevel::Max => (
            Compression::Brotli,
            thinpack_pack::try_compress_brotli(blob, 11)?,
        ),
    };
    if report_progress {
        let _ = writeln!(
            io::stderr(),
            "thinpack: compressed {} bytes in {:.1}s",
            blob.len(),
            started.elapsed().as_secs_f64()
        );
    }

    match runtime {
        Runtime::Template(template) => {
            let written = thinpack_pack::write_artifact(
                &template.path,
                manifest,
                &compressed,
                compression,
                output,
            )?;
            set_executable_permissions(output)?;
            Ok((written.payload, written.total))
        }
        Runtime::MachO(selection) => {
            let output = std::path::absolute(output)?;
            let parent = output
                .parent()
                .ok_or_else(|| anyhow!("output has no parent directory"))?;
            let scratch = tempfile::tempdir_in(parent)?;
            let input = scratch.path().canonicalize()?.join("payload");
            let mut input_file = fs::File::create(&input)?;
            let payload_len =
                thinpack_pack::write_payload(manifest, &compressed, compression, &mut input_file)?;
            drop(input_file);
            let signed = input.with_file_name("app");
            selection.link_macho(&input, &signed)?;
            selection.validate_binary(&signed)?;
            #[cfg(windows)]
            if fs::symlink_metadata(&output).is_ok() {
                fs::remove_file(&output)?;
            }
            fs::rename(signed, &output)?;
            Ok((payload_len, fs::metadata(output)?.len()))
        }
    }
}

/// Gives the packed artifact normal umask-respecting executable permissions
/// (`0o777 & !umask`), matching compilers and linkers even though the cached
/// runtime template stays private (`0o700`).
#[cfg(unix)]
fn set_executable_permissions(output: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = 0o777 & !current_umask();
    fs::set_permissions(output, fs::Permissions::from_mode(mode))
}

#[cfg(unix)]
fn current_umask() -> u32 {
    #[cfg(target_os = "linux")]
    if let Ok(status) = fs::read_to_string("/proc/self/status")
        && let Some(mask) = status
            .lines()
            .find_map(|line| line.strip_prefix("Umask:"))
            .and_then(|value| u32::from_str_radix(value.trim(), 8).ok())
    {
        return mask;
    }

    // SAFETY: `umask` accepts any mode bit pattern and returns the previous mask.
    // Passing `0o077` avoids widening permissions during the brief read window.
    let mask = unsafe {
        let previous = libc::umask(0o077);
        libc::umask(previous);
        previous
    };
    mode_to_u32(mask)
}

#[cfg(all(unix, target_vendor = "apple"))]
fn mode_to_u32(mode: libc::mode_t) -> u32 {
    u32::from(mode)
}

#[cfg(all(unix, not(target_vendor = "apple")))]
const fn mode_to_u32(mode: libc::mode_t) -> u32 {
    mode
}

/// Windows decides executability by extension, not by a mode bit.
#[cfg(not(unix))]
fn set_executable_permissions(_output: &Path) -> io::Result<()> {
    Ok(())
}

pub(crate) fn check_output(entry: &Path, output: &Path) -> Result<()> {
    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        match fs::metadata(parent) {
            Ok(metadata) if !metadata.is_dir() => {
                bail!("output parent {} is not a directory", parent.display());
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                bail!("output directory {} does not exist", parent.display());
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot access output directory {}", parent.display())
                });
            }
        }
    }
    if fs::metadata(output).is_ok_and(|metadata| metadata.is_dir()) {
        bail!("output {} is a directory", output.display());
    }
    let output_handle = match same_file::Handle::from_path(output) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot open output {}", output.display()));
        }
    };
    if same_file::Handle::from_path(entry)? == output_handle {
        bail!(
            "output {} would overwrite the entry; choose a different -o path",
            output.display()
        );
    }
    Ok(())
}

pub(crate) fn default_output(entry: &Path, target: Target) -> PathBuf {
    let stem = entry.file_stem().map_or_else(
        || "app".to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    PathBuf::from(format!("{stem}{}", target.executable_suffix()))
}

fn record_length(len: usize) -> Result<u32> {
    u32::try_from(len).context("payload entry exceeds 4 GiB")
}

fn append_streamed_file(blob: &mut Vec<u8>, path: &Path) -> Result<u32> {
    let mut file = fs::File::open(path).with_context(|| path.display().to_string())?;
    let written = io::copy(&mut file, blob).with_context(|| path.display().to_string())?;
    u32::try_from(written).with_context(|| format!("{}: file exceeds 4 GiB", path.display()))
}

fn read_small_host_files(paths: &[&Path]) -> Vec<io::Result<Vec<u8>>> {
    if paths.len() < 4 {
        paths.iter().map(fs::read).collect()
    } else {
        paths.par_iter().map(fs::read).collect()
    }
}

fn pack_blob(
    files: Vec<PayloadFile<'_>>,
    assets: &[AssetInput],
    level: CompressionLevel,
) -> Result<(Vec<FileRecord>, Vec<AssetRecord>, Vec<u8>)> {
    let mut seen_assets = HashSet::with_capacity(assets.len());
    let mut total_len: usize = 0;
    for asset in assets {
        if !seen_assets.insert(asset.key.as_str()) {
            bail!("duplicate asset key `{}`", asset.key);
        }
        let len = fs::metadata(&asset.path)
            .with_context(|| asset.path.display().to_string())?
            .len();
        total_len = total_len.saturating_add(usize::try_from(len).unwrap_or(usize::MAX));
    }
    // Check after the asset loop and again after sizing files below, before
    // reading files or allocating the payload buffer.
    check_blob_len_for_level(total_len, level)?;

    let mut sized_files = Vec::with_capacity(files.len());
    for file in files {
        let stream = match &file.source {
            PayloadSource::Host(path) => {
                let len = fs::metadata(path.as_ref())
                    .with_context(|| path.display().to_string())?
                    .len();
                total_len = total_len.saturating_add(usize::try_from(len).unwrap_or(usize::MAX));
                len >= STREAM_THRESHOLD
            }
            PayloadSource::JavaScript(source) => {
                total_len = total_len.saturating_add(source.len());
                false
            }
            PayloadSource::Bytes(bytes) => {
                total_len = total_len.saturating_add(bytes.len());
                false
            }
        };
        sized_files.push((file, stream));
    }
    check_blob_len_for_level(total_len, level)?;

    let mut blob = Vec::with_capacity(total_len);
    let mut records = Vec::with_capacity(sized_files.len());
    let mut pending = sized_files.into_iter().peekable();
    while pending.peek().is_some() {
        let batch: Vec<_> = pending.by_ref().take(READ_BATCH).collect();
        let small_paths: Vec<&Path> = batch
            .iter()
            .filter_map(|(file, stream)| match (&file.source, *stream) {
                (PayloadSource::Host(path), false) => Some(path.as_ref()),
                _ => None,
            })
            .collect();
        let mut prefetched = read_small_host_files(&small_paths).into_iter();
        for (file, stream) in batch {
            let offset = blob.len() as u64;
            let length = match file.source {
                PayloadSource::Host(path) if stream => append_streamed_file(&mut blob, &path)?,
                PayloadSource::Host(path) => {
                    let contents = prefetched
                        .next()
                        .expect("read host file")
                        .with_context(|| path.display().to_string())?;
                    let length = record_length(contents.len())?;
                    blob.extend_from_slice(&contents);
                    length
                }
                PayloadSource::JavaScript(source) => {
                    let bytes = source.as_bytes();
                    let length = record_length(bytes.len())?;
                    blob.extend_from_slice(bytes);
                    length
                }
                PayloadSource::Bytes(bytes) => {
                    let length = record_length(bytes.len())?;
                    blob.extend_from_slice(bytes);
                    length
                }
            };
            records.push(FileRecord {
                path: file.path,
                offset,
                length,
            });
        }
    }

    let mut asset_records = Vec::with_capacity(assets.len());
    for asset in assets {
        let offset = blob.len() as u64;
        let length = append_streamed_file(&mut blob, &asset.path)?;
        asset_records.push(AssetRecord {
            key: asset.key.clone(),
            offset,
            length,
        });
    }

    Ok((records, asset_records, blob))
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal manifest builder keeps all bundle inputs explicit without an extra wrapper struct"
)]
fn build_manifest(
    root: &Path,
    entry: &Path,
    capabilities: &[&'static Module],
    info: &TemplateInfo,
    files: Vec<PayloadFile<'_>>,
    analysis: &Analysis,
    assets: &[AssetInput],
    conditions: &[String],
    level: CompressionLevel,
) -> Result<(Manifest, Vec<u8>)> {
    let (records, asset_records, blob) = pack_blob(files, assets, level)?;
    let manifest = Manifest {
        entry: virtual_path(root, entry).expect("the project root contains the entry"),
        capabilities: capabilities
            .iter()
            .map(|module| module.name.to_owned())
            .collect(),
        conditions: conditions.to_vec(),
        template: thinpack_pack::Template {
            version: info.version.clone(),
            backend: info.backend,
            capabilities_hash: info.capabilities_hash,
        },
        files: records,
        formats: analysis
            .formats
            .iter()
            .filter_map(|(path, format)| {
                virtual_path(root, path).map(|path| FormatRecord {
                    path,
                    format: match *format {
                        thinpack_resolve::Format::CommonJs => thinpack_pack::Format::CommonJs,
                        thinpack_resolve::Format::Esm => thinpack_pack::Format::Esm,
                        thinpack_resolve::Format::Json => thinpack_pack::Format::Json,
                        thinpack_resolve::Format::Native => thinpack_pack::Format::Native,
                    },
                })
            })
            .collect(),
        assets: asset_records,
    };
    Ok((manifest, blob))
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    fn test_info() -> TemplateInfo {
        TemplateInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            backend: thinpack_pack::Backend::QuickJs,
            capabilities_hash: 0,
            capabilities: Vec::new(),
        }
    }

    #[test]
    fn default_output_uses_stem_and_target_executable_suffix() {
        let unix = Target::parse("x86_64-unknown-linux-gnu").unwrap();
        assert_eq!(
            default_output(Path::new("src/app.js"), unix),
            PathBuf::from("app")
        );
        assert_eq!(
            default_output(Path::new("app.exe"), unix),
            PathBuf::from("app")
        );
        let windows = Target::parse("x86_64-pc-windows-gnullvm").unwrap();
        assert_eq!(
            default_output(Path::new("src/app.js"), windows),
            PathBuf::from("app.exe")
        );
        assert_eq!(
            default_output(Path::new("app.exe"), windows),
            PathBuf::from("app.exe")
        );
    }

    #[test]
    fn parallel_host_reads_keep_manifest_order_and_offsets() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let entry = root.join("main.cjs");
        fs::write(&entry, b"entry").unwrap();
        let analysis = thinpack_analyze::analyze(&entry, &HostFs).unwrap();
        let mut files = vec![PayloadFile {
            path: "/app/main.cjs".to_owned(),
            source: PayloadSource::Bytes(b"entry"),
        }];
        for name in ["four", "three", "two", "one"] {
            let path = root.join(name);
            fs::write(&path, name).unwrap();
            files.push(PayloadFile {
                path: format!("/app/{name}"),
                source: PayloadSource::Host(Cow::Owned(path)),
            });
        }
        let info = test_info();
        let (manifest, blob) = build_manifest(
            root,
            &entry,
            &[],
            &info,
            files,
            &analysis,
            &[],
            &[],
            CompressionLevel::Balanced,
        )
        .unwrap();

        assert_eq!(blob, b"entryfourthreetwoone");
        assert_eq!(
            manifest
                .files
                .iter()
                .map(|file| (file.path.as_str(), file.offset, file.length))
                .collect::<Vec<_>>(),
            [
                ("/app/main.cjs", 0, 5),
                ("/app/four", 5, 4),
                ("/app/three", 9, 5),
                ("/app/two", 14, 3),
                ("/app/one", 17, 3)
            ]
        );
    }

    #[test]
    fn assets_are_presized_and_duplicates_are_rejected() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let entry = root.join("main.cjs");
        fs::write(&entry, b"entry").unwrap();
        let asset_a = root.join("a.bin");
        let asset_b = root.join("b.bin");
        fs::write(&asset_a, b"alpha").unwrap();
        fs::write(&asset_b, b"beta-data").unwrap();
        let analysis = thinpack_analyze::analyze(&entry, &HostFs).unwrap();
        let info = test_info();

        let files = vec![PayloadFile {
            path: "/app/main.cjs".to_owned(),
            source: PayloadSource::Bytes(b"entry"),
        }];
        let assets = vec![
            AssetInput {
                key: "a".to_owned(),
                path: asset_a.clone(),
            },
            AssetInput {
                key: "b".to_owned(),
                path: asset_b,
            },
        ];
        let (manifest, blob) = build_manifest(
            root,
            &entry,
            &[],
            &info,
            files,
            &analysis,
            &assets,
            &[],
            CompressionLevel::Balanced,
        )
        .unwrap();

        assert_eq!(blob, b"entryalphabeta-data");
        assert_eq!(blob.capacity(), blob.len());
        assert_eq!(
            manifest
                .assets
                .iter()
                .map(|asset| (asset.key.as_str(), asset.offset, asset.length))
                .collect::<Vec<_>>(),
            [("a", 5, 5), ("b", 10, 9)]
        );

        let dup = vec![
            AssetInput {
                key: "same".to_owned(),
                path: asset_a.clone(),
            },
            AssetInput {
                key: "same".to_owned(),
                path: asset_a,
            },
        ];
        let err = build_manifest(
            root,
            &entry,
            &[],
            &info,
            Vec::new(),
            &analysis,
            &dup,
            &[],
            CompressionLevel::Balanced,
        )
        .expect_err("duplicate asset key must fail");
        assert!(
            err.to_string().contains("duplicate asset key `same`"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn writing_over_existing_paths_preserves_artifact_bytes_and_permissions() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let write = |source: &Path, output: &Path| {
            let info = test_info();
            let manifest = Manifest {
                entry: "/app/main.cjs".to_owned(),
                capabilities: Vec::new(),
                conditions: Vec::new(),
                template: thinpack_pack::Template {
                    version: info.version.clone(),
                    backend: info.backend,
                    capabilities_hash: info.capabilities_hash,
                },
                files: Vec::new(),
                formats: Vec::new(),
                assets: Vec::new(),
            };
            let runtime = Runtime::Template(ResolvedTemplate {
                path: source.to_path_buf(),
                info,
            });
            super::write(
                &runtime,
                &manifest,
                b"payload",
                CompressionLevel::default(),
                output,
            )
            .unwrap();
            assert_eq!(
                fs::metadata(output).unwrap().permissions().mode() & 0o777,
                0o777 & !current_umask()
            );
            fs::read(output).unwrap()
        };
        let runtime_bytes = b"runtime image";
        let runtime = root.join("runtime");
        fs::write(&runtime, runtime_bytes).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let expected = write(&runtime, &root.join("reference"));
        assert_eq!(
            fs::metadata(&runtime).unwrap().permissions().mode() & 0o777,
            0o700
        );

        let existing = root.join("existing");
        fs::write(&existing, vec![0; expected.len() + 4096]).unwrap();
        assert_eq!(write(&runtime, &existing), expected);
        assert_eq!(fs::read(&runtime).unwrap(), runtime_bytes);

        let hard = root.join("hard");
        fs::hard_link(&runtime, &hard).unwrap();
        let symbolic = root.join("symbolic");
        symlink(&runtime, &symbolic).unwrap();
        for output in [&runtime, &hard, &symbolic] {
            fs::write(&runtime, runtime_bytes).unwrap();
            assert_eq!(write(&runtime, output), expected);
            assert_eq!(fs::read(&runtime).unwrap(), expected);
        }
        assert_eq!(fs::read_link(&symbolic).unwrap(), runtime);
    }
}
