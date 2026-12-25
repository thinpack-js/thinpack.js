use std::borrow::Cow;
use std::cell::RefCell;
#[cfg(unix)]
use std::ffi::CString;
use std::fmt::Write as _;
#[cfg(unix)]
use std::fs::Permissions;
use std::fs::{DirBuilder, File, FileTimes, OpenOptions};
use std::io::{self, Write as _};
#[cfg(unix)]
use std::os::fd::AsRawFd as _;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use thinpack_core::spawn_blocking;
use thinpack_core::uv::{
    UV_EEXIST, UV_EINVAL, UV_EIO, UV_EISDIR, UV_ENOENT, UV_ENOTDIR, UV_ENOTSUP, UV_EROFS,
};
use thinpack_ops::{JsErrorBox, OpState, op2};

use crate::virtual_mount::{self, VirtualMount};

#[cfg(unix)]
use super::fd::check_not_closing;
use super::fd::{async_file, borrowed_checked};
use super::{errno_error, fs_error, is_virtual_path, payload_mount};

const COPYFILE_EXCL: u32 = 1;
const COPYFILE_FICLONE_FORCE: u32 = 4;
const UV_DIRENT_UNKNOWN: u32 = 0;
const UV_DIRENT_FILE: u32 = 1;
const UV_DIRENT_DIR: u32 = 2;
const UV_DIRENT_LINK: u32 = 3;
#[cfg(unix)]
const UV_DIRENT_FIFO: u32 = 4;
#[cfg(unix)]
const UV_DIRENT_SOCKET: u32 = 5;
#[cfg(unix)]
const UV_DIRENT_CHAR: u32 = 6;
#[cfg(unix)]
const UV_DIRENT_BLOCK: u32 = 7;
const W_OK: u32 = 2;

