//! Shared private-directory and cache-root helpers for thinpack crates.

#![deny(missing_docs)]

use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Returns the effective user ID of the current process.
#[cfg(unix)]
#[must_use]
pub fn effective_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// Returns `true` when the process runs in a privileged / secure-execution
/// context (`AT_SECURE`, BSD `issetugid`, or `euid != uid || egid != gid`).
#[must_use]
pub fn is_secure_execution() -> bool {
    #[cfg(unix)]
    {
        let ids_differ = rustix::process::geteuid() != rustix::process::getuid()
            || rustix::process::getegid() != rustix::process::getgid();
        #[cfg(target_os = "linux")]
        {
            // SAFETY: `getauxval` takes no pointers and has no preconditions.
            ids_differ || unsafe { libc::getauxval(libc::AT_SECURE) != 0 }
        }
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
        ))]
        {
            unsafe extern "C" {
                fn issetugid() -> libc::c_int;
            }
            // SAFETY: `issetugid` takes no pointers and has no preconditions.
            ids_differ || unsafe { issetugid() != 0 }
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
        )))]
        {
            ids_differ
        }
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// Ensures `directory` exists as a non-symlink directory private to the current user.
///
/// On Unix, existing directories owned by the current user with looser permissions
/// are tightened to mode `0o700` only when `tighten_existing` is `true`.
///
/// # Errors
///
/// Returns an error if creating the directory fails, if the path is not a regular
/// directory (or is a symlink/reparse point), or if Unix ownership or permissions
/// are not private to the current user.
#[cfg(unix)]
pub fn prepare_private_directory(directory: &Path, tighten_existing: bool) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;

    use rustix::fs::{FileType, Mode, OFlags, fchmod, fstat, open};
    use rustix::io::Errno;

    create_parent_directories(directory)?;
    let created = match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error),
    };

    // Open the directory fd directly with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`
    // so `fstat` and `fchmod` operate atomically on the verified inode without path TOCTOU.
    let fd = open(
        directory,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|errno| match errno {
        Errno::LOOP | Errno::NOTDIR => {
            io::Error::new(io::ErrorKind::InvalidInput, "path is not a directory")
        }
        other => io::Error::from(other),
    })?;

    let stat = fstat(&fd).map_err(io::Error::from)?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::Directory {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a directory",
        ));
    }
    if stat.st_uid != effective_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory is not owned by the current user",
        ));
    }
    let perm_mask = Mode::RWXU | Mode::RWXG | Mode::RWXO;
    if (Mode::from_raw_mode(stat.st_mode) & perm_mask) == Mode::RWXU {
        return Ok(());
    }
    if !created && !tighten_existing {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory permissions are not private",
        ));
    }
    fchmod(&fd, Mode::RWXU).map_err(io::Error::from)?;
    let verified = fstat(&fd).map_err(io::Error::from)?;
    if FileType::from_raw_mode(verified.st_mode) != FileType::Directory
        || verified.st_uid != effective_uid()
        || (Mode::from_raw_mode(verified.st_mode) & perm_mask) != Mode::RWXU
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory permissions are not private",
        ));
    }
    Ok(())
}

/// Ensures `directory` exists as a non-symlink directory private to the current user.
///
/// # Errors
///
/// Returns an error if creating the directory fails or if the path is not a regular
/// directory (or is a symlink/reparse point).
#[cfg(not(unix))]
pub fn prepare_private_directory(directory: &Path, _tighten_existing: bool) -> io::Result<()> {
    create_parent_directories(directory)?;
    match fs::create_dir(directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(directory)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a directory",
        ));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "directory is a reparse point",
            ));
        }
    }
    Ok(())
}

/// Resolves the root cache directory from environment variables.
///
/// Precedence:
/// 1. `THINPACK_CACHE`
/// 2. `XDG_CACHE_HOME/thinpack`
/// 3. `LOCALAPPDATA/thinpack/cache` (Windows)
/// 4. `HOME/.cache/thinpack`
///
/// Empty environment values are ignored.
///
/// # Errors
///
/// Returns [`io::ErrorKind::NotFound`] when none of `THINPACK_CACHE`, `XDG_CACHE_HOME`
/// (or `LOCALAPPDATA` on Windows), and `HOME` is set to a non-empty path.
pub fn cache_root() -> io::Result<PathBuf> {
    cache_root_from(|name| env::var_os(name))
}

fn cache_root_from(lookup: impl Fn(&str) -> Option<OsString>) -> io::Result<PathBuf> {
    if let Some(root) = non_empty_path(lookup("THINPACK_CACHE")) {
        return Ok(root);
    }
    if let Some(root) = non_empty_path(lookup("XDG_CACHE_HOME")).filter(|path| path.is_absolute()) {
        return Ok(root.join("thinpack"));
    }
    #[cfg(windows)]
    if let Some(root) = non_empty_path(lookup("LOCALAPPDATA")) {
        return Ok(root.join("thinpack").join("cache"));
    }
    let home = non_empty_path(lookup("HOME")).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "none of THINPACK_CACHE, XDG_CACHE_HOME, HOME is set to a non-empty path",
        )
    })?;
    Ok(home.join(".cache/thinpack"))
}

fn non_empty_path(value: Option<OsString>) -> Option<PathBuf> {
    value.filter(|value| !value.is_empty()).map(PathBuf::from)
}

