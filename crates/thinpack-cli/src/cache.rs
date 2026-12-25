use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;
use walkdir::WalkDir;

use crate::link_kit;
use crate::options::{CacheArgs, CacheCleanArgs, CacheCommand};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_BC_CACHE_MAX_MB: u64 = 64;
const BYTES_PER_MIB: u64 = 1024 * 1024;
const STALE_TMP_AGE: Duration = Duration::from_secs(600);

pub(crate) fn cache_command(args: CacheArgs) -> Result<()> {
    let root = thinpack_secure_fs::cache_root()?;
    match args.command {
        CacheCommand::Dir => println!("{}", root.display()),
        CacheCommand::Info => print!("{}", format_cache_info(&root)),
        CacheCommand::Prune => {
            let max_bc_bytes = bytecode_cache_max_bytes();
            let active_kits = link_kit::installed_kit_ids(&root);
            let report = prune_cache(&root, &active_kits, max_bc_bytes)?;
            println!("{}", format_prune_report(&report));
        }
        CacheCommand::Clean(clean) => {
            let report = clean_cache(&root, &clean)?;
            println!("{}", format_clean_report(&report));
        }
    }
    Ok(())
}

#[derive(Debug, Default)]
struct BucketStats {
    name: &'static str,
    items: usize,
    bytes: u64,
    path: PathBuf,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct PruneReport {
    pub templates_removed: usize,
    pub kits_removed: usize,
    pub bytecode_removed: usize,
    pub bytes_freed: u64,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct CleanReport {
    pub buckets_cleaned: Vec<&'static str>,
    pub bytes_freed: u64,
}

fn format_cache_info(root: &Path) -> String {
    let buckets = [
        measure_templates_bucket(&root.join("link-kits")),
        measure_bytecode_bucket(&root.join("bytecode")),
        measure_flat_bucket("wasm", &root.join("wasm")),
        measure_kits_bucket(&root.join("kits")),
        measure_flat_bucket("launcher", &root.join("launcher")),
    ];

    let total_items: usize = buckets.iter().map(|b| b.items).sum();
    let total_bytes: u64 = buckets.iter().map(|b| b.bytes).sum();

    let mut rows: Vec<(&'static str, String, String, String)> =
        Vec::with_capacity(buckets.len() + 1);
    for bucket in &buckets {
        rows.push((
            bucket.name,
            bucket.items.to_string(),
            format_bytes(bucket.bytes),
            bucket.path.display().to_string(),
        ));
    }
    rows.push((
        "total",
        total_items.to_string(),
        format_bytes(total_bytes),
        String::new(),
    ));

    let name_width = rows
        .iter()
        .map(|(name, _, _, _)| name.len())
        .max()
        .unwrap_or(0)
        .max("bucket".len());
    let items_width = rows
        .iter()
        .map(|(_, items, _, _)| items.len())
        .max()
        .unwrap_or(0)
        .max("items".len());
    let size_width = rows
        .iter()
        .map(|(_, _, size, _)| size.len())
        .max()
        .unwrap_or(0)
        .max("size".len());

    let mut out = String::new();
    let _ = writeln!(out, "cache directory: {}", root.display());
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "{:<name_width$}  {:>items_width$}  {:>size_width$}  path",
        "bucket", "items", "size"
    );
    for (name, items, size, path) in rows {
        if path.is_empty() {
            let _ = writeln!(
                out,
                "{name:<name_width$}  {items:>items_width$}  {size:>size_width$}"
            );
        } else {
            let _ = writeln!(
                out,
                "{name:<name_width$}  {items:>items_width$}  {size:>size_width$}  {path}"
            );
        }
    }
    out
}

fn measure_templates_bucket(path: &Path) -> BucketStats {
    let mut items = 0usize;
    if is_real_dir(path) {
        for kit_entry in fs::read_dir(path).into_iter().flatten().flatten() {
            if !is_real_dir(&kit_entry.path()) {
                continue;
            }
            for hash_entry in fs::read_dir(kit_entry.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                if is_real_dir(&hash_entry.path()) {
                    items += 1;
                }
            }
        }
    }
    BucketStats {
        name: "templates",
        items,
        bytes: directory_bytes(path),
        path: path.to_path_buf(),
    }
}

fn measure_bytecode_bucket(path: &Path) -> BucketStats {
    let mut items = 0usize;
    let mut bytes = 0u64;
    if is_real_dir(path) {
        for entry in walk_real_entries(path) {
            if entry
                .path()
                .symlink_metadata()
                .is_ok_and(|meta| is_real_file(&meta))
            {
                let len = entry.metadata().map_or(0, |meta| meta.len());
                bytes = bytes.saturating_add(len);
                if entry.path().extension() == Some(OsStr::new("qbc")) {
                    items += 1;
                }
            }
        }
    }
    BucketStats {
        name: "bytecode",
        items,
        bytes,
        path: path.to_path_buf(),
    }
}

fn measure_kits_bucket(path: &Path) -> BucketStats {
    let mut items = 0usize;
    if is_real_dir(path) {
        for version_entry in fs::read_dir(path).into_iter().flatten().flatten() {
            if !is_real_dir(&version_entry.path()) {
                continue;
            }
            for target_entry in fs::read_dir(version_entry.path())
                .into_iter()
                .flatten()
                .flatten()
            {
                if is_real_dir(&target_entry.path()) {
                    items += 1;
                }
            }
        }
    }
    BucketStats {
        name: "kits",
        items,
        bytes: directory_bytes(path),
        path: path.to_path_buf(),
    }
}

fn measure_flat_bucket(name: &'static str, path: &Path) -> BucketStats {
    let mut items = 0usize;
    let mut bytes = 0u64;
    if is_real_dir(path) {
        for entry in walk_real_entries(path) {
            if entry
                .path()
                .symlink_metadata()
                .is_ok_and(|meta| is_real_file(&meta))
            {
                items += 1;
                bytes = bytes.saturating_add(entry.metadata().map_or(0, |meta| meta.len()));
            }
        }
    }
    BucketStats {
        name,
        items,
        bytes,
        path: path.to_path_buf(),
    }
}

fn directory_bytes(path: &Path) -> u64 {
    if !is_real_dir(path) {
        return 0;
    }
    let mut total = 0u64;
    for entry in walk_real_entries(path) {
        if entry
            .path()
            .symlink_metadata()
            .is_ok_and(|meta| is_real_file(&meta))
        {
            total = total.saturating_add(entry.metadata().map_or(0, |meta| meta.len()));
        }
    }
    total
}

fn walk_real_entries(path: &Path) -> impl Iterator<Item = walkdir::DirEntry> {
    WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            entry.depth() == 0
                || entry
                    .path()
                    .symlink_metadata()
                    .is_ok_and(|meta| !is_symlink_or_reparse_point(&meta))
        })
        .flatten()
}

