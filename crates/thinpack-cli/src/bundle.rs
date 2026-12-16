use std::borrow::Cow;
use std::error::Error;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Instant;

use thinpack_analyze::{Analysis, PayloadFile, PayloadSource, virtual_path};
use thinpack_caps::Module;
use thinpack_pack::{AssetRecord, Compression, FileRecord, FormatRecord, Manifest};
use thinpack_resolve::HostFs;

use crate::link_kit::Selection;
use crate::options::{AssetInput, CompressionLevel, Options};
use crate::templates::{ResolvedTemplate, TemplateInfo};

pub(crate) enum Runtime {
    Template(ResolvedTemplate),
    #[cfg(unix)]
    MachO(Selection),
}

impl Runtime {
    pub(crate) fn resolve(
        options: &Options,
        required: &[&'static Module],
    ) -> Result<Self, Box<dyn Error>> {
        let selected = Selection::open(options.backend, required)?;
        let cache = thinpack_pack::cache_root()?;
        #[cfg(unix)]
        if selected.packs_macho() {
            return Ok(Self::MachO(selected));
        }
        selected.resolve(&cache).map(Self::Template)
    }

    pub(crate) const fn info(&self) -> &TemplateInfo {
        match self {
            Self::Template(template) => &template.info,
            #[cfg(unix)]
            Self::MachO(selected) => &selected.info,
        }
    }
}

pub(crate) struct Bundle {
    pub manifest: Manifest,
    pub blob: Vec<u8>,
}

pub(crate) fn project_root(entry: &Path) -> Result<PathBuf, Box<dyn Error>> {
    let directory = entry
        .parent()
        .ok_or("entry has no parent directory")?
        .to_path_buf();
    for ancestor in directory.ancestors() {
        if thinpack_resolve::is_under_node_modules(ancestor) {
            continue;
        }
        if ancestor.join("package.json").is_file() {
            return Ok(ancestor.to_path_buf());
        }
    }
    Ok(directory)
}
pub(crate) fn build(
    root: &Path,
    entry: &Path,
    capabilities: &[&'static Module],
    info: &TemplateInfo,
    analysis: &Analysis,
    assets: &[AssetInput],
    conditions: &[String],
) -> Result<Bundle, Box<dyn Error>> {
    let files = analysis.payload_files(root, &HostFs, |message| eprintln!("warning: {message}"))?;
    let (mut manifest, mut blob) =
        build_manifest(root, entry, capabilities, info, files, analysis, conditions)?;
    for asset in assets {
        let contents =
            fs::read(&asset.path).map_err(|error| format!("{}: {error}", asset.path.display()))?;
        if manifest
            .assets
            .iter()
            .any(|existing| existing.key == asset.key)
        {
            return Err(format!("duplicate asset key `{}`", asset.key).into());
        }
        let offset = blob.len() as u64;
        let length = record_length(&contents)?;
        blob.extend_from_slice(&contents);
        manifest.assets.push(AssetRecord {
            key: asset.key.clone(),
            offset,
            length,
        });
    }

    Ok(Bundle { manifest, blob })
}
pub(crate) fn write(
    runtime: &Runtime,
    manifest: &Manifest,
    blob: &[u8],
    level: CompressionLevel,
    output: &Path,
) -> Result<(u64, u64), Box<dyn Error>> {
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
            thinpack_pack::compress_chunked(blob, 2),
        ),
        CompressionLevel::Balanced => (
            Compression::ChunkedBrotli,
            thinpack_pack::compress_chunked(blob, 6),
        ),
        CompressionLevel::Max => (
            Compression::Brotli,
            thinpack_pack::compress_brotli(blob, 11),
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
            copy_permissions(&template.path, output)?;
            Ok((written.payload, written.total))
        }
        #[cfg(unix)]
        Runtime::MachO(selection) => {
            let payload = thinpack_pack::assemble(manifest, &compressed, compression)?;
            let output = std::path::absolute(output)?;
            let parent = output.parent().ok_or("output has no parent directory")?;
            let scratch = tempfile::tempdir_in(parent)?;
            let input = scratch.path().canonicalize()?.join("payload");
            fs::write(&input, &payload)?;
            let signed = input.with_file_name("app");
            selection.link_macho(&input, &signed)?;
            fs::rename(signed, &output)?;
            Ok((payload.len() as u64, fs::metadata(output)?.len()))
        }
    }
}

