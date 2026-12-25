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

#[derive(Clone, Copy)]
enum BucketKind {
    NestedDirs,
    QbcFiles,
    AllFiles,
}

const BUCKETS: &[(&str, &str, BucketKind)] = &[
    ("templates", "link-kits", BucketKind::NestedDirs),
    ("bytecode", "bytecode", BucketKind::QbcFiles),
    ("wasm", "wasm", BucketKind::AllFiles),
    ("kits", "kits", BucketKind::NestedDirs),
    ("launcher", "launcher", BucketKind::AllFiles),
];

pub(crate) fn cache_command(args: CacheArgs) -> Result<()> {
    let root = thinpack_secure_fs::cache_root()?;
    match args.command {
        CacheCommand::Dir => println!("{}", root.display()),
        CacheCommand::Info => print!("{}", format_cache_info(&root)),
        CacheCommand::Prune => {
            let max_bc = std::env::var_os("THINPACK_BC_CACHE_MAX_MB")
                .and_then(|v| v.to_str()?.trim().parse::<u64>().ok())
                .map_or(DEFAULT_BC_CACHE_MAX_MB * BYTES_PER_MIB, |mb| {
                    mb.saturating_mul(BYTES_PER_MIB)
                });
            let (t, k, b, freed) = prune_cache(&root, &link_kit::installed_kit_ids(&root), max_bc)?;
            let parts: Vec<_> = [(t, "template"), (k, "kit"), (b, "bytecode file")]
                .into_iter()
                .filter(|&(n, _)| n > 0)
                .map(|(n, s)| format!("{n} {s}{}", if n == 1 { "" } else { "s" }))
                .collect();
            if parts.is_empty() {
                println!("cache is already clean");
            } else {
                println!(
                    "pruned {} ({} freed)",
                    parts.join(", "),
                    format_bytes(freed)
                );
            }
        }
        CacheCommand::Clean(clean) => {
            let (buckets, freed) = clean_cache(&root, &clean)?;
            if buckets.is_empty() {
                println!("cache is already empty");
            } else {
                println!(
                    "cleaned {} ({} freed)",
                    buckets.join(", "),
                    format_bytes(freed)
                );
            }
        }
    }
    Ok(())
}

fn format_cache_info(root: &Path) -> String {
    let (mut total_items, mut total_bytes) = (0usize, 0u64);
    let mut rows: Vec<_> = BUCKETS
        .iter()
        .map(|&(name, subdir, kind)| {
            let path = root.join(subdir);
            let (items, bytes) = measure_bucket(&path, kind);
            total_items += items;
            total_bytes = total_bytes.saturating_add(bytes);
            (
                name,
                items.to_string(),
                format_bytes(bytes),
                path.display().to_string(),
            )
        })
        .collect();
    rows.push((
        "total",
        total_items.to_string(),
        format_bytes(total_bytes),
        String::new(),
    ));

    let nw = rows.iter().fold("bucket".len(), |w, r| w.max(r.0.len()));
    let iw = rows.iter().fold("items".len(), |w, r| w.max(r.1.len()));
    let sw = rows.iter().fold("size".len(), |w, r| w.max(r.2.len()));

    let mut out = format!("cache directory: {}\n\n", root.display());
    let _ = writeln!(
        out,
        "{:<nw$}  {:>iw$}  {:>sw$}  path",
        "bucket", "items", "size"
    );
    for (name, items, size, path) in rows {
        let sep = if path.is_empty() { "" } else { "  " };
        let _ = writeln!(out, "{name:<nw$}  {items:>iw$}  {size:>sw$}{sep}{path}");
    }
    out
}

fn measure_bucket(path: &Path, kind: BucketKind) -> (usize, u64) {
    if !is_real_dir(path) {
        return (0, 0);
    }
    let (mut items, mut bytes) = (0usize, 0u64);
    for (file_path, meta) in walk_real_files(path) {
        bytes = bytes.saturating_add(meta.len());
        match kind {
            BucketKind::AllFiles => items += 1,
            BucketKind::QbcFiles if file_path.extension() == Some(OsStr::new("qbc")) => items += 1,
            BucketKind::QbcFiles | BucketKind::NestedDirs => {}
        }
    }
    if matches!(kind, BucketKind::NestedDirs) {
        items = real_child_dirs(path)
            .flat_map(|d| real_child_dirs(&d))
            .count();
    }
    (items, bytes)
}