fn is_symlink_or_reparse_point(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !is_symlink_or_reparse_point(&meta) && meta.file_type().is_dir())
}

fn is_real_file(metadata: &fs::Metadata) -> bool {
    !is_symlink_or_reparse_point(metadata) && metadata.file_type().is_file()
}

fn current_exe_canonical() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.canonicalize().ok())
}

fn contains_active_exe(dir: &Path, current_exe: Option<&Path>) -> bool {
    current_exe.is_some_and(|exe| {
        dir.canonicalize()
            .is_ok_and(|canonical_dir| exe.starts_with(&canonical_dir))
    })
}

#[derive(Debug, Deserialize)]
struct PartialTemplateMeta {
    version: Option<String>,
    template_api: Option<String>,
}

fn is_stale_template_dir(dir: &Path) -> bool {
    let meta_path = dir.join("meta.json");
    let Ok(meta_stat) = fs::symlink_metadata(&meta_path) else {
        return false;
    };
    if !is_real_file(&meta_stat) {
        return false;
    }
    let Ok(bytes) = fs::read(&meta_path) else {
        return false;
    };
    let Ok(meta) = serde_json::from_slice::<PartialTemplateMeta>(&bytes) else {
        return false;
    };
    meta.version.as_deref().is_some_and(|v| v != VERSION)
        || meta
            .template_api
            .as_deref()
            .is_some_and(|api| api != thinpack_pack::TEMPLATE_API)
}

