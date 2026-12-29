use std::borrow::Cow;
#[cfg(unix)]
use std::ffi::CString;
#[cfg(unix)]
use std::fs::Permissions;
use std::fs::{DirBuilder, File, FileTimes, OpenOptions};
use std::io::{self, Read as _, Write as _};
#[cfg(unix)]
use std::os::fd::AsRawFd as _;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt as _;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(windows)]
use thinpack_core::uv::UV_EPERM;
use thinpack_core::uv::{
    UV_EEXIST, UV_EINVAL, UV_EIO, UV_EISDIR, UV_ENOENT, UV_ENOTDIR, UV_ENOTSUP, UV_EROFS,
};
use thinpack_ops::rquickjs::{Ctx, qjs};
use thinpack_ops::{
    DirectOpFuture, FromQjs, JsError, JsErrorBox, OpDecl, OpState, OpValue, SharedOpState, op2,
    qjs_arg,
};

use crate::virtual_mount::{self, VirtualMount};

use super::async_op::{FsOutput, FsStep, host_fd_unit, host_path_bytes, host_path_unit, lazy_op};
#[cfg(unix)]
use super::fd::check_not_closing;
use super::fd::{async_file, borrowed_checked};
use super::{
    FsPath, errno_error, fs_error, is_virtual_path, os_str_to_bytes, path_from_op_value,
    payload_mount,
};

const COPYFILE_EXCL: u32 = 1;
const COPYFILE_FICLONE_FORCE: u32 = 4;
const UV_DIRENT_UNKNOWN: u8 = 0;
const UV_DIRENT_FILE: u8 = 1;
const UV_DIRENT_DIR: u8 = 2;
const UV_DIRENT_LINK: u8 = 3;
#[cfg(unix)]
const UV_DIRENT_FIFO: u8 = 4;
#[cfg(unix)]
const UV_DIRENT_SOCKET: u8 = 5;
#[cfg(unix)]
const UV_DIRENT_CHAR: u8 = 6;
#[cfg(unix)]
const UV_DIRENT_BLOCK: u8 = 7;
const W_OK: u32 = 2;

#[cfg(unix)]
fn dirent_type(file_type: std::fs::FileType) -> u8 {
    if file_type.is_file() {
        UV_DIRENT_FILE
    } else if file_type.is_dir() {
        UV_DIRENT_DIR
    } else if file_type.is_symlink() {
        UV_DIRENT_LINK
    } else if file_type.is_fifo() {
        UV_DIRENT_FIFO
    } else if file_type.is_socket() {
        UV_DIRENT_SOCKET
    } else if file_type.is_char_device() {
        UV_DIRENT_CHAR
    } else if file_type.is_block_device() {
        UV_DIRENT_BLOCK
    } else {
        UV_DIRENT_UNKNOWN
    }
}

#[cfg(windows)]
fn dirent_type(file_type: std::fs::FileType) -> u8 {
    if file_type.is_symlink() {
        UV_DIRENT_LINK
    } else if file_type.is_dir() {
        UV_DIRENT_DIR
    } else if file_type.is_file() {
        UV_DIRENT_FILE
    } else {
        UV_DIRENT_UNKNOWN
    }
}

fn sift_down(entries: &mut [(Vec<u8>, u8)], mut root: usize, end: usize) {
    loop {
        let left = 2 * root + 1;
        if left >= end {
            return;
        }
        let mut largest = root;
        if entries[largest].0.as_slice() < entries[left].0.as_slice() {
            largest = left;
        }
        let right = left + 1;
        if right < end && entries[largest].0.as_slice() < entries[right].0.as_slice() {
            largest = right;
        }
        if largest == root {
            return;
        }
        entries.swap(root, largest);
        root = largest;
    }
}

/// In-place `O(n log n)` heapsort by entry name bytes; avoids monomorphizing
/// `core::slice::sort::stable::{drift, quicksort}` for directory listings.
fn sort_entries_by_name(entries: &mut [(Vec<u8>, u8)]) {
    let len = entries.len();
    if len < 2 {
        return;
    }
    for start in (0..len / 2).rev() {
        sift_down(entries, start, len);
    }
    for end in (1..len).rev() {
        entries.swap(0, end);
        sift_down(entries, 0, end);
    }
}

fn read_directory(path: &Path, with_types: bool) -> Result<Vec<u8>, JsErrorBox> {
    let directory = std::fs::read_dir(path).map_err(fs_error)?;
    let mut entries: Vec<(Vec<u8>, u8)> = Vec::new();
    for entry in directory {
        let entry = entry.map_err(fs_error)?;
        let name = os_str_to_bytes(&entry.file_name());
        let kind = if with_types {
            dirent_type(entry.file_type().map_err(fs_error)?)
        } else {
            0
        };
        entries.push((name, kind));
    }
    // Node returns readdir(3) order (directory order); this sorts byte-wise instead
    // so results are deterministic across filesystems. The divergence is
    // observable in the entry order.
    sort_entries_by_name(&mut entries);
    let extra = if with_types { 2 } else { 1 };
    let capacity: usize = entries.iter().map(|(name, _)| name.len() + extra).sum();
    let mut encoded = Vec::with_capacity(capacity);
    for (name, kind) in &entries {
        encoded.extend_from_slice(name);
        encoded.push(0);
        if with_types {
            encoded.push(*kind);
        }
    }
    if thinpack_core::trace::is_enabled() {
        thinpack_core::trace::record_asset(path);
    }
    Ok(encoded)
}

fn read_virtual_directory(
    mount: &VirtualMount,
    path: &str,
    with_types: bool,
) -> Result<Vec<u8>, JsErrorBox> {
    if let Some(entries) = mount.entries(path) {
        return Ok(virtual_mount::encode_entries(&entries, with_types));
    }
    Err(if mount.stat(path).is_some() {
        errno_error(UV_ENOTDIR)
    } else {
        errno_error(UV_ENOENT)
    })
}

#[op2]
#[buffer]
pub(super) fn op_fs_readdir(
    state: &OpState,
    path: OpValue,
    with_types: bool,
) -> Result<Vec<u8>, JsErrorBox> {
    let path = path_from_op_value(path)?;
    if let Some((mount, virtual_path)) = payload_mount(state, &path) {
        return read_virtual_directory(mount, &virtual_path, with_types);
    }
    read_directory(&path, with_types)
}