fn walk_real_files(path: &Path) -> impl Iterator<Item = (PathBuf, fs::Metadata)> {
    WalkDir::new(path)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || fs::symlink_metadata(e.path()).is_ok_and(|m| !is_symlink_or_reparse_point(&m))
        })
        .flatten()
        .filter_map(|e| {
            let p = e.into_path();
            let m = fs::symlink_metadata(&p).ok()?;
            is_real_file(&m).then_some((p, m))
        })
}

fn real_child_dirs(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| is_real_dir(p))
}

fn read_real_dirs(dir: &Path, exe: Option<&Path>) -> Result<Vec<PathBuf>> {
    if !is_real_dir(dir) {
        return Ok(Vec::new());
    }
    let mut dirs = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let p = entry?.path();
        if is_real_dir(&p) && !contains_active_exe(&p, exe) {
            dirs.push(p);
        }
    }
    Ok(dirs)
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
        .is_ok_and(|m| !is_symlink_or_reparse_point(&m) && m.file_type().is_dir())
}

fn is_real_file(meta: &fs::Metadata) -> bool {
    !is_symlink_or_reparse_point(meta) && meta.file_type().is_file()
}

fn contains_active_exe(dir: &Path, current_exe: Option<&Path>) -> bool {
    current_exe.is_some_and(|exe| dir.canonicalize().is_ok_and(|c| exe.starts_with(&c)))
}

#[derive(Deserialize)]
struct PartialTemplateMeta {
    version: Option<String>,
    template_api: Option<String>,
}

fn is_stale_template_dir(dir: &Path) -> bool {
    let path = dir.join("meta.json");
    let ok_file = fs::symlink_metadata(&path).is_ok_and(|s| is_real_file(&s));
    ok_file
        && fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<PartialTemplateMeta>(&b).ok())
            .is_some_and(|m| {
                m.version.as_deref().is_some_and(|v| v != VERSION)
                    || m.template_api
                        .as_deref()
                        .is_some_and(|a| a != thinpack_pack::TEMPLATE_API)
            })
}

fn prune_cache(
    root: &Path,
    active_kit_ids: &BTreeSet<String>,
    max_bytecode_bytes: u64,
) -> Result<(usize, usize, usize, u64)> {
    let (mut templates, mut kits, mut bytecode, mut freed) = (0usize, 0usize, 0usize, 0u64);
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok());
    let mut rm = |p: &Path| -> Result<()> {
        freed = freed.saturating_add(remove_real_dir_all(p)?);
        Ok(())
    };

    // 1. Prune stale runtime templates in `<cache>/link-kits/<kit_id>/<cap_hash>/`.
    for kit in read_real_dirs(&root.join("link-kits"), exe.as_deref())? {
        let id = kit.file_name().unwrap_or_default().to_string_lossy();
        if !active_kit_ids.is_empty() && !active_kit_ids.contains(id.as_ref()) {
            templates += real_child_dirs(&kit).count().max(1);
            rm(&kit)?;
            continue;
        }
        for hash in read_real_dirs(&kit, exe.as_deref())? {
            if is_stale_template_dir(&hash) {
                rm(&hash)?;
                templates += 1;
            }
        }
        let _ = fs::remove_dir(&kit);
    }

    // 2. Prune fetched cross-pack kits for older Thinpack versions in `<cache>/kits/<version>/`.
    for ver in read_real_dirs(&root.join("kits"), exe.as_deref())? {
        if ver.file_name().is_some_and(|name| name != VERSION) {
            kits += real_child_dirs(&ver).count().max(1);
            rm(&ver)?;
        }
    }

    // 3. Trim `.qbc` bytecode cache by mtime (LRU) and remove stale tmp files.
    let bc = root.join("bytecode");
    if is_real_dir(&bc) {
        let (removed, bc_freed) = prune_bytecode_dir(&bc, max_bytecode_bytes)?;
        bytecode += removed;
        freed = freed.saturating_add(bc_freed);
    }
    Ok((templates, kits, bytecode, freed))
}

