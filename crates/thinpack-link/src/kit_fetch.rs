//! Standalone link-kit discovery, download, SHA-256 verification, and cache management.
//! Cached kits live at `<cache_root>/kits/<version>/<triple>/`; remote fetches use `curl`/`wget`.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fmt::{Display, Write as _};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use flate2::read::GzDecoder;
use sha2::{Digest as _, Sha256};
use tar::{Archive, EntryType};
use thinpack_pack::TEMPLATE_API;
use thinpack_secure_fs::prepare_private_directory;
use thiserror::Error;

use crate::{KitManifest, Target};

pub const LINK_KIT_DOCS_URL: &str =
    "https://github.com/thinpack-js/thinpack.js/blob/main/docs/link-kit.md";
pub const RELEASE_DOWNLOAD_BASE: &str =
    "https://github.com/thinpack-js/thinpack.js/releases/download";
pub const ENV_BASE_URL: &str = "THINPACK_BASE_URL";
pub const ENV_OFFLINE: &str = "THINPACK_OFFLINE";

const MAX_CHECKSUMS_BYTES: u64 = 1024 * 1024;
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const KIT_TOP_DIR: &str = "link-kit";

type Res<T> = Result<T, KitFetchError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KitLocation {
    Bundled,
    Cached,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledKit {
    pub location: KitLocation,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetStatus {
    pub target: Target,
    pub is_host: bool,
    pub installed: Option<InstalledKit>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FetchConfig {
    pub cache_root: PathBuf,
    pub version: String,
    pub base_url: Option<String>,
    pub offline: bool,
}

impl FetchConfig {
    #[must_use]
    pub fn from_env(cache_root: PathBuf, version: impl Into<String>, offline_flag: bool) -> Self {
        let base_url = std::env::var(ENV_BASE_URL)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty());
        Self {
            cache_root,
            version: version.into(),
            base_url,
            offline: offline_flag || is_offline_env(),
        }
    }

    #[must_use]
    pub fn release_base_url(&self) -> String {
        release_base_url(&self.version, self.base_url.as_deref())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallStatus {
    AlreadyCached,
    Downloaded { archive: String, bytes: u64 },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddKitResult {
    pub path: PathBuf,
    pub status: InstallStatus,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoveKitResult {
    Removed(PathBuf),
    NotInstalled(PathBuf),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FetchEvent<'a> {
    Downloading {
        target: Target,
        archive: &'a str,
    },
    Installed {
        target: Target,
        archive: &'a str,
        bytes: u64,
        path: &'a Path,
    },
}

#[derive(Debug, Error)]
pub enum KitFetchError {
    #[error("{message}")]
    Offline { target: Target, message: String },
    #[error("invalid Thinpack version `{version}` for link-kit lookup")]
    InvalidVersion { version: String },
    #[error("unsupported download URL `{url}`: expected https://, http://, or file://")]
    UnsupportedUrl { url: String },
    #[error(
        "neither `curl` nor `wget` was found in PATH; install `curl` or pass `--link-kit <dir>`"
    )]
    MissingDownloader,
    #[error("failed to download {url}: {message}")]
    DownloadFailed { url: String, message: String },
    #[error("SHA256SUMS has no entry for {archive}")]
    MissingChecksum { archive: String },
    #[error("checksum mismatch for {archive}: expected {expected}, got {actual}")]
    ChecksumMismatch {
        archive: String,
        expected: String,
        actual: String,
    },
    #[error("unsafe entry `{entry}` in {archive}: {reason}")]
    UnsafeArchiveEntry {
        archive: String,
        entry: String,
        reason: String,
    },
    #[error("invalid link kit in {archive}: {message}")]
    InvalidKit { archive: String, message: String },
    #[error("{}: {message}", path.display())]
    Io { path: PathBuf, message: String },
}

fn io_err(path: &Path, err: impl Display) -> KitFetchError {
    KitFetchError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

#[must_use]
pub fn kit_archive_name(version: &str, target: Target) -> String {
    let (v, t) = (bare_version(version), target.triple);
    format!("thinpack-link-kit-{v}-{t}.tar.gz")
}

#[must_use]
pub fn cached_kit_dir(cache_root: &Path, version: &str, target: Target) -> PathBuf {
    let v = bare_version(version);
    cache_root.join("kits").join(v).join(target.triple)
}

#[must_use]
pub fn release_base_url(version: &str, base_url_override: Option<&str>) -> String {
    let custom = base_url_override.map(str::trim).filter(|v| !v.is_empty());
    let def = || format!("{RELEASE_DOWNLOAD_BASE}/v{}", bare_version(version));
    custom.map_or_else(def, |u| u.trim_end_matches('/').to_owned())
}

#[must_use]
pub fn is_offline_env() -> bool {
    parse_offline_flag(std::env::var(ENV_OFFLINE).ok().as_deref())
}

#[must_use]
pub fn missing_kit_diagnostic(target: Target, searched: Option<&Path>, offline: bool) -> String {
    let (short, triple) = (target.short_name(), target.triple);
    let pfx = searched.map_or_else(String::new, |p| format!("{}: ", p.display()));
    let (st, when) = if offline {
        (" and offline mode is enabled", "when online")
    } else {
        ("", "to download it")
    };
    format!(
        "{pfx}link kit for {triple} ({short}) is not installed locally{st}.\n\
         Run `thinpack target add {short}` {when}, or pass `--link-kit <dir>`.\n\
         See {LINK_KIT_DOCS_URL} for cross-compiling instructions."
    )
}

#[must_use]
pub fn find_cached_kit(cache_root: &Path, version: &str, target: Target) -> Option<PathBuf> {
    let bare = valid_version(version).ok()?;
    let dir = cached_kit_dir(cache_root, bare, target);
    is_matching_kit_dir(&dir, target, bare).then_some(dir)
}

#[must_use]
pub fn find_installed_kit(
    target: Target,
    cache_root: &Path,
    version: &str,
    exe_dir: Option<&Path>,
) -> Option<InstalledKit> {
    let bare = valid_version(version).ok()?;
    let bundled = exe_dir
        .into_iter()
        .flat_map(|d| [d.join(KIT_TOP_DIR), d.join("link-kits").join(target.triple)])
        .map(|p| (KitLocation::Bundled, p));
    let cached = cached_kit_dir(cache_root, bare, target);
    let (location, path) = bundled
        .chain([(KitLocation::Cached, cached)])
        .find(|(_, p)| is_matching_kit_dir(p, target, bare))?;
    Some(InstalledKit { location, path })
}

#[must_use]
pub fn list_targets(cache_root: &Path, version: &str, exe_dir: Option<&Path>) -> Vec<TargetStatus> {
    let host = Target::current();
    let one = |target| TargetStatus {
        target,
        is_host: host == Some(target),
        installed: find_installed_kit(target, cache_root, version, exe_dir),
    };
    Target::ALL.into_iter().map(one).collect()
}

/// # Errors
/// Fails if offline, download/checksum fails, or archive is invalid.
pub fn ensure_kit(config: &FetchConfig, target: Target) -> Result<PathBuf, KitFetchError> {
    ensure_kit_with_reporter(config, target, |_| {})
}

/// # Errors
/// Fails if offline, download/checksum fails, or archive is invalid.
pub fn ensure_kit_with_reporter(
    config: &FetchConfig,
    target: Target,
    on_event: impl FnMut(FetchEvent<'_>),
) -> Result<PathBuf, KitFetchError> {
    add_kit_with_reporter(config, target, on_event).map(|r| r.path)
}

/// # Errors
/// Fails if offline, download/checksum fails, or archive is invalid.
pub fn add_kit(config: &FetchConfig, target: Target) -> Result<AddKitResult, KitFetchError> {
    add_kit_with_reporter(config, target, |_| {})
}

/// # Errors
/// Fails if offline, download/checksum fails, or archive is invalid.
pub fn add_kit_with_reporter(
    config: &FetchConfig,
    target: Target,
    mut on_event: impl FnMut(FetchEvent<'_>),
) -> Result<AddKitResult, KitFetchError> {
    let bare = valid_version(&config.version)?;
    let final_dir = cached_kit_dir(&config.cache_root, bare, target);
    let done = |path, status| Ok(AddKitResult { path, status });
    if is_matching_kit_dir(&final_dir, target, bare) {
        return done(final_dir, InstallStatus::AlreadyCached);
    }
    if config.offline {
        let message = missing_kit_diagnostic(target, Some(&final_dir), true);
        return Err(KitFetchError::Offline { target, message });
    }
    let kits = config.cache_root.join("kits");
    let ver_dir = kits.join(bare);
    for dir in [config.cache_root.as_path(), &kits, &ver_dir] {
        prepare_private_directory(dir, true).map_err(|e| io_err(dir, e))?;
    }
    let _lock = acquire_target_lock(&ver_dir, target)?;
    if is_matching_kit_dir(&final_dir, target, bare) {
        return done(final_dir, InstallStatus::AlreadyCached);
    }
    let archive = kit_archive_name(bare, target);
    let (base_url, ua) = (config.release_base_url(), format!("thinpack/{bare}"));
    // Stage inside `ver_dir` so final `fs::rename` is same-filesystem atomic.
    let staging = tempfile::tempdir_in(&ver_dir).map_err(|e| io_err(&ver_dir, e))?;
    let fetch = |name: &str, max: u64| -> Res<(PathBuf, u64)> {
        let p = staging.path().join(name);
        let n = download_to_file(&format!("{base_url}/{name}"), &p, max, &ua)?;
        Ok((p, n))
    };
    let (sums_p, _) = fetch("SHA256SUMS", MAX_CHECKSUMS_BYTES)?;
    let sums = fs::read_to_string(&sums_p).map_err(|e| io_err(&sums_p, e))?;
    let expected = parse_sha256sums_entry(&sums, &archive)?;
    on_event(FetchEvent::Downloading {
        target,
        archive: &archive,
    });
    let (archive_p, bytes) = fetch(&archive, MAX_ARCHIVE_BYTES)?;
    let actual = sha256_file(&archive_p)?;
    if actual != expected {
        return Err(KitFetchError::ChecksumMismatch {
            archive,
            expected,
            actual,
        });
    }
    let extracted = staging.path().join("kit");
    prepare_private_directory(&extracted, true).map_err(|e| io_err(&extracted, e))?;
    extract_kit(&archive_p, &archive, &extracted, target, bare)?;
    publish_kit(&extracted, &final_dir, target, bare)?;
    on_event(FetchEvent::Installed {
        target,
        archive: &archive,
        bytes,
        path: &final_dir,
    });
    done(final_dir, InstallStatus::Downloaded { archive, bytes })
}

/// # Errors
/// Fails if `version` is invalid, the path is a symlink/non-directory, or removal fails.
pub fn remove_kit(
    cache_root: &Path,
    version: &str,
    target: Target,
) -> Result<RemoveKitResult, KitFetchError> {
    let dir = cached_kit_dir(cache_root, valid_version(version)?, target);
    let check = || match fs::symlink_metadata(&dir) {
        Ok(m) if is_regular_dir(&m) => Ok(true),
        Ok(_) => Err(io_err(&dir, "non-directory or symlink kit path")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_err(&dir, e)),
    };
    if !check()? {
        return Ok(RemoveKitResult::NotInstalled(dir));
    }
    let parent = dir.parent();
    let _lock = parent.map(|p| acquire_target_lock(p, target)).transpose()?;
    if !check()? || !remove_dir_if_exists(&dir)? {
        return Ok(RemoveKitResult::NotInstalled(dir));
    }
    Ok(RemoveKitResult::Removed(dir))
}

fn bare_version(version: &str) -> &str {
    let t = version.trim();
    t.strip_prefix('v').unwrap_or(t)
}

fn valid_version(v: &str) -> Res<&str> {
    let b = bare_version(v);
    let ok = !b.is_empty() && !b.starts_with('.') && !b.contains("..");
    let chars = b
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'+'));
    if ok && chars {
        return Ok(b);
    }
    Err(KitFetchError::InvalidVersion { version: v.into() })
}

fn parse_offline_flag(value: Option<&str>) -> bool {
    const ON: &[&str] = &["1", "true", "yes", "on"];
    value.is_some_and(|s| ON.iter().any(|k| s.trim().eq_ignore_ascii_case(k)))
}

fn is_regular_dir(meta: &Metadata) -> bool {
    !meta.file_type().is_symlink() && meta.is_dir()
}

fn is_sha256_hex(s: &str, upper: bool) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && (upper || !b.is_ascii_uppercase()))
}

fn is_matching_kit_dir(dir: &Path, target: Target, bare: &str) -> bool {
    fs::symlink_metadata(dir).is_ok_and(|m| is_regular_dir(&m))
        && dir.join("link.args").is_file()
        && KitManifest::load(&dir.join("kit.json"))
            .is_ok_and(|m| m.validate(target, bare, TEMPLATE_API).is_ok())
}

#[cfg(unix)]
fn set_mode(opts: &mut OpenOptions, mode: u32) {
    std::os::unix::fs::OpenOptionsExt::mode(opts, mode);
}

#[cfg(not(unix))]
const fn set_mode(_opts: &mut OpenOptions, _mode: u32) {}

fn acquire_target_lock(version_dir: &Path, target: Target) -> Res<File> {
    let lock_path = version_dir.join(format!(".{}.lock", target.triple));
    if fs::symlink_metadata(&lock_path).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(io_err(&lock_path, "refusing to lock symlink path"));
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    set_mode(&mut opts, 0o600);
    let lock = opts.open(&lock_path).map_err(|e| io_err(&lock_path, e))?;
    lock.lock().map_err(|e| io_err(&lock_path, e))?;
    Ok(lock)
}

fn retry_windows_io<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    #[cfg(windows)]
    for attempt in 1..5u64 {
        match op() {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                std::thread::sleep(std::time::Duration::from_millis(50 * attempt));
            }
            res => return res,
        }
    }
    op()
}

fn remove_dir_if_exists(dir: &Path) -> Res<bool> {
    match retry_windows_io(|| fs::remove_dir_all(dir)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(io_err(dir, e)),
    }
}

fn publish_kit(staged: &Path, dest: &Path, target: Target, bare: &str) -> Res<()> {
    let Err(first) = retry_windows_io(|| fs::rename(staged, dest)) else {
        return Ok(());
    };
    if is_matching_kit_dir(dest, target, bare) {
        return Ok(());
    }
    let Ok(meta) = fs::symlink_metadata(dest) else {
        return Err(io_err(dest, first));
    };
    if !is_regular_dir(&meta) {
        return Err(io_err(dest, "existing kit path is not a regular dir"));
    }
    remove_dir_if_exists(dest)?;
    retry_windows_io(|| fs::rename(staged, dest)).or_else(|e| {
        is_matching_kit_dir(dest, target, bare)
            .then_some(())
            .ok_or_else(|| io_err(dest, e))
    })
}

fn parse_sha256sums_entry(s: &str, archive: &str) -> Res<String> {
    let entry = s.lines().find_map(|raw| {
        let l = raw.trim_end_matches('\r');
        let (digest, name) = l.split_once("  ").or_else(|| l.split_once(" *"))?;
        (name == archive && is_sha256_hex(digest, true)).then(|| digest.to_ascii_lowercase())
    });
    entry.ok_or_else(|| KitFetchError::MissingChecksum {
        archive: archive.into(),
    })
}

fn copy_limited(r: impl io::Read, mut w: impl io::Write, max: u64) -> io::Result<Option<u64>> {
    let n = io::copy(&mut r.take(max.saturating_add(1)), &mut w)?;
    if n > max {
        return Ok(None);
    }
    w.flush()?;
    Ok(Some(n))
}

fn build_curl_args(url: &str, dest: &Path, ua: &str) -> Vec<OsString> {
    let https = url.starts_with("https://");
    let proto = if https { "=https" } else { "=http,https" };
    let flags = format!(
        "--fail --silent --show-error --location --retry 3 --connect-timeout 30 \
         --speed-time 30 --speed-limit 1 --proto {proto} --proto-redir {proto} --user-agent"
    );
    let mut args: Vec<OsString> = flags.split_ascii_whitespace().map(OsString::from).collect();
    args.extend([ua.into(), "--output".into()]);
    args.extend([dest.as_os_str().into(), "--".into(), url.into()]);
    args
}

fn build_wget_args(url: &str, dest: &Path, ua: &str) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-q", "--tries=4", "-T", "30", "--user-agent"]
        .map(OsString::from)
        .into();
    args.push(ua.into());
    if url.starts_with("https://") {
        args.push("--https-only".into());
    }
    args.extend([
        "-O".into(),
        dest.as_os_str().into(),
        "--".into(),
        url.into(),
    ]);
    args
}