#[cfg(unix)]
fn dirent_type(file_type: std::fs::FileType) -> u32 {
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
fn dirent_type(file_type: std::fs::FileType) -> u32 {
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

fn read_directory(path: &str, with_types: bool) -> Result<String, JsErrorBox> {
    let directory = std::fs::read_dir(path).map_err(fs_error)?;
    let mut entries: Vec<(String, u32)> = Vec::new();
    for entry in directory {
        let entry = entry.map_err(fs_error)?;
        let name = entry.file_name().to_string_lossy().into_owned();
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
    entries.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    let extra = if with_types { 3 } else { 1 };
    let capacity: usize = entries.iter().map(|(name, _)| name.len() + extra).sum();
    let mut encoded = String::with_capacity(capacity);
    for (index, (name, kind)) in entries.iter().enumerate() {
        if index != 0 {
            encoded.push('\0');
        }
        encoded.push_str(name);
        if with_types {
            write!(encoded, "\0{kind}").expect("writing into a String");
        }
    }
    Ok(encoded)
}

fn read_virtual_directory(
    mount: &VirtualMount,
    path: &str,
    with_types: bool,
) -> Result<String, JsErrorBox> {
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
#[string]
pub(super) fn op_fs_readdir(
    state: &OpState,
    #[string] path: &str,
    with_types: bool,
) -> Result<String, JsErrorBox> {
    if let Some(mount) = payload_mount(state, path) {
        return read_virtual_directory(mount, path, with_types);
    }
    read_directory(path, with_types)
}

#[op2(async(lazy))]
#[string]
pub(super) async fn op_fs_readdir_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    with_types: bool,
) -> Result<String, JsErrorBox> {
    let virtual_result = {
        let state = state.borrow();
        payload_mount(&state, &path).map(|mount| read_virtual_directory(mount, &path, with_types))
    };
    if let Some(result) = virtual_result {
        return result;
    }
    spawn_blocking(move || read_directory(&path, with_types)).await?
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

fn make_directory(path: &str, mode: u32) -> Result<String, JsErrorBox> {
    let target = Path::new(path);
    match std::fs::metadata(target) {
        Ok(metadata) if metadata.is_dir() => return Ok(String::new()),
        Ok(_) => return Err(errno_error(UV_EEXIST)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(fs_error(error)),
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
            Err(error) => return Err(fs_error(error)),
        }
    }
    Ok(first_created.map_or_default(|directory| directory.to_string_lossy().into_owned()))
}

fn mkdir_virtual(
    state: &OpState,
    path: &str,
    recursive: bool,
) -> Option<Result<String, JsErrorBox>> {
    let mount = payload_mount(state, path)?;
    Some(match mount.stat(path) {
        Some(entry) if recursive && entry.is_dir => Ok(String::new()),
        Some(_) => Err(errno_error(UV_EEXIST)),
        None => Err(errno_error(UV_EROFS)),
    })
}

fn mkdir(path: &str, mode: u32, recursive: bool) -> Result<String, JsErrorBox> {
    if recursive {
        return make_directory(path, mode);
    }
    directory_builder(mode)
        .create(path)
        .map(|()| String::new())
        .map_err(fs_error)
}

#[op2]
#[string]
pub(super) fn op_fs_mkdir(
    state: &OpState,
    #[string] path: &str,
    mode: u32,
    recursive: bool,
) -> Result<String, JsErrorBox> {
    if let Some(result) = mkdir_virtual(state, path, recursive) {
        return result;
    }
    mkdir(path, mode, recursive)
}

#[op2(async(lazy))]
#[string]
pub(super) async fn op_fs_mkdir_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    mode: u32,
    recursive: bool,
) -> Result<String, JsErrorBox> {
    if let Some(result) = mkdir_virtual(&state.borrow(), &path, recursive) {
        return result;
    }
    spawn_blocking(move || mkdir(&path, mode, recursive)).await?
}

#[op2]
pub(super) fn op_fs_rmdir(state: &OpState, #[string] path: &str) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::remove_dir(path).map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_rmdir_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    spawn_blocking(move || std::fs::remove_dir(&path).map_err(fs_error)).await?
}

fn remove(path: &str, recursive: bool) -> Result<(), JsErrorBox> {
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
pub(super) fn op_fs_rm(
    state: &OpState,
    #[string] path: &str,
    recursive: bool,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    remove(path, recursive)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_rm_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    recursive: bool,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    spawn_blocking(move || remove(&path, recursive)).await?
}

#[op2]
pub(super) fn op_fs_unlink(state: &OpState, #[string] path: &str) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::remove_file(path).map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_unlink_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    spawn_blocking(move || std::fs::remove_file(&path).map_err(fs_error)).await?
}

#[op2]
pub(super) fn op_fs_rename(
    state: &OpState,
    #[string] old_path: &str,
    #[string] new_path: &str,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, old_path) || is_virtual_path(state, new_path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::rename(old_path, new_path).map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_rename_async(
    state: Rc<RefCell<OpState>>,
    #[string] old_path: String,
    #[string] new_path: String,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &old_path) || is_virtual_path(&state.borrow(), &new_path) {
        return Err(errno_error(UV_EROFS));
    }
    spawn_blocking(move || std::fs::rename(&old_path, &new_path).map_err(fs_error)).await?
}

fn resolve_virtual_copy_cow<'a>(
    state: &'a OpState,
    source: &str,
    destination: &str,
) -> Result<Option<Cow<'a, [u8]>>, JsErrorBox> {
    if is_virtual_path(state, destination) {
        return Err(errno_error(UV_EROFS));
    }
    let Some(mount) = payload_mount(state, source) else {
        return Ok(None);
    };
    mount
        .read_cow(source)
        .map(Some)
        .ok_or_else(|| errno_error(UV_ENOENT))
}

#[cfg(test)]
fn resolve_virtual_copy(
    state: &OpState,
    source: &str,
    destination: &str,
) -> Result<Option<Vec<u8>>, JsErrorBox> {
    resolve_virtual_copy_cow(state, source, destination).map(|opt| opt.map(Cow::into_owned))
}

fn open_copy_destination(destination: &str, mode: u32) -> Result<File, JsErrorBox> {
    let mut options = OpenOptions::new();
    options.write(true);
    if mode & COPYFILE_EXCL != 0 {
        options.create_new(true);
    } else {
        options.create(true).truncate(true);
    }
    options.open(destination).map_err(fs_error)
}

fn copy_file_bytes(
    source: &str,
    destination: &str,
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
        return std::fs::copy(source, destination)
            .map(|_| ())
            .map_err(fs_error);
    }
    let mut src = File::open(source).map_err(fs_error)?;
    let mut dest = open_copy_destination(destination, mode)?;
    io::copy(&mut src, &mut dest).map(|_| ()).map_err(fs_error)
}