pub(super) const fn op_fs_readdir_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_readdir_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            let with_types = bool::from_qjs(ctx, qjs_arg(args, 1))?;
            Ok(lazy_op(state, move |state| {
                if let Some((mount, virtual_path)) = payload_mount(state, &path) {
                    return Ok(FsStep::Ready(
                        read_virtual_directory(mount, &virtual_path, with_types)
                            .map(FsOutput::Bytes),
                    ));
                }
                Ok(FsStep::blocking_bytes(move || {
                    read_directory(&path, with_types)
                }))
            }))
        },
        true,
    )
}

#[cfg(unix)]
fn directory_builder(mode: u32) -> DirBuilder {
    let mut builder = DirBuilder::new();
    builder.mode(mode);
    builder
}

#[cfg(windows)]
fn directory_builder(_mode: u32) -> DirBuilder {
    DirBuilder::new()
}

fn mkdir_error(error: io::Error) -> JsErrorBox {
    #[cfg(windows)]
    if error.raw_os_error() == Some(5) {
        // libuv maps Win32 `ERROR_ACCESS_DENIED` (5) on `mkdir` to `EPERM`.
        return errno_error(UV_EPERM);
    }
    fs_error(error)
}

fn make_directory(target: &Path, mode: u32) -> Result<String, JsErrorBox> {
    match std::fs::metadata(target) {
        Ok(metadata) if metadata.is_dir() => return Ok(String::new()),
        Ok(_) => return Err(errno_error(UV_EEXIST)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(mkdir_error(error)),
    }

    let mut missing: Vec<&Path> = target
        .ancestors()
        .take_while(|directory| !directory.exists())
        .collect();
    missing.reverse();

    let mut first_created = None;
    for directory in missing {
        if directory.as_os_str().is_empty() {
            continue;
        }
        match directory_builder(mode).create(directory) {
            Ok(()) => {
                if first_created.is_none() {
                    first_created = Some(directory);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if directory.parent().is_some_and(|parent| {
                    std::fs::metadata(parent).is_ok_and(|meta| !meta.is_dir())
                }) {
                    return Err(errno_error(UV_ENOTDIR));
                }
                return Err(mkdir_error(error));
            }
            Err(error) => return Err(mkdir_error(error)),
        }
    }
    Ok(first_created.map_or_default(|directory| directory.to_string_lossy().into_owned()))
}

fn mkdir_virtual(
    state: &OpState,
    path: &Path,
    recursive: bool,
) -> Option<Result<String, JsErrorBox>> {
    let (mount, virtual_path) = payload_mount(state, path)?;
    Some(match mount.stat(&virtual_path) {
        Some(entry) if recursive && entry.is_dir => Ok(String::new()),
        Some(_) => Err(errno_error(UV_EEXIST)),
        None => Err(errno_error(UV_EROFS)),
    })
}

fn mkdir(path: &Path, mode: u32, recursive: bool) -> Result<String, JsErrorBox> {
    if recursive {
        return make_directory(path, mode);
    }
    directory_builder(mode)
        .create(path)
        .map(|()| String::new())
        .map_err(mkdir_error)
}

#[op2]
#[string]
pub(super) fn op_fs_mkdir(
    state: &OpState,
    path: OpValue,
    mode: u32,
    recursive: bool,
) -> Result<String, JsErrorBox> {
    let path = path_from_op_value(path)?;
    if let Some(result) = mkdir_virtual(state, &path, recursive) {
        return result;
    }
    mkdir(&path, mode, recursive)
}

pub(super) const fn op_fs_mkdir_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_mkdir_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            let mode = u32::from_qjs(ctx, qjs_arg(args, 1))?;
            let recursive = bool::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(lazy_op(state, move |state| {
                if let Some(result) = mkdir_virtual(state, &path, recursive) {
                    return Ok(FsStep::Ready(result.map(FsOutput::String)));
                }
                Ok(FsStep::blocking_string(move || {
                    mkdir(&path, mode, recursive)
                }))
            }))
        },
        true,
    )
}

fn host_path_io_async(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
    op: fn(&Path) -> io::Result<()>,
) -> Result<DirectOpFuture, JsError> {
    let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
    Ok(host_path_unit(state, path, move |path| {
        op(&path).map_err(fs_error)
    }))
}

fn host_path_pair_io_async(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
    op: fn(&Path, &Path) -> io::Result<()>,
) -> Result<DirectOpFuture, JsError> {
    let first = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
    let second = FsPath::from_qjs(ctx, qjs_arg(args, 1))?.0;
    Ok(lazy_op(state, move |state| {
        if is_virtual_path(state, &first) || is_virtual_path(state, &second) {
            return Err(errno_error(UV_EROFS));
        }
        Ok(FsStep::blocking_unit(move || {
            op(&first, &second).map_err(fs_error)
        }))
    }))
}

fn remove_dir_host(path: &Path) -> Result<(), JsErrorBox> {
    std::fs::remove_dir(path).map_err(|error| {
        #[cfg(windows)]
        if error.raw_os_error() == Some(267) {
            // libuv's `uv_fs_rmdir` maps Win32 `ERROR_DIRECTORY` (267) to `ENOENT`
            // when called on a non-directory file.
            return errno_error(UV_ENOENT);
        }
        fs_error(error)
    })
}

#[op2]
pub(super) fn op_fs_rmdir(state: &OpState, path: OpValue) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    remove_dir_host(&path)
}

pub(super) const fn op_fs_rmdir_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_rmdir_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            Ok(host_path_unit(state, path, |path| remove_dir_host(&path)))
        },
        true,
    )
}

fn remove(path: &Path, recursive: bool) -> Result<(), JsErrorBox> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(fs_error(error)),
    };
    if metadata.is_dir() && !recursive {
        return Err(errno_error(UV_EISDIR));
    }
    let result = if metadata.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    };
    result.map_err(fs_error)
}

#[op2]
pub(super) fn op_fs_rm(state: &OpState, path: OpValue, recursive: bool) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    remove(&path, recursive)
}

pub(super) const fn op_fs_rm_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_rm_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            let recursive = bool::from_qjs(ctx, qjs_arg(args, 1))?;
            Ok(host_path_unit(state, path, move |path| {
                remove(&path, recursive)
            }))
        },
        true,
    )
}

#[cfg(not(windows))]
fn unlink_host(path: &Path) -> io::Result<()> {
    std::fs::remove_file(path)
}

#[cfg(windows)]
fn unlink_host(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    const DIR_REPARSE_MASK: u32 = FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT;

    match std::fs::remove_file(path) {
        Err(error)
            if error.kind() == io::ErrorKind::PermissionDenied
                && std::fs::symlink_metadata(path).is_ok_and(|meta| {
                    (meta.file_attributes() & DIR_REPARSE_MASK) == DIR_REPARSE_MASK
                }) =>
        {
            std::fs::remove_dir(path)
        }
        other => other,
    }
}

