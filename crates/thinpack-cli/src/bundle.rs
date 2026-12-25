use std::borrow::Cow;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow, bail};
use rayon::prelude::*;
use thinpack_analyze::{Analysis, PayloadFile, PayloadSource, virtual_path};
use thinpack_caps::Module;
use thinpack_pack::{AssetRecord, Compression, FileRecord, FormatRecord, Manifest};
use thinpack_resolve::{HostFs, normalize};

use crate::link_kit::Selection;
use crate::options::{AssetInput, CompressionLevel, PackOptions};
use crate::templates::{ResolvedTemplate, TemplateInfo};
use thinpack_link::Target;

pub(crate) enum Runtime {
    Template(ResolvedTemplate),
    MachO(Selection),
}

impl Runtime {
    pub(crate) fn resolve(
        options: &PackOptions,
        target: Target,
        required: &[&'static Module],
    ) -> Result<(Self, Option<PathBuf>)> {
        let selected = Selection::open(
            target,
            options.common.backend,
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
#[expect(
    clippy::needless_pass_by_value,
    reason = "consumes Analysis so cached source bytes drop before compression"
)]
pub(crate) fn build(
    root: &Path,
    entry: &Path,
    capabilities: &[&'static Module],
    info: &TemplateInfo,
    analysis: Analysis,
    assets: &[AssetInput],
    conditions: &[String],
    strict: bool,
    level: CompressionLevel,
    bytecode_cache: bool,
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
        &analysis,
        assets,
        conditions,
        level,
        bytecode_cache,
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

    if let Some(parent) = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create output directory {}", parent.display()))?;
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
                check_not_broken_symlink(parent)?;
                check_existing_ancestors(parent)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {
                check_existing_ancestors(parent)?;
                bail!("output parent {} is not a directory", parent.display());
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot access output directory {}", parent.display())
                });
            }
        }
    }
    let normalized_entry = normalize(&std::path::absolute(entry)?);
    let normalized_output = normalize(&std::path::absolute(output)?);
    if fs::metadata(output).is_ok_and(|metadata| metadata.is_dir())
        || fs::metadata(&normalized_output).is_ok_and(|metadata| metadata.is_dir())
    {
        bail!("output {} is a directory", output.display());
    }
    let output_handle = match same_file::Handle::from_path(output) {
        Ok(handle) => Some(handle),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match same_file::Handle::from_path(&normalized_output) {
                Ok(handle) => Some(handle),
                Err(err) if err.kind() == io::ErrorKind::NotFound => None,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("cannot open output {}", output.display()));
                }
            }
        }
        Err(error) => {
            return Err(error).with_context(|| format!("cannot open output {}", output.display()));
        }
    };
    if normalized_output == normalized_entry
        || output_handle.is_some_and(|handle| {
            same_file::Handle::from_path(&normalized_entry).is_ok_and(|entry_h| entry_h == handle)
        })
    {
        bail!(
            "output {} would overwrite the entry; choose a different -o path",
            output.display()
        );
    }
    Ok(())
}

fn check_not_broken_symlink(path: &Path) -> Result<()> {
    if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        bail!("output parent {} is a broken symlink", path.display());
    }
    Ok(())
}

fn check_existing_ancestors(parent: &Path) -> Result<()> {
    for ancestor in parent.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::metadata(ancestor) {
            Ok(metadata) if !metadata.is_dir() => {
                bail!("output parent {} is not a directory", ancestor.display());
            }
            Ok(_) => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                check_not_broken_symlink(ancestor)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("cannot access output directory {}", ancestor.display())
                });
            }
        }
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

fn host_file_len(path: &Path) -> Result<usize> {
    let len = fs::metadata(path)
        .with_context(|| path.display().to_string())?
        .len();
    Ok(usize::try_from(len).unwrap_or(usize::MAX))
}