/// Carries the template's executable bit over to the artifact.
#[cfg(unix)]
fn copy_permissions(template: &Path, output: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(template)?.permissions().mode();
    fs::set_permissions(output, fs::Permissions::from_mode(mode))
}

/// Windows decides executability by extension, not by a mode bit.
#[cfg(not(unix))]
fn copy_permissions(_template: &Path, _output: &Path) -> io::Result<()> {
    Ok(())
}

pub(crate) fn check_output(entry: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let output_handle = match same_file::Handle::from_path(output) {
        Ok(handle) => handle,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(format!("cannot open output {}: {error}", output.display()).into());
        }
    };
    if same_file::Handle::from_path(entry)? == output_handle {
        return Err(format!(
            "output {} would overwrite the entry; choose a different -o path",
            output.display()
        )
        .into());
    }
    Ok(())
}

pub(crate) fn default_output(entry: &Path) -> PathBuf {
    let name = entry.file_stem().map_or_else(
        || "app".to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    PathBuf::from(name)
}

fn record_length(contents: &[u8]) -> Result<u32, Box<dyn Error>> {
    Ok(u32::try_from(contents.len())?)
}

fn read_host_files(files: &[PayloadFile<'_>]) -> Vec<io::Result<Vec<u8>>> {
    let paths: Vec<_> = files
        .iter()
        .filter_map(|file| match &file.source {
            PayloadSource::Host(path) => Some(path.as_ref()),
            PayloadSource::JavaScript(_) | PayloadSource::Bytes(_) => None,
        })
        .collect();
    if paths.len() < 4 {
        return paths.into_iter().map(fs::read).collect();
    }

    let workers = thread::available_parallelism()
        .map_or(1, usize::from)
        .min(paths.len());
    thread::scope(|scope| {
        let mut reads = Vec::with_capacity(workers);
        for chunk in paths.chunks(paths.len().div_ceil(workers)) {
            reads.push(scope.spawn(|| chunk.iter().map(fs::read).collect::<Vec<_>>()));
        }
        reads
            .into_iter()
            .flat_map(|read| read.join().unwrap())
            .collect()
    })
}

fn build_manifest(
    root: &Path,
    entry: &Path,
    capabilities: &[&'static Module],
    info: &TemplateInfo,
    files: Vec<PayloadFile<'_>>,
    analysis: &Analysis,
    conditions: &[String],
) -> Result<(Manifest, Vec<u8>), Box<dyn Error>> {
    let mut host_files = read_host_files(&files).into_iter();
    let mut payload = Vec::with_capacity(files.len());
    let mut total_len = 0;
    for file in files {
        let contents = match file.source {
            PayloadSource::Host(path) => Cow::Owned(
                host_files
                    .next()
                    .expect("read host file")
                    .map_err(|error| format!("{}: {error}", path.display()))?,
            ),
            PayloadSource::JavaScript(source) => Cow::Borrowed(source.as_bytes()),
            PayloadSource::Bytes(bytes) => Cow::Borrowed(bytes),
        };
        let length = record_length(&contents)?;
        total_len += contents.len();
        payload.push((file.path, contents, length));
    }
    let mut blob = Vec::with_capacity(total_len);
    let mut records = Vec::with_capacity(payload.len());
    for (path, contents, length) in payload {
        let offset = blob.len() as u64;
        blob.extend_from_slice(&contents);
        records.push(FileRecord {
            path,
            offset,
            length,
        });
    }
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
                    format: *format,
                })
            })
            .collect(),
        assets: Vec::new(),
    };
    Ok((manifest, blob))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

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
        let info = TemplateInfo {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            backend: thinpack_pack::Backend::QuickJs,
            capabilities_hash: 0,
            capabilities: Vec::new(),
        };
        let (manifest, blob) =
            build_manifest(root, &entry, &[], &info, files, &analysis, &[]).unwrap();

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
    fn writing_over_existing_paths_preserves_artifact_bytes_and_permissions() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let write = |source: &Path, output: &Path| {
            let info = TemplateInfo {
                version: env!("CARGO_PKG_VERSION").to_owned(),
                backend: thinpack_pack::Backend::QuickJs,
                capabilities_hash: 0,
                capabilities: Vec::new(),
            };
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
                0o755
            );
            fs::read(output).unwrap()
        };
        let runtime_bytes = b"runtime image";
        let runtime = root.join("runtime");
        fs::write(&runtime, runtime_bytes).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();
        let expected = write(&runtime, &root.join("reference"));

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