#[op2]
pub(super) fn op_fs_unlink(state: &OpState, path: OpValue) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    unlink_host(&path).map_err(fs_error)
}

pub(super) const fn op_fs_unlink_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_unlink_async",
        |ctx, state, args| host_path_io_async(ctx, state, args, unlink_host),
        true,
    )
}

#[op2]
pub(super) fn op_fs_rename(
    state: &OpState,
    old_path: OpValue,
    new_path: OpValue,
) -> Result<(), JsErrorBox> {
    let old_path = path_from_op_value(old_path)?;
    let new_path = path_from_op_value(new_path)?;
    if is_virtual_path(state, &old_path) || is_virtual_path(state, &new_path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::rename(&old_path, &new_path).map_err(fs_error)
}

pub(super) const fn op_fs_rename_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_rename_async",
        |ctx, state, args| {
            host_path_pair_io_async(ctx, state, args, |old, new| std::fs::rename(old, new))
        },
        true,
    )
}

fn resolve_virtual_copy_cow<'a>(
    state: &'a OpState,
    source: &Path,
    destination: &Path,
) -> Result<Option<Cow<'a, [u8]>>, JsErrorBox> {
    if is_virtual_path(state, destination) {
        return Err(errno_error(UV_EROFS));
    }
    let Some((mount, virtual_source)) = payload_mount(state, source) else {
        return Ok(None);
    };
    mount
        .read_cow(&virtual_source)
        .map(Some)
        .ok_or_else(|| errno_error(UV_ENOENT))
}

#[cfg(test)]
fn resolve_virtual_copy(
    state: &OpState,
    source: &Path,
    destination: &Path,
) -> Result<Option<Vec<u8>>, JsErrorBox> {
    resolve_virtual_copy_cow(state, source, destination).map(|opt| opt.map(Cow::into_owned))
}

fn open_copy_destination(destination: &Path, mode: u32) -> Result<File, JsErrorBox> {
    let mut options = OpenOptions::new();
    options.write(true);
    if mode & COPYFILE_EXCL != 0 {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    options.open(destination).map_err(fs_error)
}

fn copy_file_stream(src: &mut File, dest: &mut File) -> io::Result<()> {
    let mut buffer = [0u8; 16 * 1024];
    loop {
        match src.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => dest.write_all(&buffer[..read])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

fn copy_file_bytes(
    source: &Path,
    destination: &Path,
    mode: u32,
    virtual_contents: Option<&[u8]>,
) -> Result<(), JsErrorBox> {
    if mode & COPYFILE_FICLONE_FORCE != 0 {
        return Err(errno_error(UV_ENOTSUP));
    }
    if let Some(contents) = virtual_contents {
        let mut dest = open_copy_destination(destination, mode)?;
        return dest.write_all(contents).map_err(fs_error);
    }
    // `std::fs::copy` leverages kernel fast paths (`copy_file_range`, `clonefile`, `CopyFileExW`).
    if mode & COPYFILE_EXCL == 0 {
        std::fs::copy(source, destination).map_err(fs_error)?;
    } else {
        let mut src = File::open(source).map_err(fs_error)?;
        let mut dest = open_copy_destination(destination, mode)?;
        copy_file_stream(&mut src, &mut dest).map_err(fs_error)?;
    }
    if thinpack_core::trace::is_enabled() {
        thinpack_core::trace::record_asset(source);
    }
    Ok(())
}

#[op2]
pub(super) fn op_fs_copy_file(
    state: &OpState,
    source: OpValue,
    destination: OpValue,
    mode: u32,
) -> Result<(), JsErrorBox> {
    let source = path_from_op_value(source)?;
    let destination = path_from_op_value(destination)?;
    let virtual_contents = resolve_virtual_copy_cow(state, &source, &destination)?;
    copy_file_bytes(&source, &destination, mode, virtual_contents.as_deref())
}

pub(super) const fn op_fs_copy_file_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_copy_file_async",
        |ctx, state, args| {
            let source = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            let destination = FsPath::from_qjs(ctx, qjs_arg(args, 1))?.0;
            let mode = u32::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(lazy_op(state, move |state| {
                let virtual_contents =
                    resolve_virtual_copy_cow(state, &source, &destination)?.map(Cow::into_owned);
                Ok(FsStep::blocking_unit(move || {
                    copy_file_bytes(&source, &destination, mode, virtual_contents.as_deref())
                }))
            }))
        },
        true,
    )
}

#[cfg(unix)]
fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    std::fs::set_permissions(path, Permissions::from_mode(mode))
}

#[cfg(windows)]
fn chmod(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;

    // Windows chmod does not follow symlinks; resolve the target first.
    let resolved = host_path(std::fs::canonicalize(path)?);
    let wide: Vec<u16> = resolved.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated.
    if unsafe { libc::wchmod(wide.as_ptr(), mode.cast_signed()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[op2]
pub(super) fn op_fs_chmod(state: &OpState, path: OpValue, mode: u32) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    chmod(&path, mode).map_err(fs_error)
}

pub(super) const fn op_fs_chmod_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_chmod_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            let mode = u32::from_qjs(ctx, qjs_arg(args, 1))?;
            Ok(host_path_unit(state, path, move |path| {
                chmod(&path, mode).map_err(fs_error)
            }))
        },
        true,
    )
}

#[cfg(unix)]
#[cfg(target_vendor = "apple")]
#[expect(
    clippy::cast_possible_truncation,
    reason = "macOS mode_t is u16; fchmod(2) only reads the low permission bits, and Node truncates the same way"
)]
const fn fchmod_mode(mode: u32) -> libc::mode_t {
    mode as libc::mode_t
}

#[cfg(unix)]
#[cfg(not(target_vendor = "apple"))]
const fn fchmod_mode(mode: u32) -> libc::mode_t {
    mode
}

#[cfg(unix)]
fn fchmod_fd(fd: i32, mode: u32) -> Result<(), JsErrorBox> {
    // SAFETY: fchmod(2) reads only the descriptor and the mode bits.
    if unsafe { libc::fchmod(fd, fchmod_mode(mode)) } == -1 {
        return Err(fs_error(io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(unix)]
#[op2]
pub(super) fn op_fs_fchmod(
    state: &OpState,
    #[smi] fd: i32,
    #[smi] mode: u32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    check_not_closing(state, fd)?;
    fchmod_fd(fd, mode)
}

#[cfg(unix)]
pub(super) const fn op_fs_fchmod_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_fchmod_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let mode = u32::from_qjs(ctx, qjs_arg(args, 1))?;
            Ok(host_fd_unit(state, fd, false, move |file| {
                fchmod_fd(file.as_raw_fd(), mode)
            }))
        },
        true,
    )
}