pub(crate) fn prune_cache(
    root: &Path,
    active_kit_ids: &BTreeSet<String>,
    max_bytecode_bytes: u64,
) -> Result<PruneReport> {
    let mut report = PruneReport::default();
    let current_exe = current_exe_canonical();

    // 1. Prune stale runtime templates in `<cache>/link-kits/<kit_id>/<cap_hash>/`.
    let link_kits = root.join("link-kits");
    if is_real_dir(&link_kits) {
        for kit_entry in fs::read_dir(&link_kits)
            .with_context(|| format!("cannot read {}", link_kits.display()))?
        {
            let kit_entry = kit_entry?;
            let kit_path = kit_entry.path();
            if !is_real_dir(&kit_path) || contains_active_exe(&kit_path, current_exe.as_deref()) {
                continue;
            }
            let kit_id = kit_entry.file_name().to_string_lossy().into_owned();
            let unused_kit = !active_kit_ids.is_empty() && !active_kit_ids.contains(&kit_id);
            if unused_kit {
                let count = count_child_dirs(&kit_path);
                let freed = remove_real_dir_all(&kit_path)?;
                report.templates_removed += count.max(1);
                report.bytes_freed = report.bytes_freed.saturating_add(freed);
                continue;
            }

            let mut remaining = 0usize;
            for hash_entry in fs::read_dir(&kit_path)
                .with_context(|| format!("cannot read {}", kit_path.display()))?
            {
                let hash_entry = hash_entry?;
                let hash_path = hash_entry.path();
                if !is_real_dir(&hash_path)
                    || contains_active_exe(&hash_path, current_exe.as_deref())
                {
                    remaining += 1;
                    continue;
                }
                if is_stale_template_dir(&hash_path) {
                    let freed = remove_real_dir_all(&hash_path)?;
                    report.templates_removed += 1;
                    report.bytes_freed = report.bytes_freed.saturating_add(freed);
                } else {
                    remaining += 1;
                }
            }
            if remaining == 0 {
                let _ = fs::remove_dir(&kit_path);
            }
        }
    }

    // 2. Prune fetched cross-pack kits for older Thinpack versions in `<cache>/kits/<version>/`.
    let kits = root.join("kits");
    if is_real_dir(&kits) {
        for version_entry in
            fs::read_dir(&kits).with_context(|| format!("cannot read {}", kits.display()))?
        {
            let version_entry = version_entry?;
            let version_path = version_entry.path();
            if !is_real_dir(&version_path)
                || contains_active_exe(&version_path, current_exe.as_deref())
            {
                continue;
            }
            let version_name = version_entry.file_name().to_string_lossy().into_owned();
            if version_name != VERSION {
                let count = count_child_dirs(&version_path).max(1);
                let freed = remove_real_dir_all(&version_path)?;
                report.kits_removed += count;
                report.bytes_freed = report.bytes_freed.saturating_add(freed);
            }
        }
    }

    // 3. Trim `.qbc` bytecode cache to `max_bytecode_bytes` by mtime (LRU) and remove old tmp files.
    let bytecode = root.join("bytecode");
    if is_real_dir(&bytecode) {
        let (removed, freed) = prune_bytecode_dir(&bytecode, max_bytecode_bytes)?;
        report.bytecode_removed += removed;
        report.bytes_freed = report.bytes_freed.saturating_add(freed);
    }

    Ok(report)
}

fn count_child_dirs(dir: &Path) -> usize {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_real_dir(&entry.path()))
        .count()
}

fn prune_bytecode_dir(directory: &Path, max_bytes: u64) -> Result<(usize, u64)> {
    let now = SystemTime::now();
    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total_bytes = 0u64;
    let mut removed = 0usize;
    let mut freed = 0u64;

    for entry in
        fs::read_dir(directory).with_context(|| format!("cannot read {}", directory.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !is_real_file(&meta) {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if name_str.starts_with(".bytecode-") && name_str.ends_with(".tmp") {
            if now
                .duration_since(modified)
                .is_ok_and(|age| age >= STALE_TMP_AGE)
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
                freed = freed.saturating_add(meta.len());
            }
            continue;
        }
        if path.extension() != Some(OsStr::new("qbc")) {
            continue;
        }
        let len = meta.len();
        total_bytes = total_bytes.saturating_add(len);
        entries.push((path, len, modified));
    }

    if total_bytes <= max_bytes {
        return Ok((removed, freed));
    }

    entries.sort_by(|left, right| left.2.cmp(&right.2).then_with(|| left.0.cmp(&right.0)));
    for (path, len, _) in entries {
        if total_bytes <= max_bytes {
            break;
        }
        match fs::remove_file(&path) {
            Ok(()) => {
                total_bytes = total_bytes.saturating_sub(len);
                freed = freed.saturating_add(len);
                removed += 1;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                total_bytes = total_bytes.saturating_sub(len);
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot remove {}", path.display()));
            }
        }
    }

    Ok((removed, freed))
}

pub(crate) fn clean_cache(root: &Path, args: &CacheCleanArgs) -> Result<CleanReport> {
    let clean_all = args.all || (!args.templates && !args.bytecode && !args.wasm);
    let mut report = CleanReport::default();
    let current_exe = current_exe_canonical();

    let targets: &[(&'static str, &str, bool)] = &[
        ("templates", "link-kits", clean_all || args.templates),
        ("bytecode", "bytecode", clean_all || args.bytecode),
        ("wasm", "wasm", clean_all || args.wasm),
        ("kits", "kits", clean_all),
        ("launcher", "launcher", clean_all),
    ];

    for &(label, subdir, selected) in targets {
        if !selected {
            continue;
        }
        let bucket = root.join(subdir);
        let meta = match fs::symlink_metadata(&bucket) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot access {}", bucket.display()));
            }
        };
        if is_symlink_or_reparse_point(&meta) {
            bail!(
                "refusing to remove symlinked cache path {}",
                bucket.display()
            );
        }
        if !meta.file_type().is_dir() {
            bail!(
                "refusing to remove non-directory cache path {}",
                bucket.display()
            );
        }
        if contains_active_exe(&bucket, current_exe.as_deref()) {
            eprintln!(
                "thinpack: skipping active {label} cache directory {} (current executable lives here)",
                bucket.display()
            );
            continue;
        }
        let freed = remove_real_dir_all(&bucket)?;
        report.buckets_cleaned.push(label);
        report.bytes_freed = report.bytes_freed.saturating_add(freed);
    }

    Ok(report)
}

