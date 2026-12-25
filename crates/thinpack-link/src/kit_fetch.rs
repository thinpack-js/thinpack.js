//! Standalone link-kit discovery, download, SHA-256 verification, and cache management.
//!
//! Downloaded link kits are stored in a stable versioned directory under the Thinpack cache root:
//! `<cache_root>/kits/<version>/<triple>/`.
//!
//! Remote downloads shell out to the system `curl` (falling back to `wget` on Unix), preserving
//! inherited proxy and CA certificate environment variables (`HTTPS_PROXY`, `HTTP_PROXY`,
//! `ALL_PROXY`, `NO_PROXY`, `SSL_CERT_FILE`, etc.) without pulling heavy HTTP dependencies into
//! the CLI. Local `file://` mirrors are handled directly via `std::fs`.

use std::collections::HashSet;
use std::env;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use flate2::read::GzDecoder;
use sha2::{Digest as _, Sha256};
use tar::{Archive, EntryType};
use thinpack_pack::TEMPLATE_API;
use thiserror::Error;

use crate::{KitManifest, Target};

/// Full HTTPS documentation URL for cross-compiling and link-kit management.
pub const LINK_KIT_DOCS_URL: &str =
    "https://github.com/thinpack-js/thinpack.js/blob/main/docs/link-kit.md";

/// Default GitHub Releases base URL (version tag `v<version>` is appended).
pub const RELEASE_DOWNLOAD_BASE: &str =
    "https://github.com/thinpack-js/thinpack.js/releases/download";

/// Environment variable overriding the release download base URL.
pub const ENV_BASE_URL: &str = "THINPACK_BASE_URL";

/// Environment variable disabling automatic link-kit downloads.
pub const ENV_OFFLINE: &str = "THINPACK_OFFLINE";

/// Maximum accepted size of a `SHA256SUMS` manifest (1 MiB).
const MAX_CHECKSUMS_BYTES: u64 = 1024 * 1024;

/// Maximum accepted compressed size of a standalone link-kit archive (512 MiB).
const MAX_ARCHIVE_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum total uncompressed size extracted from a standalone link-kit archive (2 GiB).
const MAX_EXTRACTED_BYTES: u64 = 2 * 1024 * 1024 * 1024;

const KIT_TOP_DIR: &str = "link-kit";

/// Where an installed link kit was located on disk.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KitLocation {
    /// Bundled alongside the `thinpack` executable (`link-kit/` or `link-kits/<triple>/`).
    Bundled,
    /// Installed in the stable cache (`<cache_root>/kits/<version>/<triple>/`).
    Cached,
}

/// Details of an installed link kit discovered locally.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledKit {
    pub location: KitLocation,
    pub path: PathBuf,
}

/// Availability status for one supported target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TargetStatus {
    pub target: Target,
    pub is_host: bool,
    pub installed: Option<InstalledKit>,
}

/// Configuration for fetching and caching standalone link kits.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FetchConfig {
    pub cache_root: PathBuf,
    pub version: String,
    /// Optional override for the release download directory (`THINPACK_BASE_URL`).
    /// Accepts `https://`, `http://`, or `file://` URLs.
    pub base_url: Option<String>,
    /// When `true`, refuse network downloads (`--offline` or `THINPACK_OFFLINE=1`).
    pub offline: bool,
}

impl FetchConfig {
    /// Build a fetch configuration reading `THINPACK_BASE_URL` and `THINPACK_OFFLINE` from the
    /// process environment.
    #[must_use]
    pub fn from_env(cache_root: PathBuf, version: impl Into<String>, offline_flag: bool) -> Self {
        let base_url = env::var(ENV_BASE_URL)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        Self {
            cache_root,
            version: version.into(),
            base_url,
            offline: offline_flag || is_offline_env(),
        }
    }

    /// Resolve the release download base URL for this configuration.
    #[must_use]
    pub fn release_base_url(&self) -> String {
        release_base_url(&self.version, self.base_url.as_deref())
    }
}

/// Outcome of `add_kit`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InstallStatus {
    AlreadyCached,
    Downloaded { archive: String, bytes: u64 },
}

/// Result returned by [`add_kit`] and [`add_kit_with_reporter`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AddKitResult {
    pub path: PathBuf,
    pub status: InstallStatus,
}

/// Result returned by [`remove_kit`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RemoveKitResult {
    Removed(PathBuf),
    NotInstalled(PathBuf),
}

/// Progress notifications emitted during link-kit acquisition.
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

/// Failure while locating, downloading, verifying, extracting, or removing a link kit.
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

/// Return the canonical standalone link-kit release archive filename for `(version, target)`.
#[must_use]
pub fn kit_archive_name(version: &str, target: Target) -> String {
    let bare = bare_version(version);
    format!("thinpack-link-kit-{bare}-{}.tar.gz", target.triple)
}

/// Return the stable cache path `<cache_root>/kits/<version>/<triple>` for a target's link kit.
#[must_use]
pub fn cached_kit_dir(cache_root: &Path, version: &str, target: Target) -> PathBuf {
    cache_root
        .join("kits")
        .join(bare_version(version))
        .join(target.triple)
}

/// Resolve the base URL containing `SHA256SUMS` and `thinpack-link-kit-<version>-<triple>.tar.gz`.
#[must_use]
pub fn release_base_url(version: &str, base_url_override: Option<&str>) -> String {
    if let Some(custom) = base_url_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return custom.trim_end_matches('/').to_owned();
    }
    format!("{RELEASE_DOWNLOAD_BASE}/v{}", bare_version(version))
}

/// Return `true` when `THINPACK_OFFLINE` requests offline mode (`1`, `true`, `yes`, `on`).
#[must_use]
pub fn is_offline_env() -> bool {
    parse_offline_flag(env::var(ENV_OFFLINE).ok().as_deref())
}

/// Format an actionable missing-kit diagnostic pointing to `thinpack target add` and the HTTPS
/// link-kit documentation.
#[must_use]
pub fn missing_kit_diagnostic(
    target: Target,
    searched_path: Option<&Path>,
    offline: bool,
) -> String {
    let short = target.short_name();
    let prefix = searched_path.map_or_else(String::new, |path| format!("{}: ", path.display()));
    if offline {
        format!(
            "{prefix}link kit for {} ({short}) is not installed locally and offline mode is enabled.\n\
             Run `thinpack target add {short}` when online, or pass `--link-kit <dir>`.\n\
             See {LINK_KIT_DOCS_URL} for cross-compiling instructions.",
            target.triple
        )
    } else {
        format!(
            "{prefix}link kit for {} ({short}) is not installed locally.\n\
             Run `thinpack target add {short}` to download it, or pass `--link-kit <dir>`.\n\
             See {LINK_KIT_DOCS_URL} for cross-compiling instructions.",
            target.triple
        )
    }
}

/// Locate a valid cached link kit at `<cache_root>/kits/<version>/<triple>/`, if present.
#[must_use]
pub fn find_cached_kit(cache_root: &Path, version: &str, target: Target) -> Option<PathBuf> {
    let bare = bare_version(version);
    if !is_valid_version(bare) {
        return None;
    }
    let dir = cached_kit_dir(cache_root, bare, target);
    is_matching_kit_dir(&dir, target, bare).then_some(dir)
}

/// Locate an installed link kit for `target`, checking bundled directories beside `exe_dir` first
/// and then `<cache_root>/kits/<version>/<triple>/`.
#[must_use]
pub fn find_installed_kit(
    target: Target,
    cache_root: &Path,
    version: &str,
    exe_dir: Option<&Path>,
) -> Option<InstalledKit> {
    let bare = bare_version(version);
    if !is_valid_version(bare) {
        return None;
    }
    if let Some(dir) = exe_dir {
        let adjacent = dir.join(KIT_TOP_DIR);
        if is_matching_kit_dir(&adjacent, target, bare) {
            return Some(InstalledKit {
                location: KitLocation::Bundled,
                path: adjacent,
            });
        }
        let cross = dir.join("link-kits").join(target.triple);
        if is_matching_kit_dir(&cross, target, bare) {
            return Some(InstalledKit {
                location: KitLocation::Bundled,
                path: cross,
            });
        }
    }
    find_cached_kit(cache_root, bare, target).map(|path| InstalledKit {
        location: KitLocation::Cached,
        path,
    })
}