#[cfg(windows)]
fn fchmod_file(file: &File, mode: u32) -> Result<(), JsErrorBox> {
    let mut permissions = file.metadata().map_err(fs_error)?.permissions();
    permissions.set_readonly(mode & 0o200 == 0);
    file.set_permissions(permissions).map_err(fs_error)
}

#[cfg(windows)]
#[op2]
pub(super) fn op_fs_fchmod(
    state: &OpState,
    #[smi] fd: i32,
    #[smi] mode: u32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let file = borrowed_checked(state, fd)?;
    fchmod_file(&file, mode)
}

#[cfg(windows)]
pub(super) const fn op_fs_fchmod_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_fchmod_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let mode = u32::from_qjs(ctx, qjs_arg(args, 1))?;
            Ok(host_fd_unit(state, fd, false, move |file| {
                fchmod_file(&file, mode)
            }))
        },
        true,
    )
}

fn system_time(seconds: f64) -> Result<SystemTime, JsErrorBox> {
    let magnitude =
        Duration::try_from_secs_f64(seconds.abs()).map_err(|_| errno_error(UV_EINVAL))?;
    let time = if seconds.is_sign_negative() {
        UNIX_EPOCH.checked_sub(magnitude)
    } else {
        UNIX_EPOCH.checked_add(magnitude)
    };
    time.ok_or_else(|| errno_error(UV_EINVAL))
}

fn file_times(atime: f64, mtime: f64) -> Result<FileTimes, JsErrorBox> {
    Ok(FileTimes::new()
        .set_accessed(system_time(atime)?)
        .set_modified(system_time(mtime)?))
}

fn host_utimes_async(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
    op: fn(&Path, FileTimes) -> io::Result<()>,
) -> Result<DirectOpFuture, JsError> {
    let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
    let atime = f64::from_qjs(ctx, qjs_arg(args, 1))?;
    let mtime = f64::from_qjs(ctx, qjs_arg(args, 2))?;
    Ok(lazy_op(state, move |state| {
        if is_virtual_path(state, &path) {
            return Err(errno_error(UV_EROFS));
        }
        let times = file_times(atime, mtime)?;
        Ok(FsStep::blocking_unit(move || {
            op(&path, times).map_err(fs_error)
        }))
    }))
}

#[op2]
pub(super) fn op_fs_utimes(
    state: &OpState,
    path: OpValue,
    atime: f64,
    mtime: f64,
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::set_times(&path, file_times(atime, mtime)?).map_err(fs_error)
}

pub(super) const fn op_fs_utimes_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_utimes_async",
        |ctx, state, args| {
            host_utimes_async(ctx, state, args, |path, times| {
                std::fs::set_times(path, times)
            })
        },
        true,
    )
}

#[op2]
pub(super) fn op_fs_futimes(
    state: &OpState,
    #[smi] fd: i32,
    atime: f64,
    mtime: f64,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let file = borrowed_checked(state, fd)?;
    file.set_times(file_times(atime, mtime)?).map_err(fs_error)
}

pub(super) const fn op_fs_futimes_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_futimes_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let atime = f64::from_qjs(ctx, qjs_arg(args, 1))?;
            let mtime = f64::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(lazy_op(state, move |state| {
                if VirtualMount::is_virtual_fd(fd) {
                    return Err(errno_error(UV_EROFS));
                }
                let times = file_times(atime, mtime)?;
                let file = async_file(state, fd)?;
                Ok(FsStep::blocking_unit(move || {
                    file.set_times(times).map_err(fs_error)
                }))
            }))
        },
        true,
    )
}

#[op2]
pub(super) fn op_fs_lutimes(
    state: &OpState,
    path: OpValue,
    atime: f64,
    mtime: f64,
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::set_times_nofollow(&path, file_times(atime, mtime)?).map_err(fs_error)
}

pub(super) const fn op_fs_lutimes_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_lutimes_async",
        |ctx, state, args| {
            host_utimes_async(ctx, state, args, |path, times| {
                std::fs::set_times_nofollow(path, times)
            })
        },
        true,
    )
}

fn readlink_virtual(mount: &VirtualMount, path: &str) -> Result<Vec<u8>, JsErrorBox> {
    if let Some(target) = mount.readlink(path) {
        return Ok(target.as_bytes().to_vec());
    }
    Err(if mount.stat(path).is_some() {
        errno_error(UV_EINVAL)
    } else {
        errno_error(UV_ENOENT)
    })
}

#[op2]
#[buffer]
pub(super) fn op_fs_readlink(state: &OpState, path: OpValue) -> Result<Vec<u8>, JsErrorBox> {
    let path = path_from_op_value(path)?;
    if let Some((mount, virtual_path)) = payload_mount(state, &path) {
        return readlink_virtual(mount, &virtual_path);
    }
    std::fs::read_link(&path)
        .map(|target| os_str_to_bytes(target.as_os_str()))
        .map_err(fs_error)
}

pub(super) const fn op_fs_readlink_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_readlink_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            Ok(lazy_op(state, move |state| {
                if let Some((mount, virtual_path)) = payload_mount(state, &path) {
                    return Ok(FsStep::Ready(
                        readlink_virtual(mount, &virtual_path).map(FsOutput::Bytes),
                    ));
                }
                Ok(FsStep::blocking_bytes(move || {
                    std::fs::read_link(&path)
                        .map(|target| os_str_to_bytes(target.as_os_str()))
                        .map_err(fs_error)
                }))
            }))
        },
        true,
    )
}