fn prune_bytecode_dir(dir: &Path, max_bytes: u64) -> Result<(usize, u64)> {
    let now = SystemTime::now();
    let mut entries = Vec::new();
    let (mut total, mut removed, mut freed) = (0u64, 0usize, 0u64);

    for entry in fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        let Some(meta) = fs::symlink_metadata(&path).ok().filter(is_real_file) else {
            continue;
        };
        let (name_os, mtime) = (entry.file_name(), meta.modified().unwrap_or(UNIX_EPOCH));
        let name = name_os.to_string_lossy();
        if name.starts_with(".bytecode-") && name.ends_with(".tmp") {
            let stale = now.duration_since(mtime).is_ok_and(|a| a >= STALE_TMP_AGE);
            if stale && fs::remove_file(&path).is_ok() {
                (removed, freed) = (removed + 1, freed.saturating_add(meta.len()));
            }
        } else if path.extension() == Some(OsStr::new("qbc")) {
            total = total.saturating_add(meta.len());
            entries.push((path, meta.len(), mtime));
        }
    }

    if total > max_bytes {
        entries.sort_by(|l, r| l.2.cmp(&r.2).then_with(|| l.0.cmp(&r.0)));
        for (path, len, _) in entries {
            if total <= max_bytes {
                break;
            }
            match fs::remove_file(&path) {
                Ok(()) => (removed, freed) = (removed + 1, freed.saturating_add(len)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(e).with_context(|| format!("cannot remove {}", path.display()));
                }
            }
            total = total.saturating_sub(len);
        }
    }
    Ok((removed, freed))
}

fn clean_cache(root: &Path, args: &CacheCleanArgs) -> Result<(Vec<&'static str>, u64)> {
    let all = args.all
        || (!args.templates && !args.bytecode && !args.wasm && !args.kits && !args.launcher);
    let (mut cleaned, mut freed) = (Vec::new(), 0u64);
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.canonicalize().ok());

    for &(label, subdir, _) in BUCKETS {
        let selected = all
            || match label {
                "templates" => args.templates,
                "bytecode" => args.bytecode,
                "wasm" => args.wasm,
                "kits" => args.kits,
                "launcher" => args.launcher,
                _ => false,
            };
        if !selected {
            continue;
        }
        let bucket = root.join(subdir);
        let p = bucket.display();
        let meta = match fs::symlink_metadata(&bucket) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("cannot access {p}")),
        };
        if is_symlink_or_reparse_point(&meta) {
            bail!("refusing to remove symlinked cache path {p}");
        }
        if !meta.file_type().is_dir() {
            bail!("refusing to remove non-directory cache path {p}");
        }
        if contains_active_exe(&bucket, exe.as_deref()) {
            eprintln!(
                "thinpack: skipping active {label} cache directory {p} (current executable lives here)"
            );
            continue;
        }
        freed = freed.saturating_add(remove_real_dir_all(&bucket)?);
        cleaned.push(label);
    }
    Ok((cleaned, freed))
}