fn read_into_slot(path: &Path, slot: &mut [u8]) -> Result<()> {
    let mut file = fs::File::open(path).with_context(|| path.display().to_string())?;
    file.read_exact(slot)
        .with_context(|| path.display().to_string())?;
    let mut extra = [0u8; 1];
    loop {
        match file.read(&mut extra) {
            Ok(0) => return Ok(()),
            Ok(_) => bail!("{}: file grew while packing", path.display()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error).with_context(|| path.display().to_string()),
        }
    }
}

fn pack_blob(
    files: Vec<PayloadFile<'_>>,
    assets: &[AssetInput],
    level: CompressionLevel,
) -> Result<(Vec<FileRecord>, Vec<AssetRecord>, Vec<u8>)> {
    let mut seen_assets = HashSet::with_capacity(assets.len());
    let mut sized_assets = Vec::with_capacity(assets.len());
    let mut total_len: usize = 0;
    for asset in assets {
        if !seen_assets.insert(asset.key.as_str()) {
            bail!("duplicate asset key `{}`", asset.key);
        }
        let len = host_file_len(&asset.path)?;
        total_len = total_len.saturating_add(len);
        sized_assets.push((asset, len));
    }
    // Check after the asset loop and again after sizing files below, before
    // reading files or allocating the payload buffer.
    check_blob_len_for_level(total_len, level)?;

    let mut sized_files = Vec::with_capacity(files.len());
    for file in files {
        let len = match &file.source {
            PayloadSource::Host(path) => host_file_len(path.as_ref())?,
            PayloadSource::JavaScript(source) => {
                record_length(source.len())?;
                source.len()
            }
            PayloadSource::Bytes(bytes) => {
                record_length(bytes.len())?;
                bytes.len()
            }
        };
        total_len = total_len.saturating_add(len);
        sized_files.push((file, len));
    }
    check_blob_len_for_level(total_len, level)?;

    let mut blob = vec![0u8; total_len];
    let mut rest = blob.as_mut_slice();
    let mut offset: u64 = 0;
    let mut records = Vec::with_capacity(sized_files.len());
    let mut host_reads: Vec<(Cow<'_, Path>, &mut [u8])> = Vec::new();

    for (file, len) in sized_files {
        let (slot, tail) = rest.split_at_mut(len);
        rest = tail;
        match file.source {
            PayloadSource::Host(path) => host_reads.push((path, slot)),
            PayloadSource::JavaScript(source) => slot.copy_from_slice(source.as_bytes()),
            PayloadSource::Bytes(bytes) => slot.copy_from_slice(bytes),
        }
        records.push(FileRecord {
            path: file.path,
            offset,
            length: record_length(len)?,
        });
        offset += len as u64;
    }

    let mut asset_records = Vec::with_capacity(sized_assets.len());
    for (asset, len) in sized_assets {
        let (slot, tail) = rest.split_at_mut(len);
        rest = tail;
        host_reads.push((Cow::Borrowed(asset.path.as_path()), slot));
        asset_records.push(AssetRecord {
            key: asset.key.clone(),
            offset,
            length: record_length(len)?,
        });
        offset += len as u64;
    }

    if host_reads.len() < 4 {
        for (path, slot) in host_reads {
            read_into_slot(&path, slot)?;
        }
    } else {
        host_reads
            .into_par_iter()
            .try_for_each(|(path, slot)| read_into_slot(&path, slot))?;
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
    bytecode_cache: bool,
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
        bytecode_cache,
    };
    Ok((manifest, blob))
}

#[cfg(test)]
mod tests {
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
            path: "/__thinpack__/main.cjs".to_owned(),
            source: PayloadSource::Bytes(b"entry"),
        }];
        for name in ["four", "three", "two", "one"] {
            let path = root.join(name);
            fs::write(&path, name).unwrap();
            files.push(PayloadFile {
                path: format!("/__thinpack__/{name}"),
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
            true,
        )
        .unwrap();

        assert_eq!(blob, b"entryfourthreetwoone");
        assert!(manifest.bytecode_cache);
        assert_eq!(
            manifest
                .files
                .iter()
                .map(|file| (file.path.as_str(), file.offset, file.length))
                .collect::<Vec<_>>(),
            [
                ("/__thinpack__/main.cjs", 0, 5),
                ("/__thinpack__/four", 5, 4),
                ("/__thinpack__/three", 9, 5),
                ("/__thinpack__/two", 14, 3),
                ("/__thinpack__/one", 17, 3)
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
            path: "/__thinpack__/main.cjs".to_owned(),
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
            true,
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
            true,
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
                entry: "/__thinpack__/main.cjs".to_owned(),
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
                bytecode_cache: true,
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

    #[test]
    fn check_output_allows_missing_parent_dirs_and_rejects_file_ancestors() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let entry = root.join("main.js");
        fs::write(&entry, "console.log('hi');\n").unwrap();

        // Missing single and nested parent directories are allowed.
        check_output(&entry, &root.join("dist/app")).expect("missing parent dir allowed");
        check_output(&entry, &root.join("dist/nested/deep/app"))
            .expect("missing nested parent dirs allowed");

        // Regular file as immediate parent or deeper ancestor is rejected.
        let file_parent = root.join("not-a-dir");
        fs::write(&file_parent, "file").unwrap();
        let err = check_output(&entry, &file_parent.join("app"))
            .expect_err("regular file parent must fail");
        assert!(err.to_string().contains("is not a directory"), "{err}");

        let nested_err = check_output(&entry, &file_parent.join("sub/app"))
            .expect_err("regular file ancestor must fail");
        assert!(
            nested_err.to_string().contains("is not a directory"),
            "{nested_err}"
        );

        // Overwriting entry is still rejected, even through a non-existent `..` parent.
        let overwrite = check_output(&entry, &entry).expect_err("overwrite entry must fail");
        assert!(
            overwrite.to_string().contains("would overwrite the entry"),
            "{overwrite}"
        );
        let dotdot_overwrite = check_output(&entry, &root.join("nonexistent/../main.js"))
            .expect_err("overwrite via nonexistent/.. must fail");
        assert!(
            dotdot_overwrite
                .to_string()
                .contains("would overwrite the entry"),
            "{dotdot_overwrite}"
        );

        // Existing directory reached via non-existent `..` parent is rejected.
        let existing_dir = root.join("existing-dir");
        fs::create_dir(&existing_dir).unwrap();
        let dir_overwrite = check_output(&entry, &root.join("nonexistent/../existing-dir"))
            .expect_err("existing directory via nonexistent/.. must fail");
        assert!(
            dir_overwrite.to_string().contains("is a directory"),
            "{dir_overwrite}"
        );

        // Broken symlink parent or ancestor is rejected up front.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let broken = root.join("broken-link");
            symlink(root.join("does-not-exist"), &broken).unwrap();
            let err = check_output(&entry, &broken.join("app"))
                .expect_err("broken symlink parent must fail");
            assert!(err.to_string().contains("broken symlink"), "{err}");

            let nested_err = check_output(&entry, &broken.join("sub/app"))
                .expect_err("broken symlink ancestor must fail");
            assert!(
                nested_err.to_string().contains("broken symlink"),
                "{nested_err}"
            );
        }
    }

    #[test]
    fn write_creates_missing_parent_directories_automatically() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let runtime_path = root.join("runtime");
        fs::write(&runtime_path, b"runtime image").unwrap();
        let info = test_info();
        let manifest = Manifest {
            entry: "/__thinpack__/main.cjs".to_owned(),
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
            bytecode_cache: true,
        };
        let runtime = Runtime::Template(ResolvedTemplate {
            path: runtime_path,
            info,
        });
        let output = root.join("dist/nested/my-cli");
        super::write(
            &runtime,
            &manifest,
            b"payload",
            CompressionLevel::default(),
            &output,
        )
        .unwrap();
        assert!(output.is_file());
    }
}