fn download_to_file(url: &str, dest: &Path, max: u64, ua: &str) -> Res<u64> {
    let dl = |message: String| KitFetchError::DownloadFailed {
        url: url.into(),
        message,
    };
    if url.starts_with("file://") {
        let src = File::open(file_url_to_path(url)?).map_err(|e| dl(e.to_string()))?;
        let out = File::create(dest).map_err(|e| io_err(dest, e))?;
        let copied = copy_limited(src, out, max).map_err(|e| io_err(dest, e))?;
        return copied.ok_or_else(|| {
            let _ = fs::remove_file(dest);
            dl(format!("response exceeded {max} bytes"))
        });
    }
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err(KitFetchError::UnsupportedUrl { url: url.into() });
    }
    let (curl, wget) = (
        build_curl_args(url, dest, ua),
        build_wget_args(url, dest, ua),
    );
    for (tool, args) in [("curl", curl), ("wget", wget)] {
        match Command::new(tool).args(&args).output() {
            Ok(out) if out.status.success() => {
                let size = fs::metadata(dest).map_err(|e| io_err(dest, e))?.len();
                if size <= max {
                    return Ok(size);
                }
                let _ = fs::remove_file(dest);
                return Err(dl(format!("response exceeded {max} bytes ({size} B)")));
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                let msg = stderr.trim();
                return Err(dl(if msg.is_empty() {
                    format!("{tool} exited with {}", out.status)
                } else {
                    msg.to_owned()
                }));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(dl(format!("failed to run {tool}: {e}"))),
        }
    }
    Err(KitFetchError::MissingDownloader)
}