fn remove_real_dir_all(dir: &Path) -> Result<u64> {
    let p = dir.display();
    let meta = fs::symlink_metadata(dir).with_context(|| format!("cannot inspect {p}"))?;
    if is_symlink_or_reparse_point(&meta) || !meta.file_type().is_dir() {
        bail!("refusing to remove non-directory {p}");
    }
    let bytes = walk_real_files(dir).fold(0u64, |acc, (_, m)| acc.saturating_add(m.len()));
    fs::remove_dir_all(dir).with_context(|| format!("cannot remove {p}"))?;
    Ok(bytes)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "human-readable byte formatting only needs 1 decimal place of precision"
)]
pub(crate) fn format_bytes(bytes: u64) -> String {
    let units = [
        (1u64 << 30, 2, "GiB"),
        (1 << 20, 1, "MiB"),
        (1 << 10, 1, "KiB"),
    ];
    for (unit, prec, label) in units {
        if bytes >= unit {
            return format!("{:.prec$} {label}", bytes as f64 / unit as f64);
        }
    }
    format!("{bytes} B")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(path: &Path, data: &[u8]) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, data).unwrap();
    }

    #[test]
    fn format_bytes_and_clean_buckets_work_independently() {
        for (n, want) in [
            (0, "0 B"),
            (512, "512 B"),
            (2048, "2.0 KiB"),
            (5 << 20, "5.0 MiB"),
            (2 << 30, "2.00 GiB"),
        ] {
            assert_eq!(format_bytes(n), want);
        }

        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        put(
            &r.join("link-kits/kit-a/0000000000000001/thinpack-rt"),
            &[1; 1024],
        );
        put(&r.join("bytecode/0001.qbc"), &[2; 2048]);
        put(&r.join("bytecode/0002.qbc"), &[3; 1024]);
        put(&r.join("wasm/libiwasm.so"), &[4; 4096]);
        put(
            &r.join("kits/0.8.12/aarch64-apple-darwin/kit.json"),
            &[5; 512],
        );
        put(
            &r.join("launcher/thinpack-0.8.12-x86_64-unknown-linux-gnu/thinpack"),
            &[6; 1536],
        );

        let info = format_cache_info(r);
        for s in [
            "templates",
            "bytecode",
            "wasm",
            "kits",
            "launcher",
            "10.0 KiB",
        ] {
            assert!(info.contains(s), "{info}");
        }
        let bc = CacheCleanArgs {
            bytecode: true,
            ..Default::default()
        };
        assert_eq!(clean_cache(r, &bc).unwrap(), (vec!["bytecode"], 3072));
        assert!(
            !r.join("bytecode").exists()
                && r.join("link-kits").exists()
                && r.join("wasm").exists()
                && r.join("kits").exists()
                && r.join("launcher").exists()
        );
        let kits_only = CacheCleanArgs {
            kits: true,
            ..Default::default()
        };
        assert_eq!(clean_cache(r, &kits_only).unwrap(), (vec!["kits"], 512));
        assert!(!r.join("kits").exists() && r.join("launcher").exists());
        let launcher_only = CacheCleanArgs {
            launcher: true,
            ..Default::default()
        };
        assert_eq!(
            clean_cache(r, &launcher_only).unwrap(),
            (vec!["launcher"], 1536)
        );
        assert!(!r.join("launcher").exists() && r.join("link-kits").exists());
        let all = CacheCleanArgs {
            all: true,
            ..Default::default()
        };
        assert_eq!(
            clean_cache(r, &all).unwrap(),
            (vec!["templates", "wasm"], 5120)
        );
        assert!(!r.join("link-kits").exists() && !r.join("wasm").exists());
    }

    #[test]
    fn prune_removes_old_version_templates_unused_kits_and_trims_bytecode() {
        let dir = tempfile::tempdir().unwrap();
        let r = dir.path();
        let (active, unused) = ("a".repeat(64), "b".repeat(64));
        let keep = r.join(format!("link-kits/{active}/0000000000000001"));
        let stale = r.join(format!("link-kits/{active}/0000000000000002"));
        let dead = r.join(format!("link-kits/{unused}/0000000000000003"));
        let api = thinpack_pack::TEMPLATE_API;
        put(&keep.join("thinpack-rt"), &[1; 100]);
        put(
            &keep.join("meta.json"),
            format!(r#"{{"version":"{VERSION}","template_api":"{api}"}}"#).as_bytes(),
        );
        put(&stale.join("thinpack-rt"), &[2; 200]);
        put(
            &stale.join("meta.json"),
            br#"{"version":"0.0.1","template_api":"2"}"#,
        );
        put(&dead.join("thinpack-rt"), &[3; 300]);
        put(
            &r.join("kits/0.0.1/x86_64-unknown-linux-gnu/kit.json"),
            b"{}",
        );
        put(
            &r.join(format!("kits/{VERSION}/x86_64-unknown-linux-gnu/kit.json")),
            b"{}",
        );

        let (old, new) = (r.join("bytecode/0001.qbc"), r.join("bytecode/0002.qbc"));
        put(&old, &[4; 400]);
        let old_t = SystemTime::now() - Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(old_t)
            .unwrap();
        put(&new, &[5; 400]);

        let (t, k, b, _) = prune_cache(r, &BTreeSet::from([active]), 500).unwrap();
        assert_eq!((t, k, b), (2, 1, 1));
        assert!(keep.exists() && !stale.exists() && !dead.exists());
        assert!(!r.join("kits/0.0.1").exists() && r.join(format!("kits/{VERSION}")).exists());
        assert!(!old.exists() && new.exists());
    }

    #[cfg(unix)]
    #[test]
    fn clean_refuses_to_remove_symlinked_cache_bucket() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("outside-victim");
        put(&victim.join("keep.txt"), b"important");
        symlink(&victim, dir.path().join("bytecode")).unwrap();

        let args = CacheCleanArgs {
            bytecode: true,
            ..Default::default()
        };
        let err = clean_cache(dir.path(), &args).expect_err("symlinked bucket");
        assert!(
            err.to_string().contains("symlinked cache path") && victim.join("keep.txt").is_file()
        );
    }
}
