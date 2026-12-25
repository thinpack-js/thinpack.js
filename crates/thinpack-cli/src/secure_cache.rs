//! Ownership and permission checks for the executable link-runtime cache.

use std::fs;
use std::path::{Component, Path};

#[cfg(unix)]
use thinpack_secure_fs::effective_uid;
pub(crate) use thinpack_secure_fs::prepare_private_directory;

#[cfg(unix)]
pub(crate) fn is_private_directory(directory: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let Ok(metadata) = fs::symlink_metadata(directory) else {
        return false;
    };
    metadata.file_type().is_dir()
        && metadata.uid() == effective_uid()
        && metadata.mode() & 0o777 == 0o700
}

#[cfg(not(unix))]
fn is_private_entry(path: &Path, matches: impl FnOnce(&fs::Metadata) -> bool) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.file_type().is_symlink() || !matches(&metadata) {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

#[cfg(not(unix))]
pub(crate) fn is_private_directory(directory: &Path) -> bool {
    is_private_entry(directory, fs::Metadata::is_dir)
}

#[cfg(unix)]
pub(crate) fn is_private_cache_file(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;

    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    metadata.is_file() && metadata.uid() == effective_uid() && metadata.mode() & 0o022 == 0
}

#[cfg(not(unix))]
pub(crate) fn is_private_cache_file(path: &Path) -> bool {
    is_private_entry(path, fs::Metadata::is_file)
}

pub(crate) fn is_private_cache_descendant(root: &Path, path: &Path) -> bool {
    if !is_private_directory(root) {
        return false;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return false;
    };
    let mut current = root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            return false;
        };
        current.push(part);
        if !is_private_directory(&current) {
            return false;
        }
    }
    true
}