fn create_parent_directories(directory: &Path) -> io::Result<()> {
    if let Some(parent) = directory
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::{cache_root_from, prepare_private_directory};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "thinpack-secure-fs-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create temp root");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn cache_root_with(variables: &[(&str, &str)]) -> io::Result<PathBuf> {
        cache_root_from(|name| {
            variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value))
        })
    }

    #[test]
    fn cache_root_ignores_empty_environment_paths() {
        #[cfg(windows)]
        let (abs_xdg, abs_cache, abs_home) = ("C:\\xdg", "C:\\cache", "C:\\home");
        #[cfg(not(windows))]
        let (abs_xdg, abs_cache, abs_home) = ("/xdg", "/cache", "/home");

        assert_eq!(
            cache_root_with(&[
                ("THINPACK_CACHE", ""),
                ("XDG_CACHE_HOME", abs_xdg),
                ("HOME", abs_home),
            ])
            .unwrap(),
            PathBuf::from(abs_xdg).join("thinpack")
        );
        assert_eq!(
            cache_root_with(&[
                ("THINPACK_CACHE", ""),
                ("XDG_CACHE_HOME", ""),
                ("HOME", abs_home),
            ])
            .unwrap(),
            PathBuf::from(abs_home).join(".cache/thinpack")
        );
        // XDG Base Directory Specification requires ignoring relative XDG_CACHE_HOME values.
        assert_eq!(
            cache_root_with(&[
                ("THINPACK_CACHE", ""),
                ("XDG_CACHE_HOME", "relative/cache"),
                ("HOME", abs_home),
            ])
            .unwrap(),
            PathBuf::from(abs_home).join(".cache/thinpack")
        );
        assert_eq!(
            cache_root_with(&[
                ("THINPACK_CACHE", abs_cache),
                ("XDG_CACHE_HOME", abs_xdg),
                ("HOME", abs_home),
            ])
            .unwrap(),
            PathBuf::from(abs_cache)
        );
        assert_eq!(
            cache_root_with(&[("THINPACK_CACHE", abs_cache), ("HOME", abs_home)]).unwrap(),
            PathBuf::from(abs_cache)
        );
        let err = cache_root_with(&[("THINPACK_CACHE", ""), ("XDG_CACHE_HOME", ""), ("HOME", "")])
            .expect_err("empty paths must fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            cache_root_with(&[])
                .expect_err("missing environment variables must fail")
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[cfg(windows)]
    #[test]
    fn cache_root_uses_localappdata_between_xdg_and_home() {
        assert_eq!(
            cache_root_with(&[
                ("THINPACK_CACHE", ""),
                ("XDG_CACHE_HOME", ""),
                ("LOCALAPPDATA", "C:\\Users\\test\\AppData\\Local"),
                ("HOME", "C:\\Users\\test"),
            ])
            .unwrap(),
            PathBuf::from("C:\\Users\\test\\AppData\\Local")
                .join("thinpack")
                .join("cache")
        );
        assert_eq!(
            cache_root_with(&[
                ("THINPACK_CACHE", ""),
                ("XDG_CACHE_HOME", "C:\\xdg"),
                ("LOCALAPPDATA", "C:\\Users\\test\\AppData\\Local"),
                ("HOME", "C:\\Users\\test"),
            ])
            .unwrap(),
            PathBuf::from("C:\\xdg").join("thinpack")
        );
        assert_eq!(
            cache_root_with(&[
                ("THINPACK_CACHE", ""),
                ("XDG_CACHE_HOME", ""),
                ("LOCALAPPDATA", ""),
                ("HOME", "C:\\Users\\test"),
            ])
            .unwrap(),
            PathBuf::from("C:\\Users\\test").join(".cache/thinpack")
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_directories_reject_symlinks_files_and_loose_existing_permissions() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let root = TempRoot::new("private-dir");

        let target = root.path().join("target");
        fs::create_dir(&target).expect("create target");
        let link = root.path().join("link");
        symlink(&target, &link).expect("create symlink");
        assert_eq!(
            prepare_private_directory(&link, false)
                .expect_err("symlink must fail without tightening")
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            prepare_private_directory(&link, true)
                .expect_err("symlink must fail with tightening")
                .kind(),
            io::ErrorKind::InvalidInput
        );

        let file = root.path().join("regular-file");
        fs::write(&file, b"not a directory").expect("create regular file");
        assert_eq!(
            prepare_private_directory(&file, false)
                .expect_err("file must fail without tightening")
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            prepare_private_directory(&file, true)
                .expect_err("file must fail with tightening")
                .kind(),
            io::ErrorKind::InvalidInput
        );

        let loose = root.path().join("loose");
        fs::create_dir(&loose).expect("create loose directory");
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).expect("set loose mode");
        assert_eq!(
            prepare_private_directory(&loose, false)
                .expect_err("loose directory must fail without tightening")
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        prepare_private_directory(&loose, true).expect("tighten owned directory");
        let metadata = fs::symlink_metadata(&loose).expect("loose metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        prepare_private_directory(&loose, false)
            .expect("already-private directory must succeed without tightening");

        let fresh = root.path().join("nested").join("fresh");
        prepare_private_directory(&fresh, false).expect("create fresh private directory");
        let metadata = fs::symlink_metadata(&fresh).expect("fresh metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
    }

    #[cfg(not(unix))]
    #[test]
    fn private_directories_create_nested_and_reject_files() {
        let root = TempRoot::new("private-dir");

        let fresh = root.path().join("nested").join("fresh");
        prepare_private_directory(&fresh, false).expect("create fresh directory");
        assert!(
            fs::symlink_metadata(&fresh)
                .expect("fresh metadata")
                .is_dir()
        );

        let file = root.path().join("regular-file");
        fs::write(&file, b"not a directory").expect("create regular file");
        assert_eq!(
            prepare_private_directory(&file, true)
                .expect_err("file must fail")
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