/// List every supported target together with whether a matching link kit is installed locally.
#[must_use]
pub fn list_targets(cache_root: &Path, version: &str, exe_dir: Option<&Path>) -> Vec<TargetStatus> {
    let host = Target::current();
    Target::ALL
        .into_iter()
        .map(|target| TargetStatus {
            target,
            is_host: host == Some(target),
            installed: find_installed_kit(target, cache_root, version, exe_dir),
        })
        .collect()
}

/// Return the cached link kit directory for `target`, downloading, SHA-256 verifying, and
/// atomically extracting it first if absent.
///
/// # Errors
///
/// Returns an error if offline mode prevents downloading a missing kit, if the download or
/// checksum verification fails, or if the archive is invalid or unsafe.
pub fn ensure_kit(config: &FetchConfig, target: Target) -> Result<PathBuf, KitFetchError> {
    ensure_kit_with_reporter(config, target, |_| {})
}

/// Same as [`ensure_kit`], invoking `on_event` on download and install milestones.
///
/// # Errors
///
/// Returns an error if offline mode prevents downloading a missing kit, if the download or
/// checksum verification fails, or if the archive is invalid or unsafe.
pub fn ensure_kit_with_reporter(
    config: &FetchConfig,
    target: Target,
    on_event: impl FnMut(FetchEvent<'_>),
) -> Result<PathBuf, KitFetchError> {
    add_kit_with_reporter(config, target, on_event).map(|result| result.path)
}

/// Download, SHA-256 verify, and install `target`'s standalone link kit into the cache (or report
/// that it is already cached).
///
/// # Errors
///
/// Returns an error if offline mode prevents downloading a missing kit, if the download or
/// checksum verification fails, or if the archive is invalid or unsafe.
pub fn add_kit(config: &FetchConfig, target: Target) -> Result<AddKitResult, KitFetchError> {
    add_kit_with_reporter(config, target, |_| {})
}

/// Same as [`add_kit`], invoking `on_event` on download and install milestones.
///
/// # Errors
///
/// Returns an error if offline mode prevents downloading a missing kit, if the download or
/// checksum verification fails, or if the archive is invalid or unsafe.
pub fn add_kit_with_reporter(
    config: &FetchConfig,
    target: Target,
    on_event: impl FnMut(FetchEvent<'_>),
) -> Result<AddKitResult, KitFetchError> {
    let bare = bare_version(&config.version);
    if !is_valid_version(bare) {
        return Err(KitFetchError::InvalidVersion {
            version: config.version.clone(),
        });
    }

    if let Some(existing) = find_cached_kit(&config.cache_root, bare, target) {
        return Ok(AddKitResult {
            path: existing,
            status: InstallStatus::AlreadyCached,
        });
    }

    if config.offline {
        let expected_path = cached_kit_dir(&config.cache_root, bare, target);
        return Err(KitFetchError::Offline {
            target,
            message: missing_kit_diagnostic(target, Some(&expected_path), true),
        });
    }

    let kits_root = config.cache_root.join("kits");
    let version_dir = kits_root.join(bare);
    for directory in [
        config.cache_root.as_path(),
        kits_root.as_path(),
        version_dir.as_path(),
    ] {
        thinpack_secure_fs::prepare_private_directory(directory, true).map_err(|error| {
            KitFetchError::Io {
                path: directory.to_path_buf(),
                message: error.to_string(),
            }
        })?;
    }

    let _lock = acquire_target_lock(&version_dir, target)?;
    if let Some(existing) = find_cached_kit(&config.cache_root, bare, target) {
        return Ok(AddKitResult {
            path: existing,
            status: InstallStatus::AlreadyCached,
        });
    }

    download_and_install_kit(config, &version_dir, target, bare, on_event)
}

fn download_and_install_kit(
    config: &FetchConfig,
    version_dir: &Path,
    target: Target,
    bare: &str,
    mut on_event: impl FnMut(FetchEvent<'_>),
) -> Result<AddKitResult, KitFetchError> {
    let archive_name = kit_archive_name(bare, target);
    let release_url = config.release_base_url();
    let sums_url = format!("{release_url}/SHA256SUMS");
    let archive_url = format!("{release_url}/{archive_name}");
    let user_agent = format!("thinpack/{bare}");

    // Stage inside `version_dir` so final `fs::rename` is guaranteed to be same-filesystem atomic.
    let staging = tempfile::tempdir_in(version_dir).map_err(|error| KitFetchError::Io {
        path: version_dir.to_path_buf(),
        message: error.to_string(),
    })?;

    let sums_path = staging.path().join("SHA256SUMS");
    download_to_file(&sums_url, &sums_path, MAX_CHECKSUMS_BYTES, &user_agent)?;
    let sums_text = fs::read_to_string(&sums_path).map_err(|error| KitFetchError::Io {
        path: sums_path.clone(),
        message: error.to_string(),
    })?;
    let expected_sha256 = parse_sha256sums_entry(&sums_text, &archive_name)?;

    on_event(FetchEvent::Downloading {
        target,
        archive: &archive_name,
    });

    let archive_path = staging.path().join(&archive_name);
    let bytes = download_to_file(&archive_url, &archive_path, MAX_ARCHIVE_BYTES, &user_agent)?;

    let actual_sha256 = sha256_file(&archive_path)?;
    if actual_sha256 != expected_sha256 {
        return Err(KitFetchError::ChecksumMismatch {
            archive: archive_name,
            expected: expected_sha256,
            actual: actual_sha256,
        });
    }

    let extracted = staging.path().join("kit");
    create_private_dir(&extracted)?;
    extract_verified_kit(&archive_path, &archive_name, &extracted, target, bare)?;

    let final_dir = cached_kit_dir(&config.cache_root, bare, target);
    publish_staged_kit(&extracted, &final_dir, &config.cache_root, bare, target)?;

    on_event(FetchEvent::Installed {
        target,
        archive: &archive_name,
        bytes,
        path: &final_dir,
    });

    Ok(AddKitResult {
        path: final_dir,
        status: InstallStatus::Downloaded {
            archive: archive_name,
            bytes,
        },
    })
}

/// Remove a cached link kit at `<cache_root>/kits/<version>/<triple>/`.
///
/// # Errors
///
/// Returns an error if `version` is invalid, if the target path is a symlink or non-directory, or
/// if removal fails.
pub fn remove_kit(
    cache_root: &Path,
    version: &str,
    target: Target,
) -> Result<RemoveKitResult, KitFetchError> {
    let bare = bare_version(version);
    if !is_valid_version(bare) {
        return Err(KitFetchError::InvalidVersion {
            version: version.to_owned(),
        });
    }
    let dir = cached_kit_dir(cache_root, bare, target);
    let metadata = match fs::symlink_metadata(&dir) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RemoveKitResult::NotInstalled(dir));
        }
        Err(error) => {
            return Err(KitFetchError::Io {
                path: dir,
                message: error.to_string(),
            });
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(KitFetchError::Io {
            path: dir,
            message: "refusing to remove non-directory or symlink kit path".to_owned(),
        });
    }
    let _lock = dir
        .parent()
        .map(|parent| acquire_target_lock(parent, target))
        .transpose()?;
    match fs::symlink_metadata(&dir) {
        Ok(current) if current.file_type().is_symlink() || !current.is_dir() => {
            return Err(KitFetchError::Io {
                path: dir,
                message: "refusing to remove non-directory or symlink kit path".to_owned(),
            });
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RemoveKitResult::NotInstalled(dir));
        }
        Err(error) => {
            return Err(KitFetchError::Io {
                path: dir,
                message: error.to_string(),
            });
        }
    }
    match retry_windows_io(|| fs::remove_dir_all(&dir)) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RemoveKitResult::NotInstalled(dir));
        }
        Err(error) => {
            return Err(KitFetchError::Io {
                path: dir,
                message: error.to_string(),
            });
        }
    }
    Ok(RemoveKitResult::Removed(dir))
}