fn file_url_to_path(url: &str) -> Res<PathBuf> {
    let bad = || KitFetchError::UnsupportedUrl { url: url.into() };
    let raw = url.strip_prefix("file://").ok_or_else(bad)?;
    let raw = raw.strip_prefix("localhost").unwrap_or(raw);
    if !raw.starts_with('/') {
        return Err(bad());
    }
    let (mut out, mut bytes) = (Vec::with_capacity(raw.len()), raw.bytes());
    let hex = |it: &mut std::str::Bytes<'_>| char::from(it.next()?).to_digit(16);
    while let Some(byte) = bytes.next() {
        let val = if byte == b'%' {
            let num = (hex(&mut bytes).ok_or_else(bad)? << 4) | hex(&mut bytes).ok_or_else(bad)?;
            u8::try_from(num).ok().filter(|&x| x != 0).ok_or_else(bad)?
        } else {
            byte
        };
        out.push(val);
    }
    let decoded = String::from_utf8(out).map_err(|_| bad())?;
    #[cfg(windows)]
    let decoded = match decoded.as_bytes() {
        [b'/', drv, b':', ..] if drv.is_ascii_alphabetic() => decoded[1..].to_owned(),
        _ => decoded,
    };
    (!decoded.is_empty())
        .then(|| PathBuf::from(decoded))
        .ok_or_else(bad)
}