fn remove_real_dir_all(dir: &Path) -> Result<u64> {
    let meta =
        fs::symlink_metadata(dir).with_context(|| format!("cannot inspect {}", dir.display()))?;
    if is_symlink_or_reparse_point(&meta) || !meta.file_type().is_dir() {
        bail!("refusing to remove non-directory {}", dir.display());
    }
    let bytes = directory_bytes(dir);
    fs::remove_dir_all(dir).with_context(|| format!("cannot remove {}", dir.display()))?;
    Ok(bytes)
}

fn bytecode_cache_max_bytes() -> u64 {
    parse_max_cache_bytes(std::env::var_os("THINPACK_BC_CACHE_MAX_MB").as_deref())
}

fn parse_max_cache_bytes(value: Option<&OsStr>) -> u64 {
    let Some(raw) = value.and_then(OsStr::to_str).map(str::trim) else {
        return DEFAULT_BC_CACHE_MAX_MB * BYTES_PER_MIB;
    };
    if raw.is_empty() {
        return DEFAULT_BC_CACHE_MAX_MB * BYTES_PER_MIB;
    }
    raw.parse::<u64>()
        .map_or(DEFAULT_BC_CACHE_MAX_MB * BYTES_PER_MIB, |mb| {
            mb.saturating_mul(BYTES_PER_MIB)
        })
}

fn format_prune_report(report: &PruneReport) -> String {
    let mut parts = Vec::new();
    if report.templates_removed > 0 {
        parts.push(plural(report.templates_removed, "template", "templates"));
    }
    if report.kits_removed > 0 {
        parts.push(plural(report.kits_removed, "kit", "kits"));
    }
    if report.bytecode_removed > 0 {
        parts.push(plural(
            report.bytecode_removed,
            "bytecode file",
            "bytecode files",
        ));
    }
    if parts.is_empty() {
        "cache is already clean".to_owned()
    } else {
        format!(
            "pruned {} ({} freed)",
            parts.join(", "),
            format_bytes(report.bytes_freed)
        )
    }
}

fn format_clean_report(report: &CleanReport) -> String {
    if report.buckets_cleaned.is_empty() {
        "cache is already empty".to_owned()
    } else {
        format!(
            "cleaned {} ({} freed)",
            report.buckets_cleaned.join(", "),
            format_bytes(report.bytes_freed)
        )
    }
}