fn bare_version(version: &str) -> &str {
    let trimmed = version.trim();
    trimmed.strip_prefix('v').unwrap_or(trimmed)
}

fn is_valid_version(version: &str) -> bool {
    !version.is_empty()
        && !version.starts_with('.')
        && !version.contains("..")
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+'))
}

fn parse_offline_flag(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

fn is_matching_kit_dir(dir: &Path, target: Target, bare_version: &str) -> bool {
    let Ok(metadata) = fs::symlink_metadata(dir) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return false;
    }
    if !dir.join("link.args").is_file() {
        return false;
    }
    let Ok(manifest) = KitManifest::load(&dir.join("kit.json")) else {
        return false;
    };
    manifest
        .validate(target, None, bare_version, TEMPLATE_API)
        .is_ok()
}

fn acquire_target_lock(version_dir: &Path, target: Target) -> Result<File, KitFetchError> {
    let lock_path = version_dir.join(format!(".{}.lock", target.triple));
    if let Ok(metadata) = fs::symlink_metadata(&lock_path)
        && metadata.file_type().is_symlink()
    {
        return Err(KitFetchError::Io {
            path: lock_path,
            message: "refusing to lock symlink path".to_owned(),
        });
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        options.mode(0o600);
    }
    let lock = options
        .open(&lock_path)
        .map_err(|error| KitFetchError::Io {
            path: lock_path.clone(),
            message: error.to_string(),
        })?;
    lock.lock().map_err(|error| KitFetchError::Io {
        path: lock_path,
        message: error.to_string(),
    })?;
    Ok(lock)
}

#[cfg(windows)]
fn retry_windows_io<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    const MAX_ATTEMPTS: u32 = 5;
    let mut attempt = 0;
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(error)
                if error.kind() == io::ErrorKind::PermissionDenied
                    && attempt + 1 < MAX_ATTEMPTS =>
            {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(50 * u64::from(attempt)));
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(not(windows))]
fn retry_windows_io<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    op()
}

fn create_private_dir(path: &Path) -> Result<(), KitFetchError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;

        fs::DirBuilder::new()
            .mode(0o700)
            .create(path)
            .map_err(|error| KitFetchError::Io {
                path: path.to_path_buf(),
                message: error.to_string(),
            })
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path).map_err(|error| KitFetchError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })
    }
}

fn publish_staged_kit(
    staged: &Path,
    final_dir: &Path,
    cache_root: &Path,
    bare_version: &str,
    target: Target,
) -> Result<(), KitFetchError> {
    match retry_windows_io(|| fs::rename(staged, final_dir)) {
        Ok(()) => Ok(()),
        Err(first_error) => {
            if find_cached_kit(cache_root, bare_version, target).is_some() {
                return Ok(());
            }
            if let Ok(metadata) = fs::symlink_metadata(final_dir) {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(KitFetchError::Io {
                        path: final_dir.to_path_buf(),
                        message: "existing kit cache path is not a regular directory".to_owned(),
                    });
                }
                match retry_windows_io(|| fs::remove_dir_all(final_dir)) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(KitFetchError::Io {
                            path: final_dir.to_path_buf(),
                            message: error.to_string(),
                        });
                    }
                }
                return match retry_windows_io(|| fs::rename(staged, final_dir)) {
                    Ok(()) => Ok(()),
                    Err(error) => {
                        if find_cached_kit(cache_root, bare_version, target).is_some() {
                            return Ok(());
                        }
                        Err(KitFetchError::Io {
                            path: final_dir.to_path_buf(),
                            message: error.to_string(),
                        })
                    }
                };
            }
            Err(KitFetchError::Io {
                path: final_dir.to_path_buf(),
                message: first_error.to_string(),
            })
        }
    }
}

fn parse_sha256sums_entry(contents: &str, archive: &str) -> Result<String, KitFetchError> {
    for raw_line in contents.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        let Some((digest, name)) = line.split_once("  ").or_else(|| line.split_once(" *")) else {
            continue;
        };
        if name == archive
            && digest.len() == 64
            && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Ok(digest.to_ascii_lowercase());
        }
    }
    Err(KitFetchError::MissingChecksum {
        archive: archive.to_owned(),
    })
}

fn download_to_file(
    url: &str,
    dest: &Path,
    max_bytes: u64,
    user_agent: &str,
) -> Result<u64, KitFetchError> {
    if url.starts_with("file://") {
        let source = file_url_to_path(url)?;
        return copy_bounded(&source, dest, max_bytes, url);
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        download_http(url, dest, user_agent)?;
        let size = fs::metadata(dest)
            .map_err(|error| KitFetchError::Io {
                path: dest.to_path_buf(),
                message: error.to_string(),
            })?
            .len();
        if size > max_bytes {
            let _ = fs::remove_file(dest);
            return Err(KitFetchError::DownloadFailed {
                url: url.to_owned(),
                message: format!("response exceeded {max_bytes} bytes ({size} bytes)"),
            });
        }
        return Ok(size);
    }
    Err(KitFetchError::UnsupportedUrl {
        url: url.to_owned(),
    })
}