#[cfg(unix)]
fn symlink(target: &Path, path: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(windows)]
fn symlink(target: &Path, path: &Path, target_is_dir: bool) -> io::Result<()> {
    if target_is_dir {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}

#[cfg(windows)]
fn symlink_target_is_dir(
    target: &Path,
    path: &Path,
    flags: Option<u32>,
    virtual_dir: Option<bool>,
) -> bool {
    const UV_FS_SYMLINK_DIR: u32 = 1;
    const UV_FS_SYMLINK_JUNCTION: u32 = 2;

    if let Some(flags) = flags {
        return (flags & (UV_FS_SYMLINK_DIR | UV_FS_SYMLINK_JUNCTION)) != 0;
    }
    virtual_dir.unwrap_or_else(|| {
        if target.is_absolute() {
            target.is_dir()
        } else {
            path.parent()
                .map_or_else(|| target.to_path_buf(), |parent| parent.join(target))
                .is_dir()
        }
    })
}

#[op2]
pub(super) fn op_fs_symlink(
    state: &OpState,
    target: OpValue,
    path: OpValue,
    flags: Option<u32>,
) -> Result<(), JsErrorBox> {
    let target = path_from_op_value(target)?;
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    #[cfg(windows)]
    {
        let virtual_dir = payload_mount(state, &target).map(|(mount, virtual_target)| {
            mount.stat(&virtual_target).is_some_and(|stat| stat.is_dir)
        });
        let target_is_dir = symlink_target_is_dir(&target, &path, flags, virtual_dir);
        symlink(&target, &path, target_is_dir).map_err(fs_error)
    }
    #[cfg(not(windows))]
    {
        let _ = flags;
        symlink(&target, &path).map_err(fs_error)
    }
}

pub(super) const fn op_fs_symlink_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_symlink_async",
        |ctx, state, args| {
            let target = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 1))?.0;
            let flags = Option::<u32>::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(lazy_op(state, move |state| {
                if is_virtual_path(state, &path) {
                    return Err(errno_error(UV_EROFS));
                }
                #[cfg(windows)]
                let virtual_dir = payload_mount(state, &target).map(|(mount, virtual_target)| {
                    mount.stat(&virtual_target).is_some_and(|stat| stat.is_dir)
                });
                Ok(FsStep::blocking_unit(move || {
                    #[cfg(windows)]
                    {
                        let target_is_dir =
                            symlink_target_is_dir(&target, &path, flags, virtual_dir);
                        symlink(&target, &path, target_is_dir).map_err(fs_error)
                    }
                    #[cfg(not(windows))]
                    {
                        let _ = flags;
                        symlink(&target, &path).map_err(fs_error)
                    }
                }))
            }))
        },
        true,
    )
}

fn random_suffix() -> Result<String, getrandom::Error> {
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

    let mut bytes = [0u8; 6];
    getrandom::fill(&mut bytes)?;
    Ok(bytes
        .iter()
        .map(|byte| char::from(ALPHABET[usize::from(*byte) % ALPHABET.len()]))
        .collect())
}

fn mkdtemp(prefix: &Path) -> Result<Vec<u8>, JsErrorBox> {
    for _ in 0..16 {
        let suffix = random_suffix().map_err(|_| errno_error(UV_EIO))?;
        let mut os = prefix.as_os_str().to_os_string();
        os.push(&suffix);
        let candidate = PathBuf::from(os);
        match directory_builder(0o700).create(&candidate) {
            Ok(()) => return Ok(os_str_to_bytes(candidate.as_os_str())),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(mkdir_error(error)),
        }
    }
    Err(errno_error(UV_EEXIST))
}

#[op2]
#[buffer]
pub(super) fn op_fs_mkdtemp(state: &OpState, prefix: OpValue) -> Result<Vec<u8>, JsErrorBox> {
    let prefix = path_from_op_value(prefix)?;
    if is_virtual_path(state, &prefix) {
        return Err(errno_error(UV_EROFS));
    }
    mkdtemp(&prefix)
}

pub(super) const fn op_fs_mkdtemp_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_mkdtemp_async",
        |ctx, state, args| {
            let prefix = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            Ok(host_path_bytes(state, prefix, |prefix| mkdtemp(&prefix)))
        },
        true,
    )
}

#[cfg(not(windows))]
const fn host_path(path: PathBuf) -> PathBuf {
    path
}

#[cfg(windows)]
fn host_path(path: PathBuf) -> PathBuf {
    // `canonicalize` prefixes drive paths with the verbatim marker; Node's
    // `realpath` returns the plain path.
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\")
        && !rest.starts_with("UNC\\")
    {
        return PathBuf::from(rest);
    }
    path
}

fn realpath(path: &Path) -> Result<Vec<u8>, JsErrorBox> {
    std::fs::canonicalize(path)
        .map(host_path)
        .map(|resolved| os_str_to_bytes(resolved.as_os_str()))
        .map_err(fs_error)
}

#[op2]
#[buffer]
pub(super) fn op_fs_realpath(state: &OpState, path: OpValue) -> Result<Vec<u8>, JsErrorBox> {
    let path = path_from_op_value(path)?;
    if let Some((mount, virtual_path)) = payload_mount(state, &path) {
        return mount
            .realpath(&virtual_path)
            .map(String::into_bytes)
            .ok_or_else(|| errno_error(UV_ENOENT));
    }
    realpath(&path)
}

pub(super) const fn op_fs_realpath_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_realpath_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            Ok(lazy_op(state, move |state| {
                if let Some((mount, virtual_path)) = payload_mount(state, &path) {
                    return mount
                        .realpath(&virtual_path)
                        .map(|resolved| FsStep::ready_ok(FsOutput::Bytes(resolved.into_bytes())))
                        .ok_or_else(|| errno_error(UV_ENOENT));
                }
                Ok(FsStep::blocking_bytes(move || realpath(&path)))
            }))
        },
        true,
    )
}

fn access_virtual(state: &OpState, path: &Path, mode: u32) -> Option<Result<(), JsErrorBox>> {
    let (mount, virtual_path) = payload_mount(state, path)?;
    if mount.stat(&virtual_path).is_none() {
        return Some(Err(errno_error(UV_ENOENT)));
    }
    let wants_write = mode & W_OK != 0;
    Some(if wants_write {
        Err(errno_error(UV_EROFS))
    } else {
        Ok(())
    })
}

#[cfg(unix)]
fn check_access(path: &Path, mode: u32) -> Result<(), JsErrorBox> {
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| errno_error(UV_EINVAL))?;
    #[expect(
        clippy::cast_possible_wrap,
        reason = "access(2) takes the R_OK|W_OK|X_OK|F_OK bitmask, which never comes close to i32::MAX"
    )]
    let mode = mode as libc::c_int;
    // SAFETY: `c_path` is NUL-terminated; access(2) reads only it and the mode bitmask.
    if unsafe { libc::access(c_path.as_ptr(), mode) } == -1 {
        return Err(fs_error(io::Error::last_os_error()));
    }
    if thinpack_core::trace::is_enabled()
        && std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
    {
        thinpack_core::trace::record_asset(path);
    }
    Ok(())
}

#[cfg(windows)]
fn check_access(path: &Path, mode: u32) -> Result<(), JsErrorBox> {
    let metadata = std::fs::metadata(path).map_err(fs_error)?;
    if mode & W_OK != 0 && metadata.permissions().readonly() {
        return Err(fs_error(io::Error::from(io::ErrorKind::PermissionDenied)));
    }
    if thinpack_core::trace::is_enabled() && metadata.is_file() {
        thinpack_core::trace::record_asset(path);
    }
    Ok(())
}