fn sha256_file(path: &Path) -> Res<String> {
    let mut file = File::open(path).map_err(|e| io_err(path, e))?;
    let (mut hasher, mut buf) = (Sha256::new(), [0u8; 16 * 1024]);
    loop {
        let n = file.read(&mut buf).map_err(|e| io_err(path, e))?;
        if n == 0 {
            return Ok(format_hex(&hasher.finalize()));
        }
        hasher.update(&buf[..n]);
    }
}

fn format_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn extract_kit(path: &Path, archive: &str, dest: &Path, target: Target, bare: &str) -> Res<()> {
    let bad = |message: String| KitFetchError::InvalidKit {
        archive: archive.into(),
        message,
    };
    let rej = |entry: &str, reason: String| KitFetchError::UnsafeArchiveEntry {
        archive: archive.into(),
        entry: entry.into(),
        reason,
    };
    let file = File::open(path).map_err(|e| io_err(path, e))?;
    let mut tar = Archive::new(GzDecoder::new(file));
    let entries = tar.entries().map_err(|e| bad(format!("tar: {e}")))?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    set_mode(&mut opts, 0o644);
    let (mut total, mut count) = (0u64, 0usize);
    for entry in entries {
        let mut entry = entry.map_err(|e| bad(format!("corrupt tar entry: {e}")))?;
        let kind = entry.header().entry_type();
        let raw = entry.path().map_err(|e| bad(format!("tar path: {e}")))?;
        let Some(p_str) = raw.to_str().map(str::to_owned) else {
            return Err(rej(&raw.to_string_lossy(), "non-UTF-8 path".into()));
        };
        if !matches!(kind, EntryType::Regular | EntryType::Directory) {
            return Err(rej(&p_str, format!("unsupported type {kind:?}")));
        }
        let is_dir = kind == EntryType::Directory;
        let rel = validate_entry_path(&p_str, is_dir).map_err(|r| rej(&p_str, r.into()))?;
        let Some(rel) = rel else { continue };
        let out_path = dest.join(rel);
        if is_dir {
            fs::create_dir_all(&out_path).map_err(|e| io_err(&out_path, e))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err(parent, e))?;
        }
        let out = opts.open(&out_path).map_err(|e| match e.kind() {
            io::ErrorKind::AlreadyExists => rej(&p_str, "duplicate entry".into()),
            _ => io_err(&out_path, e),
        })?;
        let rem = MAX_EXTRACTED_BYTES.saturating_sub(total);
        let written = copy_limited(&mut entry, out, rem)
            .map_err(|e| io_err(&out_path, e))?
            .ok_or_else(|| rej(&p_str, format!("exceeds {MAX_EXTRACTED_BYTES} B")))?;
        total = total.saturating_add(written);
        count += 1;
    }
    if count == 0 {
        return Err(bad("archive contains no files".into()));
    }
    verify_kit_dir(dest, target, bare).map_err(bad)
}