fn plural(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("{count} {singular}")
    } else {
        format!("{count} {plural}")
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "human-readable byte formatting only needs 1 decimal place of precision"
)]
pub(crate) fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    let value = bytes as f64;
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", value / GIB)
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MiB", value / MIB)
    } else if bytes >= 1024 {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_bytes(path: &Path, data: &[u8]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, data).unwrap();
    }

    #[test]
    fn format_bytes_renders_readable_units() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2.0 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024), "2.00 GiB");
    }

    #[test]
    fn cache_info_and_clean_buckets_work_independently() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        write_bytes(
            &root.join("link-kits/kit-a/0000000000000001/thinpack-rt"),
            &[1; 1024],
        );
        write_bytes(&root.join("bytecode/0001.qbc"), &[2; 2048]);
        write_bytes(&root.join("bytecode/0002.qbc"), &[3; 1024]);
        write_bytes(&root.join("wasm/libiwasm.so"), &[4; 4096]);

        let info = format_cache_info(root);
        assert!(info.contains("templates"), "{info}");
        assert!(info.contains("bytecode"), "{info}");
        assert!(info.contains("wasm"), "{info}");
        assert!(info.contains("8.0 KiB"), "{info}");

        // Clean only bytecode.
        let clean_bc = clean_cache(
            root,
            &CacheCleanArgs {
                templates: false,
                bytecode: true,
                wasm: false,
                all: false,
            },
        )
        .unwrap();
        assert_eq!(clean_bc.buckets_cleaned, vec!["bytecode"]);
        assert_eq!(clean_bc.bytes_freed, 3072);
        assert!(!root.join("bytecode").exists());
        assert!(root.join("link-kits").exists());
        assert!(root.join("wasm").exists());

        // Clean all remaining.
        let clean_all = clean_cache(
            root,
            &CacheCleanArgs {
                templates: false,
                bytecode: false,
                wasm: false,
                all: true,
            },
        )
        .unwrap();
        assert_eq!(clean_all.buckets_cleaned, vec!["templates", "wasm"]);
        assert_eq!(clean_all.bytes_freed, 5120);
        assert!(!root.join("link-kits").exists());
        assert!(!root.join("wasm").exists());
    }

    #[test]
    fn prune_removes_old_version_templates_unused_kits_and_trims_bytecode() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        let active_kit = "a".repeat(64);
        let unused_kit = "b".repeat(64);

        // Current template under active kit -> KEEP.
        let keep_dir = root
            .join("link-kits")
            .join(&active_kit)
            .join("0000000000000001");
        write_bytes(&keep_dir.join("thinpack-rt"), &[1; 100]);
        write_bytes(
            &keep_dir.join("meta.json"),
            format!(
                r#"{{"version":"{VERSION}","template_api":"{}"}}"#,
                thinpack_pack::TEMPLATE_API
            )
            .as_bytes(),
        );

        // Stale version template under active kit -> PRUNE.
        let stale_dir = root
            .join("link-kits")
            .join(&active_kit)
            .join("0000000000000002");
        write_bytes(&stale_dir.join("thinpack-rt"), &[2; 200]);
        write_bytes(
            &stale_dir.join("meta.json"),
            br#"{"version":"0.0.1","template_api":"2"}"#,
        );

        // Unused kit -> PRUNE.
        let unused_dir = root
            .join("link-kits")
            .join(&unused_kit)
            .join("0000000000000003");
        write_bytes(&unused_dir.join("thinpack-rt"), &[3; 300]);

        // Old fetched kit version -> PRUNE; current version -> KEEP.
        write_bytes(
            &root.join("kits/0.0.1/x86_64-unknown-linux-gnu/kit.json"),
            b"{}",
        );
        write_bytes(
            &root
                .join("kits")
                .join(VERSION)
                .join("x86_64-unknown-linux-gnu/kit.json"),
            b"{}",
        );

        // Bytecode files exceeding 500-byte cap: oldest should be evicted.
        let bc = root.join("bytecode");
        let old_qbc = bc.join("0001.qbc");
        let new_qbc = bc.join("0002.qbc");
        write_bytes(&old_qbc, &[4; 400]);
        let old_time = SystemTime::now() - Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&old_qbc)
            .unwrap()
            .set_modified(old_time)
            .unwrap();
        write_bytes(&new_qbc, &[5; 400]);

        let active = BTreeSet::from([active_kit]);
        let report = prune_cache(root, &active, 500).unwrap();
        assert_eq!(report.templates_removed, 2);
        assert_eq!(report.kits_removed, 1);
        assert_eq!(report.bytecode_removed, 1);
        assert!(keep_dir.exists());
        assert!(!stale_dir.exists());
        assert!(!unused_dir.exists());
        assert!(!root.join("kits/0.0.1").exists());
        assert!(root.join("kits").join(VERSION).exists());
        assert!(!old_qbc.exists());
        assert!(new_qbc.exists());
    }

    #[cfg(unix)]
    #[test]
    fn clean_refuses_to_remove_symlinked_cache_bucket() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let victim = root.join("outside-victim");
        write_bytes(&victim.join("keep.txt"), b"important");
        symlink(&victim, root.join("bytecode")).unwrap();

        let err = clean_cache(
            root,
            &CacheCleanArgs {
                templates: false,
                bytecode: true,
                wasm: false,
                all: false,
            },
        )
        .expect_err("symlinked bucket must be rejected");
        assert!(err.to_string().contains("symlinked cache path"), "{err}");
        assert!(victim.join("keep.txt").is_file());
    }
}