#[op2]
pub(super) fn op_fs_copy_file(
    state: &OpState,
    #[string] source: &str,
    #[string] destination: &str,
    mode: u32,
) -> Result<(), JsErrorBox> {
    let virtual_contents = resolve_virtual_copy_cow(state, source, destination)?;
    copy_file_bytes(source, destination, mode, virtual_contents.as_deref())
}

#[op2(async(lazy))]
pub(super) async fn op_fs_copy_file_async(
    state: Rc<RefCell<OpState>>,
    #[string] source: String,
    #[string] destination: String,
    mode: u32,
) -> Result<(), JsErrorBox> {
    let virtual_contents =
        resolve_virtual_copy_cow(&state.borrow(), &source, &destination)?.map(Cow::into_owned);
    spawn_blocking(move || {
        copy_file_bytes(&source, &destination, mode, virtual_contents.as_deref())
    })
    .await?
}

#[cfg(unix)]
fn chmod(path: &str, mode: u32) -> io::Result<()> {
    std::fs::set_permissions(path, Permissions::from_mode(mode))
}

#[cfg(windows)]
fn chmod(path: &str, mode: u32) -> io::Result<()> {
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
pub(super) fn op_fs_chmod(
    state: &OpState,
    #[string] path: &str,
    mode: u32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    chmod(path, mode).map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_chmod_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    mode: u32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    spawn_blocking(move || chmod(&path, mode).map_err(fs_error)).await?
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
#[op2(async(lazy))]
pub(super) async fn op_fs_fchmod_async(
    state: Rc<RefCell<OpState>>,
    #[smi] fd: i32,
    #[smi] mode: u32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let file = async_file(&state.borrow(), fd)?;
    spawn_blocking(move || fchmod_fd(file.as_raw_fd(), mode)).await?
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
#[op2(async(lazy))]
pub(super) async fn op_fs_fchmod_async(
    state: Rc<RefCell<OpState>>,
    #[smi] fd: i32,
    #[smi] mode: u32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let file = async_file(&state.borrow(), fd)?;
    spawn_blocking(move || fchmod_file(&file, mode)).await?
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

#[op2]
pub(super) fn op_fs_utimes(
    state: &OpState,
    #[string] path: &str,
    atime: f64,
    mtime: f64,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::set_times(path, file_times(atime, mtime)?).map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_utimes_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    atime: f64,
    mtime: f64,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    let times = file_times(atime, mtime)?;
    spawn_blocking(move || std::fs::set_times(&path, times).map_err(fs_error)).await?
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

#[op2(async(lazy))]
pub(super) async fn op_fs_futimes_async(
    state: Rc<RefCell<OpState>>,
    #[smi] fd: i32,
    atime: f64,
    mtime: f64,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let times = file_times(atime, mtime)?;
    let file = async_file(&state.borrow(), fd)?;
    spawn_blocking(move || file.set_times(times).map_err(fs_error)).await?
}

#[op2]
pub(super) fn op_fs_lutimes(
    state: &OpState,
    #[string] path: &str,
    atime: f64,
    mtime: f64,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::set_times_nofollow(path, file_times(atime, mtime)?).map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_lutimes_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    atime: f64,
    mtime: f64,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    let times = file_times(atime, mtime)?;
    spawn_blocking(move || std::fs::set_times_nofollow(&path, times).map_err(fs_error)).await?
}

#[op2]
#[string]
pub(super) fn op_fs_readlink(state: &OpState, #[string] path: &str) -> Result<String, JsErrorBox> {
    if let Some(mount) = payload_mount(state, path) {
        return if mount.stat(path).is_some() {
            Err(errno_error(UV_EINVAL))
        } else {
            Err(errno_error(UV_ENOENT))
        };
    }
    std::fs::read_link(path)
        .map(|target: PathBuf| target.to_string_lossy().into_owned())
        .map_err(fs_error)
}

#[op2(async(lazy))]
#[string]
pub(super) async fn op_fs_readlink_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<String, JsErrorBox> {
    let virtual_result = {
        let state = state.borrow();
        payload_mount(&state, &path).map(|mount| {
            if mount.stat(&path).is_some() {
                Err(errno_error(UV_EINVAL))
            } else {
                Err(errno_error(UV_ENOENT))
            }
        })
    };
    if let Some(result) = virtual_result {
        return result;
    }
    spawn_blocking(move || {
        std::fs::read_link(&path)
            .map(|target: PathBuf| target.to_string_lossy().into_owned())
            .map_err(fs_error)
    })
    .await?
}

#[cfg(unix)]
fn symlink(target: &str, path: &str) -> io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

#[cfg(windows)]
fn symlink(target: &str, path: &str, target_is_dir: bool) -> io::Result<()> {
    if target_is_dir {
        std::os::windows::fs::symlink_dir(target, path)
    } else {
        std::os::windows::fs::symlink_file(target, path)
    }
}

#[op2]
pub(super) fn op_fs_symlink(
    state: &OpState,
    #[string] target: &str,
    #[string] path: &str,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    #[cfg(windows)]
    {
        let target_is_dir = payload_mount(state, target).map_or_else(
            || Path::new(target).is_dir(),
            |mount| mount.stat(target).is_some_and(|stat| stat.is_dir),
        );
        symlink(target, path, target_is_dir).map_err(fs_error)
    }
    #[cfg(not(windows))]
    symlink(target, path).map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_symlink_async(
    state: Rc<RefCell<OpState>>,
    #[string] target: String,
    #[string] path: String,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    #[cfg(windows)]
    let virtual_dir = payload_mount(&state.borrow(), &target)
        .map(|mount| mount.stat(&target).is_some_and(|stat| stat.is_dir));
    spawn_blocking(move || {
        #[cfg(windows)]
        {
            let target_is_dir = virtual_dir.unwrap_or_else(|| Path::new(&target).is_dir());
            symlink(&target, &path, target_is_dir).map_err(fs_error)
        }
        #[cfg(not(windows))]
        symlink(&target, &path).map_err(fs_error)
    })
    .await?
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

fn mkdtemp(prefix: &str) -> Result<String, JsErrorBox> {
    for _ in 0..16 {
        let candidate = format!(
            "{prefix}{}",
            random_suffix().map_err(|_| errno_error(UV_EIO))?
        );
        match directory_builder(0o700).create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(fs_error(error)),
        }
    }
    Err(errno_error(UV_EEXIST))
}

#[op2]
#[string]
pub(super) fn op_fs_mkdtemp(state: &OpState, #[string] prefix: &str) -> Result<String, JsErrorBox> {
    if is_virtual_path(state, prefix) {
        return Err(errno_error(UV_EROFS));
    }
    mkdtemp(prefix)
}

#[op2(async(lazy))]
#[string]
pub(super) async fn op_fs_mkdtemp_async(
    state: Rc<RefCell<OpState>>,
    #[string] prefix: String,
) -> Result<String, JsErrorBox> {
    if is_virtual_path(&state.borrow(), &prefix) {
        return Err(errno_error(UV_EROFS));
    }
    spawn_blocking(move || mkdtemp(&prefix)).await?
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

fn realpath(path: &str) -> Result<String, JsErrorBox> {
    std::fs::canonicalize(path)
        .map(host_path)
        .map(|resolved: PathBuf| resolved.to_string_lossy().into_owned())
        .map_err(fs_error)
}

#[op2]
#[string]
pub(super) fn op_fs_realpath(state: &OpState, #[string] path: &str) -> Result<String, JsErrorBox> {
    if let Some(mount) = payload_mount(state, path) {
        return if mount.stat(path).is_some() {
            Ok(path.to_owned())
        } else {
            Err(errno_error(UV_ENOENT))
        };
    }
    realpath(path)
}

#[op2(async(lazy))]
#[string]
pub(super) async fn op_fs_realpath_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
) -> Result<String, JsErrorBox> {
    let virtual_result = {
        let state = state.borrow();
        payload_mount(&state, &path).map(|mount| {
            if mount.stat(&path).is_some() {
                Ok(path.clone())
            } else {
                Err(errno_error(UV_ENOENT))
            }
        })
    };
    if let Some(result) = virtual_result {
        return result;
    }
    spawn_blocking(move || realpath(&path)).await?
}

fn access_virtual(state: &OpState, path: &str, mode: u32) -> Option<Result<(), JsErrorBox>> {
    let mount = payload_mount(state, path)?;
    if mount.stat(path).is_none() {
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
fn check_access(path: &str, mode: u32) -> Result<(), JsErrorBox> {
    let path = CString::new(path).map_err(|_| errno_error(UV_EINVAL))?;
    #[expect(
        clippy::cast_possible_wrap,
        reason = "access(2) takes the R_OK|W_OK|X_OK|F_OK bitmask, which never comes close to i32::MAX"
    )]
    let mode = mode as libc::c_int;
    // SAFETY: `path` is NUL-terminated; access(2) reads only it and the mode bitmask.
    if unsafe { libc::access(path.as_ptr(), mode) } == -1 {
        return Err(fs_error(io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(windows)]
fn check_access(path: &str, mode: u32) -> Result<(), JsErrorBox> {
    let metadata = std::fs::metadata(path).map_err(fs_error)?;
    if mode & W_OK != 0 && metadata.permissions().readonly() {
        return Err(fs_error(io::Error::from(io::ErrorKind::PermissionDenied)));
    }
    Ok(())
}

#[op2]
pub(super) fn op_fs_access(
    state: &OpState,
    #[string] path: &str,
    mode: Option<u32>,
) -> Result<(), JsErrorBox> {
    let mode = mode.unwrap_or(0);
    if let Some(result) = access_virtual(state, path, mode) {
        return result;
    }
    check_access(path, mode)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_access_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    mode: Option<u32>,
) -> Result<(), JsErrorBox> {
    let mode = mode.unwrap_or(0);
    if let Some(result) = access_virtual(&state.borrow(), &path, mode) {
        return result;
    }
    spawn_blocking(move || check_access(&path, mode)).await?
}

#[op2]
pub(super) fn op_fs_exists(state: &OpState, #[string] path: &str) -> bool {
    if let Some(mount) = payload_mount(state, path) {
        return mount.stat(path).is_some();
    }
    Path::new(path).exists()
}

#[op2]
pub(super) fn op_fs_link(
    state: &OpState,
    #[string] existing: &str,
    #[string] new_path: &str,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, existing) || is_virtual_path(state, new_path) {
        return Err(errno_error(UV_EROFS));
    }
    std::fs::hard_link(existing, new_path).map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_link_async(
    state: Rc<RefCell<OpState>>,
    #[string] existing: String,
    #[string] new_path: String,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &existing) || is_virtual_path(&state.borrow(), &new_path) {
        return Err(errno_error(UV_EROFS));
    }
    spawn_blocking(move || std::fs::hard_link(&existing, &new_path).map_err(fs_error)).await?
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
#[op2]
pub(super) fn op_fs_chown(
    state: &OpState,
    #[string] path: &str,
    #[smi] uid: i32,
    #[smi] gid: i32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    let (uid, gid) = ownership(uid, gid);
    std::os::unix::fs::chown(path, Some(uid), Some(gid)).map_err(fs_error)
}

#[cfg(unix)]
#[op2(async(lazy))]
pub(super) async fn op_fs_chown_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    #[smi] uid: i32,
    #[smi] gid: i32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    let (uid, gid) = ownership(uid, gid);
    spawn_blocking(move || std::os::unix::fs::chown(&path, Some(uid), Some(gid)).map_err(fs_error))
        .await?
}

#[cfg(unix)]
#[op2]
pub(super) fn op_fs_lchown(
    state: &OpState,
    #[string] path: &str,
    #[smi] uid: i32,
    #[smi] gid: i32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    let (uid, gid) = ownership(uid, gid);
    std::os::unix::fs::lchown(path, Some(uid), Some(gid)).map_err(fs_error)
}

#[cfg(unix)]
#[op2(async(lazy))]
pub(super) async fn op_fs_lchown_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    #[smi] uid: i32,
    #[smi] gid: i32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    let (uid, gid) = ownership(uid, gid);
    spawn_blocking(move || std::os::unix::fs::lchown(&path, Some(uid), Some(gid)).map_err(fs_error))
        .await?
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
#[op2(async(lazy))]
pub(super) async fn op_fs_fchown_async(
    state: Rc<RefCell<OpState>>,
    #[smi] fd: i32,
    #[smi] uid: i32,
    #[smi] gid: i32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let file = async_file(&state.borrow(), fd)?;
    spawn_blocking(move || fchown_fd(file.as_raw_fd(), uid, gid)).await?
}

#[cfg(windows)]
#[op2]
pub(super) fn op_fs_chown(
    state: &OpState,
    #[string] path: &str,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    Err(errno_error(UV_ENOTSUP))
}

#[cfg(windows)]
#[op2(async(lazy))]
pub(super) async fn op_fs_chown_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    Err(errno_error(UV_ENOTSUP))
}

#[cfg(windows)]
#[op2]
pub(super) fn op_fs_lchown(
    state: &OpState,
    #[string] path: &str,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(state, path) {
        return Err(errno_error(UV_EROFS));
    }
    Err(errno_error(UV_ENOTSUP))
}

#[cfg(windows)]
#[op2(async(lazy))]
pub(super) async fn op_fs_lchown_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    Err(errno_error(UV_ENOTSUP))
}

#[cfg(windows)]
#[op2]
pub(super) fn op_fs_fchown(
    #[smi] fd: i32,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    Err(errno_error(UV_ENOTSUP))
}

#[cfg(windows)]
#[op2(async(lazy))]
pub(super) async fn op_fs_fchown_async(
    _state: Rc<RefCell<OpState>>,
    #[smi] fd: i32,
    #[smi] _uid: i32,
    #[smi] _gid: i32,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    Err(errno_error(UV_ENOTSUP))
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::sync::Arc;

    use thinpack_core::uv::{UV_EEXIST, UV_ENOENT, UV_ENOTDIR, UV_EROFS};
    use thinpack_core::{VirtualEntry, VirtualFiles, VirtualStat};
    use thinpack_ops::OpState;

    use crate::VirtualMount;

    use super::super::payload_mount;
    use super::{
        W_OK, access_virtual, copy_file_bytes, mkdir_virtual, random_suffix, read_directory,
        read_virtual_directory, resolve_virtual_copy,
    };

    #[derive(Debug)]
    struct TestVirtualFiles;

    impl VirtualFiles for TestVirtualFiles {
        fn read(&self, path: &str) -> Option<Vec<u8>> {
            (path == "/__thinpack__/hello.txt").then(|| b"virtual payload".to_vec())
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
                }),
                "/__thinpack__/hello.txt" => Some(VirtualStat {
                    len: 15,
                    is_file: true,
                    is_dir: false,
                }),
                _ => None,
            }
        }

        fn entries(&self, path: &str) -> Option<Vec<VirtualEntry>> {
            (path == "/__thinpack__").then(|| {
                vec![VirtualEntry {
                    name: "hello.txt".to_owned(),
                    is_dir: false,
                }]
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
            access_virtual(&state, "/__thinpack__", x_ok)
                .expect("virtual dir exists")
                .is_ok()
        );
        assert!(
            access_virtual(&state, "/__thinpack__", r_ok | x_ok)
                .expect("virtual dir exists")
                .is_ok()
        );
        let write_error = access_virtual(&state, "/__thinpack__", W_OK)
            .expect("virtual dir exists")
            .expect_err("write access to virtual dir must fail");
        assert_eq!(write_error.get_message(), UV_EROFS.to_string());
    }

    #[test]
    fn virtual_mkdir_and_copy_helpers_match_async_semantics() {
        let state = state_with_mount();
        assert_eq!(
            mkdir_virtual(&state, "/__thinpack__", true)
                .expect("virtual dir")
                .expect("recursive mkdir on existing virtual dir succeeds"),
            ""
        );
        let non_recursive = mkdir_virtual(&state, "/__thinpack__", false)
            .expect("virtual dir")
            .expect_err("non-recursive mkdir on existing virtual dir fails");
        assert_eq!(non_recursive.get_message(), UV_EEXIST.to_string());

        let ro_dest =
            resolve_virtual_copy(&state, "/__thinpack__/hello.txt", "/__thinpack__/hello.txt")
                .expect_err("copying onto virtual destination must fail");
        assert_eq!(ro_dest.get_message(), UV_EROFS.to_string());

        let temp_dir = std::env::temp_dir().join(format!(
            "thinpack-fs-test-{}",
            random_suffix().expect("random suffix")
        ));
        std::fs::create_dir(&temp_dir).expect("create temp dir");
        let dest = temp_dir.join("copied.txt");
        let dest_str = dest.to_string_lossy().into_owned();

        let contents = resolve_virtual_copy(&state, "/__thinpack__/hello.txt", &dest_str)
            .expect("virtual source resolves");
        assert_eq!(contents.as_deref(), Some(b"virtual payload".as_slice()));
        copy_file_bytes("/__thinpack__/hello.txt", &dest_str, 0, contents.as_deref())
            .expect("copy virtual file to host");
        assert_eq!(
            std::fs::read(&dest).expect("read copied file"),
            b"virtual payload"
        );

        let listed = read_directory(temp_dir.to_str().expect("utf8 path"), true)
            .expect("readdir with types");
        let parts: Vec<&str> = listed.split('\0').collect();
        assert_eq!(parts, ["copied.txt", "1"]);

        std::fs::remove_dir_all(&temp_dir).expect("cleanup temp dir");
    }

    #[test]
    fn missing_virtual_paths_are_answered_by_the_mount() {
        let state = state_with_mount();
        assert!(payload_mount(&state, "/__thinpack__/missing").is_some());
        assert!(payload_mount(&state, "/__thinpack__/missing/../data.txt").is_some());
        assert!(payload_mount(&state, "/__thinpack__/../etc").is_none());
        assert!(payload_mount(&state, "/app/foo.txt").is_none());
        assert!(payload_mount(&state, "/etc/passwd").is_none());

        let missing_access = access_virtual(&state, "/__thinpack__/missing", 0)
            .expect("the path is in the virtual root")
            .expect_err("missing virtual path must fail");
        assert_eq!(missing_access.get_message(), UV_ENOENT.to_string());

        let missing_mkdir = mkdir_virtual(&state, "/__thinpack__/new", true)
            .expect("the path is in the virtual root")
            .expect_err("creating in the payload must fail");
        assert_eq!(missing_mkdir.get_message(), UV_EROFS.to_string());

        let mount = payload_mount(&state, "/__thinpack__/missing").expect("mount");
        let missing_readdir = read_virtual_directory(mount, "/__thinpack__/missing", false)
            .expect_err("missing virtual directory must fail");
        assert_eq!(missing_readdir.get_message(), UV_ENOENT.to_string());

        let mount = payload_mount(&state, "/__thinpack__/hello.txt").expect("mount");
        let file_readdir = read_virtual_directory(mount, "/__thinpack__/hello.txt", false)
            .expect_err("a virtual file is not a directory");
        assert_eq!(file_readdir.get_message(), UV_ENOTDIR.to_string());

        let virtual_destination =
            resolve_virtual_copy(&state, "/__thinpack__/hello.txt", "/__thinpack__/new")
                .expect_err("copying into the payload must fail");
        assert_eq!(virtual_destination.get_message(), UV_EROFS.to_string());

        let missing_source = resolve_virtual_copy(
            &state,
            "/__thinpack__/missing",
            "/tmp/thinpack-fs-unused-destination",
        )
        .expect_err("missing virtual source must fail");
        assert_eq!(missing_source.get_message(), UV_ENOENT.to_string());
    }
}