fn validate_entry_path(s: &str, is_dir: bool) -> Result<Option<PathBuf>, &'static str> {
    if s.is_empty() || s.contains(['\\', '\0']) {
        return Err("invalid separator or NUL byte");
    }
    let mut parts = Vec::new();
    for c in Path::new(s).components() {
        match c {
            Component::Normal(p) => parts.push(p),
            Component::CurDir => {}
            _ => return Err("path escapes archive root"),
        }
    }
    match (parts.as_slice(), is_dir) {
        ([first, ..], _) if *first != KIT_TOP_DIR => Err("entry outside `link-kit/`"),
        ([] | [_], true) => Ok(None),
        ([], false) => Err("empty entry path"),
        ([_], false) => Err("`link-kit` must be a directory"),
        ([_, rest @ ..], _) => Ok(Some(rest.iter().collect())),
    }
}

fn verify_kit_dir(dir: &Path, target: Target, bare: &str) -> Result<(), String> {
    let manifest = KitManifest::load(&dir.join("kit.json")).map_err(|e| e.to_string())?;
    manifest
        .validate(target, bare, TEMPLATE_API)
        .map_err(|e| e.to_string())?;
    if !dir.join("link.args").is_file() {
        return Err("missing link.args".into());
    }
    let bytes = fs::read(dir.join("SHA256SUMS")).map_err(|e| format!("SHA256SUMS: {e}"))?;
    let sums = std::str::from_utf8(&bytes).map_err(|e| format!("SHA256SUMS UTF-8: {e}"))?;
    let mut seen = HashSet::new();
    for line in sums.lines() {
        let Some((exp, rel)) = line.split_once("  ") else {
            return Err(format!("malformed SHA256SUMS: {line:?}"));
        };
        let p = Path::new(rel);
        let safe = !rel.is_empty()
            && !rel.contains('\\')
            && p.components().all(|c| matches!(c, Component::Normal(_)));
        if !is_sha256_hex(exp, false) || !safe || !seen.insert(rel) {
            return Err(format!("invalid or duplicate SHA256SUMS: {line:?}"));
        }
        if sha256_file(&dir.join(p)).map_err(|e| e.to_string())? != exp {
            return Err(format!("kit file {rel} checksum mismatch"));
        }
    }
    if seen.is_empty() {
        return Err("kit SHA256SUMS has no entries".into());
    }
    let id = format_hex(&Sha256::digest(&bytes));
    if manifest.id != id {
        let m_id = &manifest.id;
        return Err(format!("kit.json id ({m_id}) != SHA256SUMS ({id})"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::{sync::Arc, thread};

    use flate2::{Compression, write::GzEncoder};
    use tar::{Builder, Header};
    use tempfile::TempDir;

    use super::*;
    use crate::{KIT_FORMAT, Platform};

    const VER: &str = "0.8.11";
    fn tgt(name: &str) -> Target {
        Target::parse(name).expect(name)
    }

    struct Fixture {
        tmp: TempDir,
        mirror: PathBuf,
        cache: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let tmp = TempDir::new().expect("tempdir");
            let (mirror, cache) = (tmp.path().join("mirror"), tmp.path().join("cache"));
            fs::create_dir_all(&mirror).expect("mirror");
            Self { tmp, mirror, cache }
        }

        fn cfg(&self, offline: bool) -> FetchConfig {
            let s = self.mirror.to_string_lossy().replace('\\', "/");
            let url = format!("file://{}{s}", if s.starts_with('/') { "" } else { "/" });
            FetchConfig {
                cache_root: self.cache.clone(),
                version: VER.into(),
                base_url: Some(url),
                offline,
            }
        }

        fn sums(&self, archive: &str, d: &str) {
            fs::write(self.mirror.join("SHA256SUMS"), format!("{d}  {archive}\n")).expect("sums");
        }

        fn seal_archive(&self, target: Target, write: impl FnOnce(&mut GzEncoder<File>)) -> String {
            let archive = kit_archive_name(VER, target);
            let dest = self.mirror.join(&archive);
            let mut enc = GzEncoder::new(File::create(&dest).expect("tar"), Compression::fast());
            write(&mut enc);
            enc.finish().expect("gzip");
            self.sums(&archive, &sha256_file(&dest).expect("hash"));
            archive
        }

        fn publish(&self, target: Target) -> String {
            self.publish_as(target, target, KIT_FORMAT, TEMPLATE_API, &[])
        }

        fn publish_as(
            &self,
            target: Target,
            kit_t: Target,
            fmt: u32,
            api: &str,
            extra: &[(&str, EntryType, &[u8])],
        ) -> String {
            let (args, obj) = (b"-pie\ninputs/a.o\n".as_slice(), b"obj".as_slice());
            let sha = |b: &[u8]| format_hex(&Sha256::digest(b));
            let sums = format!("{}  inputs/a.o\n{}  link.args\n", sha(obj), sha(args));
            let manifest = manifest_json(kit_t, fmt, api, &sha(sums.as_bytes()));
            let base = [
                ("link-kit/SHA256SUMS", EntryType::Regular, sums.as_bytes()),
                ("link-kit/inputs/a.o", EntryType::Regular, obj),
                ("link-kit/kit.json", EntryType::Regular, manifest.as_bytes()),
                ("link-kit/link.args", EntryType::Regular, args),
            ];
            self.seal_archive(target, |enc| {
                let mut tar = Builder::new(enc);
                for &(path, kind, data) in base.iter().chain(extra) {
                    let mut h = Header::new_ustar();
                    h.set_entry_type(kind);
                    h.set_mode(0o644);
                    h.set_size(u64::from(kind == EntryType::Regular) * data.len() as u64);
                    if matches!(kind, EntryType::Symlink | EntryType::Link) {
                        h.set_link_name("kit.json").expect("link");
                    }
                    h.set_cksum();
                    tar.append_data(&mut h, path, data).expect("append");
                }
                tar.finish().expect("tar");
            })
        }

        fn publish_raw(&self, target: Target, name: &str, data: &[u8]) {
            let mut h = Header::new_ustar();
            h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
            h.set_entry_type(EntryType::Regular);
            h.set_mode(0o644);
            h.set_size(data.len() as u64);
            h.set_cksum();
            let mut raw = Vec::from(h.as_bytes().as_slice());
            raw.extend_from_slice(data);
            raw.resize(raw.len().next_multiple_of(512) + 1024, 0);
            self.seal_archive(target, |enc| {
                io::Write::write_all(enc, &raw).expect("write");
            });
        }
    }

    fn manifest_json(target: Target, fmt: u32, api: &str, id: &str) -> String {
        let abi = match target.platform {
            Platform::Gnu => "glibc-2.17",
            Platform::Musl => "musl-static",
            Platform::Darwin => "darwin",
            Platform::GnuPe => "gnu-pe-ucrt",
        };
        format!(
            r#"{{"format":{fmt},"target":"{target}","abi":"{abi}","backend":"quickjs","version":"{VER}","template_api":"{api}","id":"{id}","modules":["fs"],"linker":"lld"}}"#
        )
    }

    fn write_kit_dir(dir: &Path, target: Target, api: &str) {
        fs::create_dir_all(dir).expect("dir");
        fs::write(dir.join("link.args"), "-pie\n").expect("args");
        let json = manifest_json(target, KIT_FORMAT, api, &"a".repeat(64));
        fs::write(dir.join("kit.json"), json).expect("json");
    }

    fn has_pair(args: &[OsString], flag: &str, val: impl AsRef<OsStr>) -> bool {
        let pair = [OsString::from(flag), val.as_ref().to_owned()];
        args.windows(2).any(|w| w == pair)
    }

    #[test]
    fn contracts_diagnostics_parsers_and_downloader_args() {
        let (darwin, win) = (tgt("macos-arm64"), tgt("windows-x64"));
        let p = "thinpack-link-kit-0.8.11";
        let (dar_a, win_a) = (format!("{p}-{darwin}.tar.gz"), format!("{p}-{win}.tar.gz"));
        assert_eq!(kit_archive_name(VER, darwin), dar_a);
        assert_eq!(kit_archive_name("v0.8.11", win), win_a);
        let dir = cached_kit_dir(Path::new("/c"), "v0.8.11", darwin);
        assert_eq!(dir, Path::new("/c/kits/0.8.11/aarch64-apple-darwin"));
        let def_url = format!("{RELEASE_DOWNLOAD_BASE}/v{VER}");
        assert_eq!(release_base_url(VER, None), def_url);
        let custom = release_base_url(VER, Some("https://m.ex/v1/"));
        assert_eq!(custom, "https://m.ex/v1");

        let yes = ["1", "true", "TRUE", " yes ", "On"];
        assert!(yes.into_iter().all(|s| parse_offline_flag(Some(s))));
        let no = [None, Some(""), Some("0"), Some("false"), Some("no")];
        assert!(no.into_iter().all(|s| !parse_offline_flag(s)));

        let off = missing_kit_diagnostic(darwin, None, true);
        let has_t = off.contains("aarch64-apple-darwin") && off.contains("target add darwin-arm64");
        assert!(has_t && off.contains(LINK_KIT_DOCS_URL) && !off.contains("See docs/link-kit.md"));
        let on = missing_kit_diagnostic(darwin, Some(Path::new("/tmp/kit")), false);
        assert!(on.starts_with("/tmp/kit: ") && on.contains(LINK_KIT_DOCS_URL));

        let (a, b_up, b_lo) = ("a".repeat(64), "B".repeat(64), "b".repeat(64));
        let sums = format!("{a}  a.tar.gz\r\n{b_up} *k.tar.gz\n");
        assert_eq!(parse_sha256sums_entry(&sums, "k.tar.gz").expect("ok"), b_lo);
        let miss = parse_sha256sums_entry(&sums, "x");
        assert!(matches!(miss, Err(KitFetchError::MissingChecksum { .. })));

        let out = Path::new("/tmp/o");
        let https = build_curl_args("https://ex.com/S", out, "tp/1");
        let http = build_curl_args("http://127.0.0.1/S", out, "tp/1");
        let wget_https = build_wget_args("https://ex.com/S", out, "tp/1");
        let wget_http = build_wget_args("http://127.0.0.1/S", out, "tp/1");
        assert!(has_pair(&https, "--proto", "=https"));
        assert!(has_pair(&https, "--proto-redir", "=https"));
        assert!(has_pair(&http, "--proto", "=http,https"));
        assert!(has_pair(&wget_https, "-T", "30"));
        assert!(has_pair(&wget_https, "--user-agent", "tp/1"));
        assert!(wget_https.iter().any(|arg| arg == "--https-only"));
        assert!(wget_https.iter().any(|arg| arg == "--tries=4"));
        assert!(!wget_http.iter().any(|arg| arg == "--https-only"));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;
            let raw = Path::new(OsStr::from_bytes(b"/tmp/cache-\xff/a.tar.gz"));
            let c_raw = build_curl_args("https://ex.com/a", raw, "tp/1");
            let w_raw = build_wget_args("https://ex.com/a", raw, "tp/1");
            assert!(has_pair(&c_raw, "--output", raw) && has_pair(&w_raw, "-O", raw));
        }
        let p = file_url_to_path("file:///tmp/a%20b/S").expect("url");
        assert_eq!(p, Path::new("/tmp/a b/S"));
        assert!(file_url_to_path("ftp://ex.com/f").is_err());
    }

    #[test]
    fn lifecycle_bundled_cached_offline_and_remove() {
        let fx = Fixture::new();
        let (darwin, win, linux) = (tgt("darwin-arm64"), tgt("windows-x64"), tgt("linux-x64"));
        let archive = fx.publish(darwin);
        assert_eq!(find_cached_kit(&fx.cache, VER, darwin), None);

        let mut evs = Vec::new();
        let added = add_kit_with_reporter(&fx.cfg(false), darwin, |ev| {
            let line = match ev {
                FetchEvent::Downloading { target, archive } => format!("dl:{target}:{archive}"),
                FetchEvent::Installed {
                    target, archive, ..
                } => format!("ok:{target}:{archive}"),
            };
            evs.push(line);
        })
        .expect("add");
        let exp = cached_kit_dir(&fx.cache, VER, darwin);
        assert_eq!(added.path, exp);
        let ok_dl = matches!(added.status, InstallStatus::Downloaded { archive: ref n, bytes } if n == &archive && bytes > 0);
        assert!(ok_dl && exp.join("inputs/a.o").is_file());
        let exp_evs = ["dl", "ok"].map(|k| format!("{k}:{darwin}:{archive}"));
        assert_eq!(evs, exp_evs);

        let off = fx.cfg(true);
        let hit = add_kit(&off, darwin).expect("hit");
        assert_eq!(hit.status, InstallStatus::AlreadyCached);
        assert_eq!(ensure_kit(&off, darwin).expect("ensure"), exp);
        let err = ensure_kit(&off, win).expect_err("offline");
        assert!(matches!(err, KitFetchError::Offline { target, .. } if target == win));
        let msg = err.to_string();
        assert!(msg.contains("thinpack target add windows-x64") && msg.contains(LINK_KIT_DOCS_URL));

        let exe = fx.tmp.path().join("exe");
        write_kit_dir(&exe.join("link-kit"), linux, TEMPLATE_API);
        let statuses = list_targets(&fx.cache, VER, Some(&exe));
        assert_eq!(statuses.len(), Target::ALL.len());
        let loc = |x| {
            let s = statuses.iter().find(|s| s.target == x)?;
            s.installed.as_ref().map(|k| k.location)
        };
        assert_eq!(loc(linux), Some(KitLocation::Bundled));
        assert_eq!(loc(darwin), Some(KitLocation::Cached));
        assert_eq!(loc(win), None);
        assert_eq!(find_installed_kit(win, &fx.cache, VER, Some(&exe)), None);

        let (c, rm1) = (&fx.cache, remove_kit(&fx.cache, VER, darwin).expect("rm"));
        assert_eq!(rm1, RemoveKitResult::Removed(exp.clone()));
        assert_eq!(find_cached_kit(c, VER, darwin), None);
        let rm2 = remove_kit(c, VER, darwin).expect("rm2");
        assert_eq!(rm2, RemoveKitResult::NotInstalled(exp));
    }

    #[test]
    fn replaces_corrupt_or_stale_cache_and_rejects_bad_manifests() {
        let fx = Fixture::new();
        let (cfg, darwin, linux) = (fx.cfg(false), tgt("darwin-x64"), tgt("linux-x64"));
        for (target, kit_t, fmt, api) in [
            (darwin, darwin, KIT_FORMAT, "999"),
            (darwin, darwin, KIT_FORMAT + 1, TEMPLATE_API),
            (linux, darwin, KIT_FORMAT, TEMPLATE_API),
        ] {
            fx.publish_as(target, kit_t, fmt, api, &[]);
            let res = add_kit(&cfg, target);
            assert!(matches!(res, Err(KitFetchError::InvalidKit { .. })));
            assert!(!cached_kit_dir(&fx.cache, VER, target).exists());
        }
        let cached = cached_kit_dir(&fx.cache, VER, darwin);
        write_kit_dir(&cached, darwin, "999");
        fs::write(cached.join("stale"), b"partial").expect("stale");
        assert_eq!(find_cached_kit(&fx.cache, VER, darwin), None);
        fx.publish(darwin);
        assert_eq!(add_kit(&cfg, darwin).expect("repair").path, cached);
        assert!(!cached.join("stale").exists());
        assert_eq!(find_cached_kit(&fx.cache, VER, darwin), Some(cached));
    }

    #[test]
    fn concurrent_add_kit_serializes_cleanly() {
        let fx = Fixture::new();
        let target = tgt("darwin-arm64");
        fx.publish(target);
        let final_dir = cached_kit_dir(&fx.cache, VER, target);
        fs::create_dir_all(&final_dir).expect("dir");
        fs::write(final_dir.join("stale"), b"partial").expect("stale");

        let cfg = Arc::new(fx.cfg(false));
        let handles = std::array::from_fn::<_, 4, _>(|_| {
            let c = Arc::clone(&cfg);
            thread::spawn(move || add_kit(&c, target).expect("add"))
        });
        let downloaded = handles
            .into_iter()
            .map(|h| h.join().expect("join"))
            .filter(|r| {
                assert_eq!(r.path, final_dir);
                matches!(r.status, InstallStatus::Downloaded { .. })
            })
            .count();
        assert_eq!(downloaded, 1);
        assert!(!final_dir.join("stale").exists());
        assert_eq!(find_cached_kit(&fx.cache, VER, target), Some(final_dir));
    }

    #[test]
    fn rejects_checksum_mismatch_and_unsafe_tar_entries() {
        let fx = Fixture::new();
        let arm = tgt("linux-arm64");
        let archive = fx.publish(arm);
        fx.sums(&archive, &"0".repeat(64));
        let err = add_kit(&fx.cfg(false), arm);
        assert!(matches!(err, Err(KitFetchError::ChecksumMismatch { .. })));
        assert!(!cached_kit_dir(&fx.cache, VER, arm).exists());

        let musl = tgt("linux-x64-musl");
        let cases: [(&str, EntryType, &[u8]); 5] = [
            ("link-kit/../../escape.txt", EntryType::Regular, b"pwn"),
            ("host/bin/lld", EntryType::Regular, b"unexpected"),
            ("link-kit/evil-link", EntryType::Symlink, b""),
            ("link-kit/evil-hardlink", EntryType::Link, b""),
            ("link-kit/link.args", EntryType::Regular, b"dup"),
        ];
        for (entry, kind, data) in cases {
            let case = Fixture::new();
            if entry.contains("..") {
                case.publish_raw(musl, entry, data);
            } else {
                case.publish_as(musl, musl, KIT_FORMAT, TEMPLATE_API, &[(entry, kind, data)]);
            }
            let res = add_kit(&case.cfg(false), musl);
            assert!(
                matches!(res, Err(KitFetchError::UnsafeArchiveEntry { .. })),
                "{entry}"
            );
            assert!(!cached_kit_dir(&case.cache, VER, musl).exists());
        }
    }
}