#[op2]
pub(super) fn op_fs_access(
    state: &OpState,
    path: OpValue,
    mode: Option<u32>,
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    let mode = mode.unwrap_or(0);
    if let Some(result) = access_virtual(state, &path, mode) {
        return result;
    }
    check_access(&path, mode)
}

pub(super) const fn op_fs_access_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_access_async",
        |ctx, state, args| {
            let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
            let mode = Option::<u32>::from_qjs(ctx, qjs_arg(args, 1))?.unwrap_or(0);
            Ok(lazy_op(state, move |state| {
                if let Some(result) = access_virtual(state, &path, mode) {
                    return Ok(FsStep::Ready(result.map(|()| FsOutput::Unit)));
                }
                Ok(FsStep::blocking_unit(move || check_access(&path, mode)))
            }))
        },
        true,
    )
}

#[op2]
pub(super) fn op_fs_exists(state: &OpState, path: OpValue) -> bool {
    let Ok(target) = path_from_op_value(path) else {
        return false;
    };
    if let Some((mount, virtual_path)) = payload_mount(state, &target) {
        return mount.stat(&virtual_path).is_some();
    }
    if thinpack_core::trace::is_enabled() {
        if let Ok(meta) = std::fs::metadata(&target) {
            if meta.is_file() {
                thinpack_core::trace::record_asset(&target);
            }
            return true;
        }
        return false;
    }
    target.exists()
}

#[op2]
pub(super) fn op_fs_link(
    state: &OpState,
    existing: OpValue,
    new_path: OpValue,
) -> Result<(), JsErrorBox> {
    let existing = path_from_op_value(existing)?;
    let new_path = path_from_op_value(new_path)?;
    if is_virtual_path(state, &existing) || is_virtual_path(state, &new_path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::hard_link(&existing, &new_path).map_err(fs_error)
}

pub(super) const fn op_fs_link_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_link_async",
        |ctx, state, args| {
            host_path_pair_io_async(ctx, state, args, |existing, new_path| {
                std::fs::hard_link(existing, new_path)
            })
        },
        true,
    )
}

#[cfg(unix)]
/// Node forwards -1 to mean "leave the owner unchanged", which chown(2) spells as `u32::MAX`.
#[expect(
    clippy::cast_sign_loss,
    reason = "-1 is the documented chown(2) sentinel and its two's-complement reinterpretation is exactly the value the syscall expects"
)]
const fn ownership(uid: i32, gid: i32) -> (u32, u32) {
    (uid as u32, gid as u32)
}

#[cfg(unix)]
fn fchown_fd(fd: i32, uid: i32, gid: i32) -> Result<(), JsErrorBox> {
    let (uid, gid) = ownership(uid, gid);
    // SAFETY: fchown(2) reads only the descriptor and the two id values.
    if unsafe { libc::fchown(fd, uid, gid) } == -1 {
        return Err(fs_error(io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(unix)]
fn host_chown_async(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
    op: fn(&Path, Option<u32>, Option<u32>) -> io::Result<()>,
) -> Result<DirectOpFuture, JsError> {
    let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
    let uid = i32::from_qjs(ctx, qjs_arg(args, 1))?;
    let gid = i32::from_qjs(ctx, qjs_arg(args, 2))?;
    let (uid, gid) = ownership(uid, gid);
    Ok(host_path_unit(state, path, move |path| {
        op(&path, Some(uid), Some(gid)).map_err(fs_error)
    }))
}

#[cfg(unix)]
#[op2]
pub(super) fn op_fs_chown(
    state: &OpState,
    path: OpValue,
    #[smi] uid: i32,
    #[smi] gid: i32,
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    let (uid, gid) = ownership(uid, gid);
    std::os::unix::fs::chown(&path, Some(uid), Some(gid)).map_err(fs_error)
}

#[cfg(unix)]
pub(super) const fn op_fs_chown_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_chown_async",
        |ctx, state, args| {
            host_chown_async(ctx, state, args, |path, uid, gid| {
                std::os::unix::fs::chown(path, uid, gid)
            })
        },
        true,
    )
}

#[cfg(unix)]
#[op2]
pub(super) fn op_fs_lchown(
    state: &OpState,
    path: OpValue,
    #[smi] uid: i32,
    #[smi] gid: i32,
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    let (uid, gid) = ownership(uid, gid);
    std::os::unix::fs::lchown(&path, Some(uid), Some(gid)).map_err(fs_error)
}

#[cfg(unix)]
pub(super) const fn op_fs_lchown_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_lchown_async",
        |ctx, state, args| {
            host_chown_async(ctx, state, args, |path, uid, gid| {
                std::os::unix::fs::lchown(path, uid, gid)
            })
        },
        true,
    )
}

#[cfg(unix)]
#[op2]
pub(super) fn op_fs_fchown(
    state: &OpState,
    #[smi] fd: i32,
    #[smi] uid: i32,
    #[smi] gid: i32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    check_not_closing(state, fd)?;
    fchown_fd(fd, uid, gid)
}

#[cfg(unix)]
pub(super) const fn op_fs_fchown_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_fchown_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let uid = i32::from_qjs(ctx, qjs_arg(args, 1))?;
            let gid = i32::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(host_fd_unit(state, fd, false, move |file| {
                fchown_fd(file.as_raw_fd(), uid, gid)
            }))
        },
        true,
    )
}

#[cfg(windows)]
fn noop_path_chown_async(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
    follow_links: bool,
) -> Result<DirectOpFuture, JsError> {
    let path = FsPath::from_qjs(ctx, qjs_arg(args, 0))?.0;
    let _uid = i32::from_qjs(ctx, qjs_arg(args, 1))?;
    let _gid = i32::from_qjs(ctx, qjs_arg(args, 2))?;
    Ok(host_path_unit(state, path, move |path| {
        if follow_links {
            std::fs::metadata(&path).map(|_| ()).map_err(fs_error)
        } else {
            std::fs::symlink_metadata(&path)
                .map(|_| ())
                .map_err(fs_error)
        }
    }))
}

#[cfg(windows)]
#[op2]
pub(super) fn op_fs_chown(
    state: &OpState,
    path: OpValue,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::metadata(&path).map(|_| ()).map_err(fs_error)
}

#[cfg(windows)]
pub(super) const fn op_fs_chown_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_chown_async",
        |ctx, state, args| noop_path_chown_async(ctx, state, args, true),
        true,
    )
}

#[cfg(windows)]
#[op2]
pub(super) fn op_fs_lchown(
    state: &OpState,
    path: OpValue,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    let path = path_from_op_value(path)?;
    if is_virtual_path(state, &path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::symlink_metadata(&path)
        .map(|_| ())
        .map_err(fs_error)
}

#[cfg(windows)]
pub(super) const fn op_fs_lchown_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_lchown_async",
        |ctx, state, args| noop_path_chown_async(ctx, state, args, false),
        true,
    )
}