fn copy_bounded(
    source: &Path,
    dest: &Path,
    max_bytes: u64,
    url: &str,
) -> Result<u64, KitFetchError> {
    let input = File::open(source).map_err(|error| KitFetchError::DownloadFailed {
        url: url.to_owned(),
        message: error.to_string(),
    })?;
    let mut output = File::create(dest).map_err(|error| KitFetchError::Io {
        path: dest.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut limited = input.take(max_bytes.saturating_add(1));
    let copied = io::copy(&mut limited, &mut output).map_err(|error| KitFetchError::Io {
        path: dest.to_path_buf(),
        message: error.to_string(),
    })?;
    if copied > max_bytes {
        let _ = fs::remove_file(dest);
        return Err(KitFetchError::DownloadFailed {
            url: url.to_owned(),
            message: format!("response exceeded {max_bytes} bytes"),
        });
    }
    output.flush().map_err(|error| KitFetchError::Io {
        path: dest.to_path_buf(),
        message: error.to_string(),
    })?;
    Ok(copied)
}

fn build_curl_args(url: &str, dest: &Path, user_agent: &str) -> Vec<OsString> {
    let proto = if url.starts_with("https://") {
        "=https"
    } else {
        "=http,https"
    };
    vec![
        OsString::from("--fail"),
        OsString::from("--silent"),
        OsString::from("--show-error"),
        OsString::from("--location"),
        OsString::from("--retry"),
        OsString::from("3"),
        OsString::from("--connect-timeout"),
        OsString::from("30"),
        OsString::from("--speed-time"),
        OsString::from("30"),
        OsString::from("--speed-limit"),
        OsString::from("1"),
        OsString::from("--proto"),
        OsString::from(proto),
        OsString::from("--proto-redir"),
        OsString::from(proto),
        OsString::from("--user-agent"),
        OsString::from(user_agent),
        OsString::from("--output"),
        dest.as_os_str().to_owned(),
        OsString::from("--"),
        OsString::from(url),
    ]
}

fn build_wget_args(url: &str, dest: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-q"),
        OsString::from("-T"),
        OsString::from("30"),
        OsString::from("-O"),
        dest.as_os_str().to_owned(),
        OsString::from("--"),
        OsString::from(url),
    ]
}

fn download_http(url: &str, dest: &Path, user_agent: &str) -> Result<(), KitFetchError> {
    let curl_args = build_curl_args(url, dest, user_agent);
    match Command::new("curl").args(&curl_args).output() {
        Ok(output) => {
            if output.status.success() {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let message = if stderr.is_empty() {
                format!("curl exited with {}", output.status)
            } else {
                stderr
            };
            return Err(KitFetchError::DownloadFailed {
                url: url.to_owned(),
                message,
            });
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(KitFetchError::DownloadFailed {
                url: url.to_owned(),
                message: format!("failed to run curl: {error}"),
            });
        }
    }

    let wget_args = build_wget_args(url, dest);
    match Command::new("wget").args(&wget_args).output() {
        Ok(output) => {
            if output.status.success() {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            let message = if stderr.is_empty() {
                format!("wget exited with {}", output.status)
            } else {
                stderr
            };
            Err(KitFetchError::DownloadFailed {
                url: url.to_owned(),
                message,
            })
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(KitFetchError::MissingDownloader)
        }
        Err(error) => Err(KitFetchError::DownloadFailed {
            url: url.to_owned(),
            message: format!("failed to run wget: {error}"),
        }),
    }
}

fn file_url_to_path(url: &str) -> Result<PathBuf, KitFetchError> {
    let Some(rest) = url.strip_prefix("file://") else {
        return Err(KitFetchError::UnsupportedUrl {
            url: url.to_owned(),
        });
    };
    let raw = rest.strip_prefix("localhost").unwrap_or(rest);
    if !raw.starts_with('/') {
        return Err(KitFetchError::UnsupportedUrl {
            url: url.to_owned(),
        });
    }
    let decoded = percent_decode(raw).ok_or_else(|| KitFetchError::UnsupportedUrl {
        url: url.to_owned(),
    })?;
    #[cfg(windows)]
    let decoded = {
        let bytes = decoded.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            decoded[1..].to_owned()
        } else {
            decoded
        }
    };
    if decoded.is_empty() {
        return Err(KitFetchError::UnsupportedUrl {
            url: url.to_owned(),
        });
    }
    Ok(PathBuf::from(decoded))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            let decoded = (hi << 4) | lo;
            if decoded == 0 {
                return None;
            }
            out.push(decoded);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn sha256_file(path: &Path) -> Result<String, KitFetchError> {
    let mut file = File::open(path).map_err(|error| KitFetchError::Io {
        path: path.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let count = file.read(&mut buffer).map_err(|error| KitFetchError::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        })?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(format_hex(&hasher.finalize()))
}

fn format_hex(bytes: &[u8]) -> String {
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn extract_verified_kit(
    archive_path: &Path,
    archive_name: &str,
    dest: &Path,
    target: Target,
    bare_version: &str,
) -> Result<(), KitFetchError> {
    let file = File::open(archive_path).map_err(|error| KitFetchError::Io {
        path: archive_path.to_path_buf(),
        message: error.to_string(),
    })?;
    let mut tar = Archive::new(GzDecoder::new(file));
    let entries = tar.entries().map_err(|error| KitFetchError::InvalidKit {
        archive: archive_name.to_owned(),
        message: format!("cannot read tar archive: {error}"),
    })?;

    let mut total_bytes = 0u64;
    let mut extracted_files = 0usize;

    for entry in entries {
        let entry = entry.map_err(|error| KitFetchError::InvalidKit {
            archive: archive_name.to_owned(),
            message: format!("corrupt tar entry: {error}"),
        })?;
        let entry_type = entry.header().entry_type();
        let raw_path = entry.path().map_err(|error| KitFetchError::InvalidKit {
            archive: archive_name.to_owned(),
            message: format!("invalid tar entry path: {error}"),
        })?;
        let display_path = raw_path.to_string_lossy().into_owned();

        if !matches!(entry_type, EntryType::Regular | EntryType::Directory) {
            return Err(KitFetchError::UnsafeArchiveEntry {
                archive: archive_name.to_owned(),
                entry: display_path,
                reason: format!("unsupported entry type {entry_type:?}"),
            });
        }

        let Some(path_str) = raw_path.to_str() else {
            return Err(KitFetchError::UnsafeArchiveEntry {
                archive: archive_name.to_owned(),
                entry: display_path,
                reason: "entry path is not valid UTF-8".to_owned(),
            });
        };
        let relative = validate_kit_entry_path(path_str, archive_name, entry_type)?;
        let Some(relative) = relative else {
            continue;
        };

        let out_path = dest.join(&relative);
        if entry_type == EntryType::Directory {
            fs::create_dir_all(&out_path).map_err(|error| KitFetchError::Io {
                path: out_path,
                message: error.to_string(),
            })?;
            continue;
        }

        let written = extract_regular_entry(
            entry,
            &out_path,
            archive_name,
            &display_path,
            MAX_EXTRACTED_BYTES.saturating_sub(total_bytes),
        )?;
        total_bytes = total_bytes.saturating_add(written);
        extracted_files += 1;
    }

    if extracted_files == 0 {
        return Err(KitFetchError::InvalidKit {
            archive: archive_name.to_owned(),
            message: "archive contains no files".to_owned(),
        });
    }

    verify_extracted_kit_contents(dest, archive_name, target, bare_version)
}

fn extract_regular_entry<R: io::Read>(
    entry: R,
    out_path: &Path,
    archive_name: &str,
    display_path: &str,
    remaining_bytes: u64,
) -> Result<u64, KitFetchError> {
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent).map_err(|error| KitFetchError::Io {
            path: parent.to_path_buf(),
            message: error.to_string(),
        })?;
    }

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;

        options.mode(0o644);
    }
    let mut output = options.open(out_path).map_err(|error| {
        if error.kind() == io::ErrorKind::AlreadyExists {
            KitFetchError::UnsafeArchiveEntry {
                archive: archive_name.to_owned(),
                entry: display_path.to_owned(),
                reason: "duplicate archive entry".to_owned(),
            }
        } else {
            KitFetchError::Io {
                path: out_path.to_path_buf(),
                message: error.to_string(),
            }
        }
    })?;

    let mut limited = entry.take(remaining_bytes.saturating_add(1));
    let written = io::copy(&mut limited, &mut output).map_err(|error| KitFetchError::Io {
        path: out_path.to_path_buf(),
        message: error.to_string(),
    })?;
    if written > remaining_bytes {
        return Err(KitFetchError::UnsafeArchiveEntry {
            archive: archive_name.to_owned(),
            entry: display_path.to_owned(),
            reason: format!("archive exceeds maximum extracted size ({MAX_EXTRACTED_BYTES} B)"),
        });
    }
    output.flush().map_err(|error| KitFetchError::Io {
        path: out_path.to_path_buf(),
        message: error.to_string(),
    })?;
    Ok(written)
}

fn validate_kit_entry_path(
    path_str: &str,
    archive_name: &str,
    entry_type: EntryType,
) -> Result<Option<PathBuf>, KitFetchError> {
    if path_str.is_empty() || path_str.contains('\\') || path_str.contains('\0') {
        return Err(KitFetchError::UnsafeArchiveEntry {
            archive: archive_name.to_owned(),
            entry: path_str.to_owned(),
            reason: "path contains invalid separator or NUL byte".to_owned(),
        });
    }
    let mut parts = Vec::new();
    for component in Path::new(path_str).components() {
        match component {
            Component::Normal(part) => parts.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(KitFetchError::UnsafeArchiveEntry {
                    archive: archive_name.to_owned(),
                    entry: path_str.to_owned(),
                    reason: "path escapes archive root".to_owned(),
                });
            }
        }
    }
    let Some((first, rest)) = parts.split_first() else {
        if entry_type == EntryType::Directory {
            return Ok(None);
        }
        return Err(KitFetchError::UnsafeArchiveEntry {
            archive: archive_name.to_owned(),
            entry: path_str.to_owned(),
            reason: "empty entry path".to_owned(),
        });
    };
    if *first != KIT_TOP_DIR {
        return Err(KitFetchError::UnsafeArchiveEntry {
            archive: archive_name.to_owned(),
            entry: path_str.to_owned(),
            reason: format!("expected entries under `{KIT_TOP_DIR}/`"),
        });
    }
    if rest.is_empty() {
        if entry_type == EntryType::Directory {
            return Ok(None);
        }
        return Err(KitFetchError::UnsafeArchiveEntry {
            archive: archive_name.to_owned(),
            entry: path_str.to_owned(),
            reason: format!("`{KIT_TOP_DIR}` must be a directory"),
        });
    }
    let mut relative = PathBuf::new();
    for part in rest {
        relative.push(part);
    }
    Ok(Some(relative))
}

fn verify_extracted_kit_contents(
    kit_dir: &Path,
    archive_name: &str,
    target: Target,
    bare_version: &str,
) -> Result<(), KitFetchError> {
    let manifest_path = kit_dir.join("kit.json");
    let manifest =
        KitManifest::load(&manifest_path).map_err(|error| KitFetchError::InvalidKit {
            archive: archive_name.to_owned(),
            message: error.to_string(),
        })?;
    manifest
        .validate(target, None, bare_version, TEMPLATE_API)
        .map_err(|error| KitFetchError::InvalidKit {
            archive: archive_name.to_owned(),
            message: error.to_string(),
        })?;
    if !kit_dir.join("link.args").is_file() {
        return Err(KitFetchError::InvalidKit {
            archive: archive_name.to_owned(),
            message: "missing link.args".to_owned(),
        });
    }

    let sums_path = kit_dir.join("SHA256SUMS");
    let sums_bytes = fs::read(&sums_path).map_err(|error| KitFetchError::InvalidKit {
        archive: archive_name.to_owned(),
        message: format!("missing or unreadable kit SHA256SUMS: {error}"),
    })?;
    verify_kit_sha256sums(kit_dir, archive_name, &sums_bytes)?;

    let expected_id = format_hex(&Sha256::digest(&sums_bytes));
    if manifest.id != expected_id {
        return Err(KitFetchError::InvalidKit {
            archive: archive_name.to_owned(),
            message: format!(
                "kit.json id ({}) does not match SHA256SUMS digest ({expected_id})",
                manifest.id
            ),
        });
    }
    Ok(())
}

fn verify_kit_sha256sums(
    kit_dir: &Path,
    archive_name: &str,
    sums_bytes: &[u8],
) -> Result<(), KitFetchError> {
    let sums_text = std::str::from_utf8(sums_bytes).map_err(|error| KitFetchError::InvalidKit {
        archive: archive_name.to_owned(),
        message: format!("kit SHA256SUMS is not UTF-8: {error}"),
    })?;

    let mut seen = HashSet::new();
    for line in sums_text.lines() {
        let Some((expected, relative)) = line.split_once("  ") else {
            return Err(KitFetchError::InvalidKit {
                archive: archive_name.to_owned(),
                message: format!("malformed kit SHA256SUMS entry: {line:?}"),
            });
        };
        if expected.len() != 64
            || !expected
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        {
            return Err(KitFetchError::InvalidKit {
                archive: archive_name.to_owned(),
                message: format!("invalid digest in kit SHA256SUMS: {line:?}"),
            });
        }
        let rel_path = Path::new(relative);
        if relative.is_empty()
            || relative.contains('\\')
            || rel_path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(KitFetchError::InvalidKit {
                archive: archive_name.to_owned(),
                message: format!("invalid path in kit SHA256SUMS: {relative:?}"),
            });
        }
        if !seen.insert(relative) {
            return Err(KitFetchError::InvalidKit {
                archive: archive_name.to_owned(),
                message: format!("duplicate entry in kit SHA256SUMS: {relative}"),
            });
        }
        let actual = sha256_file(&kit_dir.join(rel_path))?;
        if actual != expected {
            return Err(KitFetchError::InvalidKit {
                archive: archive_name.to_owned(),
                message: format!("kit file {relative} checksum mismatch"),
            });
        }
    }
    if seen.is_empty() {
        return Err(KitFetchError::InvalidKit {
            archive: archive_name.to_owned(),
            message: "kit SHA256SUMS has no entries".to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fmt::Write as _;
    use std::fs::{self, File};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::thread;

    use flate2::Compression;
    use flate2::write::GzEncoder;
    use sha2::{Digest as _, Sha256};
    use tar::{Builder, EntryType, Header};
    use tempfile::TempDir;
    use thinpack_pack::TEMPLATE_API;

    use crate::{KIT_FORMAT, Target};

    use super::{
        FetchConfig, FetchEvent, InstallStatus, KitFetchError, KitLocation, LINK_KIT_DOCS_URL,
        RemoveKitResult, add_kit, add_kit_with_reporter, build_curl_args, build_wget_args,
        cached_kit_dir, ensure_kit, file_url_to_path, find_cached_kit, find_installed_kit,
        format_hex, kit_archive_name, list_targets, missing_kit_diagnostic, parse_offline_flag,
        parse_sha256sums_entry, release_base_url, remove_kit, sha256_file,
    };

    fn abi_for(target: Target) -> &'static str {
        match target.platform {
            crate::Platform::Gnu => "glibc-2.17",
            crate::Platform::Musl => "musl-static",
            crate::Platform::Darwin => "darwin",
            crate::Platform::GnuPe => "gnu-pe-ucrt",
        }
    }

    fn write_kit_tarball(
        dest: &Path,
        target: Target,
        version: &str,
        extra_entries: &[(&str, EntryType, &[u8])],
    ) {
        write_kit_tarball_with_meta(
            dest,
            target,
            version,
            KIT_FORMAT,
            TEMPLATE_API,
            extra_entries,
        );
    }

    fn write_kit_tarball_with_meta(
        dest: &Path,
        target: Target,
        version: &str,
        format: u32,
        template_api: &str,
        extra_entries: &[(&str, EntryType, &[u8])],
    ) {
        let link_args = b"-pie\ninputs/a.o\n";
        let obj_bytes = b"fake-object-bytes";
        let args_sha = format_hex(&Sha256::digest(link_args));
        let obj_sha = format_hex(&Sha256::digest(obj_bytes));
        let sums = format!("{obj_sha}  inputs/a.o\n{args_sha}  link.args\n");
        let id = format_hex(&Sha256::digest(sums.as_bytes()));
        let manifest = format!(
            r#"{{"format":{format},"target":"{}","abi":"{}","backend":"quickjs","version":"{version}","template_api":"{template_api}","id":"{id}","modules":["fs"],"linker":"lld"}}"#,
            target.triple,
            abi_for(target)
        );

        let encoder = GzEncoder::new(
            File::create(dest).expect("create tar.gz"),
            Compression::fast(),
        );
        let mut tar = Builder::new(encoder);

        let files: [(&str, &[u8]); 4] = [
            ("link-kit/SHA256SUMS", sums.as_bytes()),
            ("link-kit/inputs/a.o", obj_bytes),
            ("link-kit/kit.json", manifest.as_bytes()),
            ("link-kit/link.args", link_args),
        ];
        for (path, data) in files {
            append_regular(&mut tar, path, data);
        }
        for (path, entry_type, data) in extra_entries {
            let mut header = Header::new_ustar();
            header.set_entry_type(*entry_type);
            header.set_mode(0o644);
            header.set_size(if *entry_type == EntryType::Regular {
                data.len() as u64
            } else {
                0
            });
            if *entry_type == EntryType::Symlink || *entry_type == EntryType::Link {
                header
                    .set_link_name("kit.json")
                    .expect("set tar link target");
            }
            header.set_cksum();
            tar.append_data(&mut header, path, *data)
                .expect("append extra tar entry");
        }

        tar.into_inner()
            .expect("finish tar")
            .finish()
            .expect("finish gzip");
    }

    fn append_regular<W: std::io::Write>(tar: &mut Builder<W>, path: &str, data: &[u8]) {
        let mut header = Header::new_ustar();
        header.set_entry_type(EntryType::Regular);
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, path, data)
            .expect("append tar entry");
    }

    fn write_mirror_with_kit(mirror: &Path, target: Target, version: &str) -> String {
        let archive = kit_archive_name(version, target);
        let archive_path = mirror.join(&archive);
        write_kit_tarball(&archive_path, target, version, &[]);
        let digest = sha256_file(&archive_path).expect("hash archive");
        let sums_path = mirror.join("SHA256SUMS");
        let mut existing = fs::read_to_string(&sums_path).unwrap_or_default();
        let _ = writeln!(existing, "{digest}  {archive}");
        fs::write(&sums_path, existing).expect("write SHA256SUMS");
        archive
    }

    fn file_url(dir: &Path) -> String {
        let text = dir.to_string_lossy().replace('\\', "/");
        if text.starts_with('/') {
            format!("file://{text}")
        } else {
            format!("file:///{text}")
        }
    }

    #[test]
    fn archive_names_cache_paths_and_base_urls_follow_contract() {
        let darwin = Target::parse("darwin-arm64").expect("darwin-arm64");
        let windows = Target::parse("windows-x64").expect("windows-x64");

        assert_eq!(
            kit_archive_name("0.8.11", darwin),
            "thinpack-link-kit-0.8.11-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            kit_archive_name("v0.8.11", windows),
            "thinpack-link-kit-0.8.11-x86_64-pc-windows-gnullvm.tar.gz"
        );
        assert_eq!(
            cached_kit_dir(Path::new("/cache"), "0.8.11", darwin),
            PathBuf::from("/cache/kits/0.8.11/aarch64-apple-darwin")
        );
        assert_eq!(
            cached_kit_dir(Path::new("/cache"), "v0.8.11", windows),
            PathBuf::from("/cache/kits/0.8.11/x86_64-pc-windows-gnullvm")
        );
        assert_eq!(
            release_base_url("0.8.11", None),
            "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11"
        );
        assert_eq!(
            release_base_url("0.8.11", Some("https://mirror.example.com/v0.8.11/")),
            "https://mirror.example.com/v0.8.11"
        );
    }

    #[test]
    fn offline_flag_parsing_and_missing_kit_diagnostic_use_https_docs_url() {
        for truthy in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(parse_offline_flag(Some(truthy)), "{truthy}");
        }
        for falsy in [None, Some(""), Some("0"), Some("false"), Some("no")] {
            assert!(!parse_offline_flag(falsy), "{falsy:?}");
        }

        let darwin = Target::parse("macos-arm64").expect("macos-arm64");
        let offline_msg = missing_kit_diagnostic(darwin, None, true);
        assert!(
            offline_msg.contains("aarch64-apple-darwin"),
            "{offline_msg}"
        );
        assert!(
            offline_msg.contains("thinpack target add darwin-arm64"),
            "{offline_msg}"
        );
        assert!(offline_msg.contains(LINK_KIT_DOCS_URL), "{offline_msg}");
        assert!(
            !offline_msg.contains("See docs/link-kit.md"),
            "must not reference nonexistent local docs path: {offline_msg}"
        );

        let online_msg = missing_kit_diagnostic(darwin, Some(Path::new("/tmp/kit")), false);
        assert!(online_msg.starts_with("/tmp/kit: "), "{online_msg}");
        assert!(
            online_msg.contains("thinpack target add darwin-arm64"),
            "{online_msg}"
        );
        assert!(online_msg.contains(LINK_KIT_DOCS_URL), "{online_msg}");
    }

    #[test]
    fn add_ensure_and_remove_kit_lifecycle_over_file_mirror() {
        let scratch = TempDir::new().expect("tempdir");
        let mirror = scratch.path().join("mirror");
        let cache = scratch.path().join("cache");
        fs::create_dir_all(&mirror).expect("create mirror");

        let darwin = Target::parse("darwin-arm64").expect("darwin-arm64");
        let windows = Target::parse("windows-x64").expect("windows-x64");
        let version = "0.8.11";
        let archive = write_mirror_with_kit(&mirror, darwin, version);

        let config = FetchConfig {
            cache_root: cache.clone(),
            version: version.to_owned(),
            base_url: Some(file_url(&mirror)),
            offline: false,
        };

        assert_eq!(find_cached_kit(&cache, version, darwin), None);

        let mut events = Vec::new();
        let added = add_kit_with_reporter(&config, darwin, |event| match event {
            FetchEvent::Downloading { target, archive } => {
                events.push(format!("download:{}:{archive}", target.triple));
            }
            FetchEvent::Installed {
                target, archive, ..
            } => {
                events.push(format!("installed:{}:{archive}", target.triple));
            }
        })
        .expect("add darwin kit");

        let expected_path = cached_kit_dir(&cache, version, darwin);
        assert_eq!(added.path, expected_path);
        assert!(
            matches!(
                added.status,
                InstallStatus::Downloaded {
                    archive: ref name,
                    bytes
                } if name == &archive && bytes > 0
            ),
            "{added:?}"
        );
        assert_eq!(
            events,
            vec![
                format!("download:aarch64-apple-darwin:{archive}"),
                format!("installed:aarch64-apple-darwin:{archive}"),
            ]
        );
        assert!(expected_path.join("kit.json").is_file());
        assert!(expected_path.join("link.args").is_file());
        assert!(expected_path.join("inputs/a.o").is_file());

        // Second call hits cache without downloading again, even when offline.
        let offline_config = FetchConfig {
            offline: true,
            ..config
        };
        let second = add_kit(&offline_config, darwin).expect("already cached");
        assert_eq!(second.status, InstallStatus::AlreadyCached);
        assert_eq!(
            ensure_kit(&offline_config, darwin).expect("ensure cached"),
            expected_path
        );

        // Missing target in offline mode fails with actionable error.
        let err = ensure_kit(&offline_config, windows).expect_err("offline missing kit must fail");
        assert!(matches!(err, KitFetchError::Offline { target, .. } if target == windows));
        let rendered = err.to_string();
        assert!(
            rendered.contains("thinpack target add windows-x64"),
            "{rendered}"
        );
        assert!(rendered.contains(LINK_KIT_DOCS_URL), "{rendered}");

        // Remove installed kit and verify idempotency.
        assert_eq!(
            remove_kit(&cache, version, darwin).expect("remove darwin kit"),
            RemoveKitResult::Removed(expected_path.clone())
        );
        assert_eq!(find_cached_kit(&cache, version, darwin), None);
        assert_eq!(
            remove_kit(&cache, version, darwin).expect("remove absent kit"),
            RemoveKitResult::NotInstalled(expected_path)
        );
    }

    #[test]
    fn list_targets_reports_bundled_cached_and_missing_kits() {
        let scratch = TempDir::new().expect("tempdir");
        let mirror = scratch.path().join("mirror");
        let cache = scratch.path().join("cache");
        fs::create_dir_all(&mirror).expect("create mirror");

        let darwin = Target::parse("darwin-arm64").expect("darwin-arm64");
        let windows = Target::parse("windows-x64").expect("windows-x64");
        let version = "0.8.11";
        write_mirror_with_kit(&mirror, darwin, version);

        let config = FetchConfig {
            cache_root: cache.clone(),
            version: version.to_owned(),
            base_url: Some(file_url(&mirror)),
            offline: false,
        };
        add_kit(&config, darwin).expect("install darwin kit");

        let exe_dir = scratch.path().join("exe");
        let bundled = exe_dir.join("link-kit");
        fs::create_dir_all(&bundled).expect("create bundled dir");
        fs::write(bundled.join("link.args"), "-pie\n").expect("write link.args");
        fs::write(
            bundled.join("kit.json"),
            format!(
                r#"{{"format":{KIT_FORMAT},"target":"x86_64-unknown-linux-gnu","abi":"glibc-2.17","backend":"quickjs","version":"{version}","template_api":"{TEMPLATE_API}","id":"{}","modules":["fs"],"linker":"lld"}}"#,
                "a".repeat(64)
            ),
        )
        .expect("write bundled kit.json");

        let statuses = list_targets(&cache, version, Some(&exe_dir));
        assert_eq!(statuses.len(), Target::ALL.len());
        let linux_status = statuses
            .iter()
            .find(|s| s.target.triple == "x86_64-unknown-linux-gnu")
            .expect("linux status");
        assert_eq!(
            linux_status.installed.as_ref().map(|k| k.location),
            Some(KitLocation::Bundled)
        );
        let darwin_status = statuses
            .iter()
            .find(|s| s.target == darwin)
            .expect("darwin status");
        assert_eq!(
            darwin_status.installed.as_ref().map(|k| k.location),
            Some(KitLocation::Cached)
        );
        let windows_status = statuses
            .iter()
            .find(|s| s.target == windows)
            .expect("windows status");
        assert_eq!(windows_status.installed, None);
        assert_eq!(
            find_installed_kit(windows, &cache, version, Some(&exe_dir)),
            None
        );
    }

    #[test]
    fn add_kit_replaces_corrupted_cached_directory_and_rejects_mismatched_manifest() {
        let scratch = TempDir::new().expect("tempdir");
        let mirror = scratch.path().join("mirror");
        let cache = scratch.path().join("cache");
        fs::create_dir_all(&mirror).expect("create mirror");

        let darwin = Target::parse("darwin-x64").expect("darwin-x64");
        let linux = Target::parse("linux-x64").expect("linux-x64");
        let version = "0.8.11";
        write_mirror_with_kit(&mirror, darwin, version);

        // Pre-populate a corrupted/incomplete cache directory for darwin.
        let corrupt = cached_kit_dir(&cache, version, darwin);
        fs::create_dir_all(&corrupt).expect("create corrupt dir");
        fs::write(corrupt.join("stale"), b"partial").expect("write stale marker");
        assert_eq!(find_cached_kit(&cache, version, darwin), None);

        let config = FetchConfig {
            cache_root: cache.clone(),
            version: version.to_owned(),
            base_url: Some(file_url(&mirror)),
            offline: false,
        };
        let installed = add_kit(&config, darwin).expect("replace corrupt dir");
        assert_eq!(installed.path, corrupt);
        assert!(!corrupt.join("stale").exists());
        assert!(corrupt.join("kit.json").is_file());

        // Archive named for linux-x64 whose internal kit.json declares darwin-x64 must be rejected.
        let spoofed_archive = kit_archive_name(version, linux);
        let spoofed_path = mirror.join(&spoofed_archive);
        write_kit_tarball(&spoofed_path, darwin, version, &[]);
        let digest = sha256_file(&spoofed_path).expect("hash spoofed archive");
        fs::write(
            mirror.join("SHA256SUMS"),
            format!("{digest}  {spoofed_archive}\n"),
        )
        .expect("write SHA256SUMS");
        let err = add_kit(&config, linux).expect_err("target mismatch must fail");
        assert!(matches!(err, KitFetchError::InvalidKit { .. }), "{err}");
        assert!(!cached_kit_dir(&cache, version, linux).exists());
    }

    #[test]
    fn rejects_mismatched_template_api_and_format_in_cache_and_download() {
        let scratch = TempDir::new().expect("tempdir");
        let mirror = scratch.path().join("mirror");
        let cache = scratch.path().join("cache");
        fs::create_dir_all(&mirror).expect("create mirror");

        let target = Target::parse("darwin-arm64").expect("darwin-arm64");
        let version = "0.8.11";
        let archive = kit_archive_name(version, target);
        let config = FetchConfig {
            cache_root: cache.clone(),
            version: version.to_owned(),
            base_url: Some(file_url(&mirror)),
            offline: false,
        };

        // Downloaded archive with mismatched template_api must be rejected.
        let bad_api_path = mirror.join(&archive);
        write_kit_tarball_with_meta(&bad_api_path, target, version, KIT_FORMAT, "999", &[]);
        let digest = sha256_file(&bad_api_path).expect("hash archive");
        fs::write(mirror.join("SHA256SUMS"), format!("{digest}  {archive}\n"))
            .expect("write SHA256SUMS");
        let err = add_kit(&config, target).expect_err("mismatched template_api must fail");
        assert!(matches!(err, KitFetchError::InvalidKit { .. }), "{err}");
        assert!(!cached_kit_dir(&cache, version, target).exists());

        // Downloaded archive with mismatched format must be rejected.
        write_kit_tarball_with_meta(
            &bad_api_path,
            target,
            version,
            KIT_FORMAT + 1,
            TEMPLATE_API,
            &[],
        );
        let digest = sha256_file(&bad_api_path).expect("hash archive");
        fs::write(mirror.join("SHA256SUMS"), format!("{digest}  {archive}\n"))
            .expect("write SHA256SUMS");
        let err = add_kit(&config, target).expect_err("mismatched format must fail");
        assert!(matches!(err, KitFetchError::InvalidKit { .. }), "{err}");

        // Cached directory with stale template_api is treated as absent and auto-replaced.
        let cached = cached_kit_dir(&cache, version, target);
        fs::create_dir_all(&cached).expect("create cached dir");
        fs::write(cached.join("link.args"), "-pie\n").expect("write link.args");
        fs::write(
            cached.join("kit.json"),
            format!(
                r#"{{"format":{KIT_FORMAT},"target":"{}","abi":"darwin","backend":"quickjs","version":"{version}","template_api":"999","id":"{}","modules":["fs"],"linker":"lld"}}"#,
                target.triple,
                "b".repeat(64)
            ),
        )
        .expect("write bad cached kit.json");
        assert_eq!(find_cached_kit(&cache, version, target), None);

        fs::remove_file(mirror.join("SHA256SUMS")).expect("reset sums");
        write_mirror_with_kit(&mirror, target, version);
        let repaired = add_kit(&config, target).expect("replace invalid cached kit");
        assert_eq!(repaired.path, cached);
        assert_eq!(find_cached_kit(&cache, version, target), Some(cached));
    }

    #[test]
    fn concurrent_add_kit_calls_serialize_cleanly() {
        let scratch = TempDir::new().expect("tempdir");
        let mirror = scratch.path().join("mirror");
        let cache = scratch.path().join("cache");
        fs::create_dir_all(&mirror).expect("create mirror");

        let target = Target::parse("darwin-arm64").expect("darwin-arm64");
        let version = "0.8.11";
        write_mirror_with_kit(&mirror, target, version);

        // Pre-seed a stale partial directory so racing callers exercise lock + replace together.
        let final_dir = cached_kit_dir(&cache, version, target);
        fs::create_dir_all(&final_dir).expect("create stale dir");
        fs::write(final_dir.join("stale"), b"partial").expect("write stale marker");

        let config = Arc::new(FetchConfig {
            cache_root: cache.clone(),
            version: version.to_owned(),
            base_url: Some(file_url(&mirror)),
            offline: false,
        });

        let handles: Vec<_> = (0..4)
            .map(|_| {
                let config = Arc::clone(&config);
                thread::spawn(move || add_kit(&config, target).expect("concurrent add_kit"))
            })
            .collect();

        let mut downloaded_count = 0usize;
        for handle in handles {
            let result = handle.join().expect("join thread");
            assert_eq!(result.path, final_dir);
            if matches!(result.status, InstallStatus::Downloaded { .. }) {
                downloaded_count += 1;
            }
        }
        assert_eq!(downloaded_count, 1, "exactly one caller should download");
        assert!(!final_dir.join("stale").exists());
        assert_eq!(find_cached_kit(&cache, version, target), Some(final_dir));
    }

    #[test]
    fn rejects_checksum_mismatch_and_leaves_no_partial_install() {
        let scratch = TempDir::new().expect("tempdir");
        let mirror = scratch.path().join("mirror");
        let cache = scratch.path().join("cache");
        fs::create_dir_all(&mirror).expect("create mirror");

        let target = Target::parse("linux-arm64").expect("linux-arm64");
        let version = "0.8.11";
        let archive = kit_archive_name(version, target);
        write_kit_tarball(&mirror.join(&archive), target, version, &[]);
        fs::write(
            mirror.join("SHA256SUMS"),
            format!("{}  {archive}\n", "0".repeat(64)),
        )
        .expect("write wrong checksum");

        let config = FetchConfig {
            cache_root: cache.clone(),
            version: version.to_owned(),
            base_url: Some(file_url(&mirror)),
            offline: false,
        };
        let err = add_kit(&config, target).expect_err("checksum mismatch must fail");
        assert!(
            matches!(err, KitFetchError::ChecksumMismatch { .. }),
            "{err}"
        );
        assert!(!cached_kit_dir(&cache, version, target).exists());
    }

    #[test]
    fn rejects_path_traversal_symlinks_and_unexpected_top_level_entries() {
        let target = Target::parse("linux-x64-musl").expect("linux-x64-musl");
        let version = "0.8.11";

        let malicious_cases: [(&str, EntryType, &[u8]); 4] = [
            ("link-kit/../../escape.txt", EntryType::Regular, b"pwn"),
            ("host/bin/lld", EntryType::Regular, b"unexpected host"),
            ("link-kit/evil-link", EntryType::Symlink, b""),
            ("link-kit/evil-hardlink", EntryType::Link, b""),
        ];

        for (entry_path, entry_type, data) in malicious_cases {
            let scratch = TempDir::new().expect("tempdir");
            let mirror = scratch.path().join("mirror");
            let cache = scratch.path().join("cache");
            fs::create_dir_all(&mirror).expect("create mirror");

            let archive = kit_archive_name(version, target);
            let archive_path = mirror.join(&archive);

            if entry_path.contains("..") {
                // `tar::Builder::append_data` refuses `..` itself, so craft a raw tar header with
                // a traversal path directly to verify our extractor rejects malicious tarballs.
                write_raw_traversal_tarball(&archive_path, entry_path, data);
            } else {
                write_kit_tarball(
                    &archive_path,
                    target,
                    version,
                    &[(entry_path, entry_type, data)],
                );
            }

            let digest = sha256_file(&archive_path).expect("hash archive");
            fs::write(mirror.join("SHA256SUMS"), format!("{digest}  {archive}\n"))
                .expect("write SHA256SUMS");

            let config = FetchConfig {
                cache_root: cache.clone(),
                version: version.to_owned(),
                base_url: Some(file_url(&mirror)),
                offline: false,
            };
            let err = add_kit(&config, target)
                .expect_err(&format!("must reject malicious entry `{entry_path}`"));
            assert!(
                matches!(err, KitFetchError::UnsafeArchiveEntry { .. }),
                "for `{entry_path}` expected UnsafeArchiveEntry, got: {err}"
            );
            assert!(!cached_kit_dir(&cache, version, target).exists());
        }
    }

    fn write_raw_traversal_tarball(dest: &Path, raw_name: &str, payload: &[u8]) {
        let mut raw = Vec::new();
        let mut header = [0u8; 512];
        header[..raw_name.len()].copy_from_slice(raw_name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_octal = format!("{:011o}\0", payload.len());
        header[124..136].copy_from_slice(size_octal.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[148..156].copy_from_slice(b"        ");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        let checksum: u32 = header.iter().map(|&b| u32::from(b)).sum();
        let cksum_field = format!("{checksum:06o}\0 ");
        header[148..156].copy_from_slice(cksum_field.as_bytes());
        raw.extend_from_slice(&header);
        raw.extend_from_slice(payload);
        let pad = (512 - (payload.len() % 512)) % 512;
        raw.resize(raw.len() + pad, 0);
        raw.resize(raw.len() + 1024, 0);

        let mut encoder = GzEncoder::new(
            File::create(dest).expect("create tar.gz"),
            Compression::fast(),
        );
        std::io::Write::write_all(&mut encoder, &raw).expect("write raw tar");
        encoder.finish().expect("finish gzip");
    }

    #[test]
    fn parse_sha256sums_handles_standard_and_binary_formats() {
        let digest = "a".repeat(64);
        let contents = format!(
            "{digest}  thinpack-0.8.11-x86_64-unknown-linux-gnu.tar.gz\r\n\
             {} *thinpack-link-kit-0.8.11-aarch64-apple-darwin.tar.gz\n",
            "B".repeat(64)
        );
        assert_eq!(
            parse_sha256sums_entry(
                &contents,
                "thinpack-link-kit-0.8.11-aarch64-apple-darwin.tar.gz"
            )
            .expect("binary mode entry"),
            "b".repeat(64)
        );
        assert!(matches!(
            parse_sha256sums_entry(&contents, "missing.tar.gz"),
            Err(KitFetchError::MissingChecksum { .. })
        ));
    }

    #[test]
    fn curl_and_wget_args_enforce_timeouts_proto_and_raw_os_paths() {
        let https_args = build_curl_args(
            "https://github.com/thinpack-js/thinpack.js/releases/download/v0.8.11/SHA256SUMS",
            Path::new("/tmp/out"),
            "thinpack/0.8.11",
        );
        assert!(
            https_args
                .windows(2)
                .any(|w| w == [OsString::from("--proto"), OsString::from("=https")])
        );
        assert!(
            https_args
                .windows(2)
                .any(|w| w == [OsString::from("--proto-redir"), OsString::from("=https")])
        );

        let http_args = build_curl_args(
            "http://127.0.0.1:8080/SHA256SUMS",
            Path::new("/tmp/out"),
            "thinpack/0.8.11",
        );
        assert!(
            http_args
                .windows(2)
                .any(|w| w == [OsString::from("--proto"), OsString::from("=http,https")])
        );

        let wget_args = build_wget_args("https://example.com/SHA256SUMS", Path::new("/tmp/out"));
        assert!(
            wget_args
                .windows(2)
                .any(|w| w == [OsString::from("-T"), OsString::from("30")])
        );

        #[cfg(unix)]
        {
            use std::ffi::OsStr;
            use std::os::unix::ffi::OsStrExt as _;

            let raw_dest = Path::new(OsStr::from_bytes(b"/tmp/cache-\xff/archive.tar.gz"));
            let curl_raw = build_curl_args("https://example.com/a.tar.gz", raw_dest, "thinpack/1");
            assert!(
                curl_raw
                    .windows(2)
                    .any(|w| w == [OsString::from("--output"), raw_dest.as_os_str().to_owned()])
            );
            let wget_raw = build_wget_args("https://example.com/a.tar.gz", raw_dest);
            assert!(
                wget_raw
                    .windows(2)
                    .any(|w| w == [OsString::from("-O"), raw_dest.as_os_str().to_owned()])
            );
        }

        assert_eq!(
            file_url_to_path("file:///tmp/my%20mirror/SHA256SUMS").expect("decode file URL"),
            PathBuf::from("/tmp/my mirror/SHA256SUMS")
        );
        assert!(file_url_to_path("ftp://example.com/file").is_err());
    }
}
