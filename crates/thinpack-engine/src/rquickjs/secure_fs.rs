//! Filesystem hardening helpers shared by staged native libraries and caches.

use std::fs;
use std::io;
use std::path::Path;

pub(crate) fn random_suffix() -> Result<String, getrandom::Error> {
    const HEX: &[u8; 16] = b"0123456789abcdef";

    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes)?;
    let mut suffix = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        suffix.push(char::from(HEX[usize::from(byte >> 4)]));
        suffix.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    Ok(suffix)
}

#[cfg(unix)]
pub(crate) fn effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments, has no preconditions, and always succeeds.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
pub(crate) fn prepare_private_directory(
    directory: &Path,
    tighten_existing: bool,
) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt as _};

    create_parent_directories(directory)?;
    let created = match fs::DirBuilder::new().mode(0o700).create(directory) {
        Ok(()) => true,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => false,
        Err(error) => return Err(error),
    };
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a directory",
        ));
    }
    if metadata.uid() != effective_uid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory is not owned by the current user",
        ));
    }
    if metadata.mode() & 0o777 == 0o700 {
        return Ok(());
    }
    if !created && !tighten_existing {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory permissions are not private",
        ));
    }
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    let metadata = fs::symlink_metadata(directory)?;
    if !metadata.file_type().is_dir()
        || metadata.uid() != effective_uid()
        || metadata.mode() & 0o777 != 0o700
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "directory permissions are not private",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn prepare_private_directory(
    directory: &Path,
    _tighten_existing: bool,
) -> io::Result<()> {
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

fn create_parent_directories(directory: &Path) -> io::Result<()> {
    if let Some(parent) = directory
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::prepare_private_directory;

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
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn private_directories_reject_symlinks_and_tighten_owned_directories() {
        let root = TempRoot::new("private");
        let target = root.0.join("target");
        fs::create_dir(&target).expect("create target");
        let link = root.0.join("link");
        symlink(&target, &link).expect("create symlink");
        assert!(prepare_private_directory(&link, true).is_err());

        let loose = root.0.join("loose");
        fs::create_dir(&loose).expect("create loose directory");
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).expect("set loose mode");
        assert!(prepare_private_directory(&loose, false).is_err());
        prepare_private_directory(&loose, true).expect("tighten owned directory");
        assert_eq!(
            fs::symlink_metadata(&loose)
                .expect("loose metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
}