#[cfg(windows)]
#[op2]
pub(super) fn op_fs_fchown(
    state: &OpState,
    #[smi] fd: i32,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let _file = borrowed_checked(state, fd)?;
    Ok(())
}

#[cfg(windows)]
pub(super) const fn op_fs_fchown_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_fchown_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let _uid = i32::from_qjs(ctx, qjs_arg(args, 1))?;
            let _gid = i32::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(host_fd_unit(state, fd, false, |_file| Ok(())))
        },
        true,
    )
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::path::Path;
    use std::sync::Arc;

    use thinpack_core::uv::{UV_EEXIST, UV_EINVAL, UV_ENOENT, UV_ENOTDIR, UV_EROFS};
    use thinpack_core::{VirtualEntry, VirtualFiles, VirtualStat};
    use thinpack_ops::OpState;

    use crate::VirtualMount;

    use super::super::payload_mount;
    use super::{
        W_OK, access_virtual, copy_file_bytes, mkdir_virtual, random_suffix, read_directory,
        read_virtual_directory, readlink_virtual, resolve_virtual_copy, sort_entries_by_name,
    };

    #[test]
    fn sort_entries_by_name_matches_byte_order() {
        for input in [
            vec![],
            vec![("only", 1)],
            vec![("b", 1), ("a", 2)],
            vec![("z", 1), ("a", 2), ("m", 1), ("B", 1), ("a0", 1), ("_", 2)],
            vec![
                ("e", 1),
                ("d", 1),
                ("c", 1),
                ("b", 1),
                ("a", 1),
                ("f", 2),
                ("0", 1),
            ],
        ] {
            let mut actual: Vec<(Vec<u8>, u8)> = input
                .iter()
                .map(|&(name, kind)| (name.as_bytes().to_vec(), kind))
                .collect();
            let mut expected = actual.clone();
            expected.sort_by(|left, right| left.0.as_slice().cmp(right.0.as_slice()));
            sort_entries_by_name(&mut actual);
            assert_eq!(actual, expected);
        }
    }

    #[derive(Debug)]
    struct TestVirtualFiles;

    impl VirtualFiles for TestVirtualFiles {
        fn read(&self, path: &str) -> Option<Vec<u8>> {
            matches!(path, "/__thinpack__/hello.txt" | "/__thinpack__/link.txt")
                .then(|| b"virtual payload".to_vec())
        }

        fn read_cow(&self, path: &str) -> Option<Cow<'_, [u8]>> {
            self.read(path).map(Cow::Owned)
        }

        fn stat(&self, path: &str) -> Option<VirtualStat> {
            match path {
                "/__thinpack__" => Some(VirtualStat {
                    len: 0,
                    is_file: false,
                    is_dir: true,
                    is_symlink: false,
                    ino: 1,
                }),
                "/__thinpack__/hello.txt" | "/__thinpack__/link.txt" => Some(VirtualStat {
                    len: 15,
                    is_file: true,
                    is_dir: false,
                    is_symlink: false,
                    ino: 2,
                }),
                _ => None,
            }
        }

        fn lstat(&self, path: &str) -> Option<VirtualStat> {
            if path == "/__thinpack__/link.txt" {
                return Some(VirtualStat {
                    len: "/__thinpack__/hello.txt".len() as u64,
                    is_file: false,
                    is_dir: false,
                    is_symlink: true,
                    ino: 3,
                });
            }
            self.stat(path)
        }

        fn readlink(&self, path: &str) -> Option<&str> {
            (path == "/__thinpack__/link.txt").then_some("/__thinpack__/hello.txt")
        }

        fn realpath(&self, path: &str) -> Option<String> {
            match path {
                "/__thinpack__" => Some("/__thinpack__".to_owned()),
                "/__thinpack__/hello.txt" | "/__thinpack__/link.txt" => {
                    Some("/__thinpack__/hello.txt".to_owned())
                }
                _ => None,
            }
        }

        fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>> {
            (path == "/__thinpack__").then(|| {
                vec![
                    VirtualEntry {
                        name: "hello.txt".to_owned(),
                        is_dir: false,
                        is_symlink: false,
                    },
                    VirtualEntry {
                        name: "link.txt".to_owned(),
                        is_dir: false,
                        is_symlink: true,
                    },
                ]
            })
        }
    }

    fn state_with_mount() -> OpState {
        let mut state = OpState::default();
        state.put(VirtualMount::new(Arc::new(TestVirtualFiles)));
        state
    }

    #[test]
    fn virtual_directory_allows_traverse_and_rejects_write() {
        let state = state_with_mount();
        let x_ok = 1;
        let r_ok = 4;
        assert!(
            access_virtual(&state, Path::new("/__thinpack__"), x_ok)
                .expect("virtual dir exists")
                .is_ok()
        );
        assert!(
            access_virtual(&state, Path::new("/__thinpack__"), r_ok | x_ok)
                .expect("virtual dir exists")
                .is_ok()
        );
        let write_error = access_virtual(&state, Path::new("/__thinpack__"), W_OK)
            .expect("virtual dir exists")
            .expect_err("write access to virtual dir must fail");
        assert_eq!(write_error.get_message(), UV_EROFS.to_string());
    }

    #[test]
    fn virtual_mkdir_and_copy_helpers_match_async_semantics() {
        let state = state_with_mount();
        assert_eq!(
            mkdir_virtual(&state, Path::new("/__thinpack__"), true)
                .expect("virtual dir")
                .expect("recursive mkdir on existing virtual dir succeeds"),
            ""
        );
        let non_recursive = mkdir_virtual(&state, Path::new("/__thinpack__"), false)
            .expect("virtual dir")
            .expect_err("non-recursive mkdir on existing virtual dir fails");
        assert_eq!(non_recursive.get_message(), UV_EEXIST.to_string());

        let ro_dest = resolve_virtual_copy(
            &state,
            Path::new("/__thinpack__/hello.txt"),
            Path::new("/__thinpack__/hello.txt"),
        )
        .expect_err("copying onto virtual destination must fail");
        assert_eq!(ro_dest.get_message(), UV_EROFS.to_string());

        let temp_dir = std::env::temp_dir().join(format!(
            "thinpack-fs-test-{}",
            random_suffix().expect("random suffix")
        ));
        std::fs::create_dir(&temp_dir).expect("create temp dir");
        let dest = temp_dir.join("copied.txt");

        let contents = resolve_virtual_copy(&state, Path::new("/__thinpack__/hello.txt"), &dest)
            .expect("virtual source resolves");
        assert_eq!(contents.as_deref(), Some(b"virtual payload".as_slice()));
        copy_file_bytes(
            Path::new("/__thinpack__/hello.txt"),
            &dest,
            0,
            contents.as_deref(),
        )
        .expect("copy virtual file to host");
        assert_eq!(
            std::fs::read(&dest).expect("read copied file"),
            b"virtual payload"
        );

        let listed = read_directory(&temp_dir, true).expect("readdir with types");
        assert_eq!(listed, b"copied.txt\0\x01");

        std::fs::remove_dir_all(&temp_dir).expect("cleanup temp dir");
    }

    #[test]
    fn missing_virtual_paths_are_answered_by_the_mount() {
        let state = state_with_mount();
        assert!(payload_mount(&state, Path::new("/__thinpack__/missing")).is_some());
        assert!(payload_mount(&state, Path::new("/__thinpack__/missing/../data.txt")).is_some());
        assert!(payload_mount(&state, Path::new("/__thinpack__/../etc")).is_none());
        assert!(payload_mount(&state, Path::new("/app/foo.txt")).is_none());
        assert!(payload_mount(&state, Path::new("/etc/passwd")).is_none());

        let missing_access = access_virtual(&state, Path::new("/__thinpack__/missing"), 0)
            .expect("the path is in the virtual root")
            .expect_err("missing virtual path must fail");
        assert_eq!(missing_access.get_message(), UV_ENOENT.to_string());

        let missing_mkdir = mkdir_virtual(&state, Path::new("/__thinpack__/new"), true)
            .expect("the path is in the virtual root")
            .expect_err("creating in the payload must fail");
        assert_eq!(missing_mkdir.get_message(), UV_EROFS.to_string());

        let (mount, _) = payload_mount(&state, Path::new("/__thinpack__/missing")).expect("mount");
        let missing_readdir = read_virtual_directory(mount, "/__thinpack__/missing", false)
            .expect_err("missing virtual directory must fail");
        assert_eq!(missing_readdir.get_message(), UV_ENOENT.to_string());

        let (mount, _) =
            payload_mount(&state, Path::new("/__thinpack__/hello.txt")).expect("mount");
        let file_readdir = read_virtual_directory(mount, "/__thinpack__/hello.txt", false)
            .expect_err("a virtual file is not a directory");
        assert_eq!(file_readdir.get_message(), UV_ENOTDIR.to_string());

        let virtual_destination = resolve_virtual_copy(
            &state,
            Path::new("/__thinpack__/hello.txt"),
            Path::new("/__thinpack__/new"),
        )
        .expect_err("copying into the payload must fail");
        assert_eq!(virtual_destination.get_message(), UV_EROFS.to_string());

        let missing_source = resolve_virtual_copy(
            &state,
            Path::new("/__thinpack__/missing"),
            Path::new("/tmp/thinpack-fs-unused-destination"),
        )
        .expect_err("missing virtual source must fail");
        assert_eq!(missing_source.get_message(), UV_ENOENT.to_string());
    }

    #[test]
    fn virtual_symlinks_answer_readlink_realpath_lstat_and_readdir() {
        let state = state_with_mount();
        let (mount, _) = payload_mount(&state, Path::new("/__thinpack__/link.txt")).expect("mount");

        assert_eq!(
            readlink_virtual(mount, "/__thinpack__/link.txt").expect("symlink target"),
            b"/__thinpack__/hello.txt"
        );
        let non_link = readlink_virtual(mount, "/__thinpack__/hello.txt")
            .expect_err("readlink on regular file fails with EINVAL");
        assert_eq!(non_link.get_message(), UV_EINVAL.to_string());
        let missing = readlink_virtual(mount, "/__thinpack__/missing")
            .expect_err("readlink on missing path fails with ENOENT");
        assert_eq!(missing.get_message(), UV_ENOENT.to_string());

        assert_eq!(
            mount.realpath("/__thinpack__/link.txt").as_deref(),
            Some("/__thinpack__/hello.txt")
        );
        assert!(mount.realpath("/__thinpack__/missing").is_none());

        let lstat = mount.lstat("/__thinpack__/link.txt").expect("lstat");
        assert!(lstat.is_symlink && !lstat.is_file && !lstat.is_dir);
        let stat = mount.stat("/__thinpack__/link.txt").expect("stat");
        assert!(stat.is_file && !stat.is_symlink);

        let listed = read_virtual_directory(mount, "/__thinpack__", true).expect("readdir");
        assert_eq!(listed, b"hello.txt\0\x01link.txt\0\x03");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn non_utf8_paths_roundtrip_losslessly_in_rust_helpers() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt as _;

        let temp_dir = std::env::temp_dir().join(format!(
            "thinpack-fs-nonutf8-{}",
            random_suffix().expect("random suffix")
        ));
        std::fs::create_dir(&temp_dir).expect("create temp dir");

        let raw_name = b"bad_\xff_name.txt";
        let file_path = temp_dir.join(OsStr::from_bytes(raw_name));
        std::fs::write(&file_path, b"raw-ok").expect("write non-utf8 file");

        let listed_names = read_directory(&temp_dir, false).expect("readdir without types");
        assert_eq!(listed_names, b"bad_\xff_name.txt\0");

        let listed_typed = read_directory(&temp_dir, true).expect("readdir with types");
        assert_eq!(listed_typed, b"bad_\xff_name.txt\0\x01");

        let resolved = super::realpath(&file_path).expect("realpath non-utf8");
        assert!(resolved.ends_with(b"/bad_\xff_name.txt"));
        assert!(!resolved.windows(3).any(|w| w == [0xef, 0xbf, 0xbd]));

        let link_path = temp_dir.join(OsStr::from_bytes(b"link_\xfe.txt"));
        std::os::unix::fs::symlink(&file_path, &link_path).expect("create non-utf8 symlink");
        let link_target = std::fs::read_link(&link_path).expect("readlink");
        assert_eq!(
            super::os_str_to_bytes(link_target.as_os_str()),
            file_path.as_os_str().as_bytes()
        );

        let prefix = temp_dir.join(OsStr::from_bytes(b"tmp_\xfd_"));
        let created = super::mkdtemp(&prefix).expect("mkdtemp non-utf8 prefix");
        assert!(created.starts_with(prefix.as_os_str().as_bytes()));
        assert_eq!(created.len(), prefix.as_os_str().as_bytes().len() + 6);
        assert!(Path::new(OsStr::from_bytes(&created)).is_dir());

        std::fs::remove_dir_all(&temp_dir).expect("cleanup temp dir");
    }
}
