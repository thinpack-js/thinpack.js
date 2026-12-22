use std::cell::RefCell;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::mem::ManuallyDrop;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::fs::{FileExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::rc::Rc;
#[cfg(windows)]
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

#[cfg(windows)]
use rustc_hash::FxHashSet;
use thinpack_core::spawn_blocking;
use thinpack_core::uv::{UV_EBADF, UV_EFBIG, UV_EIO, UV_EISDIR, UV_ENOENT, UV_EROFS};
use thinpack_ops::{JsBuffer, JsErrorBox, OpState, op2};

use crate::virtual_mount::VirtualMount;

use super::{errno_error, fs_error, is_virtual_path, mount, payload_mount};

// Match the host `O_*` constants exposed by `op_binding_fs_flags` in
// `thinpack-node-internals/src/ops.rs`.
#[cfg(unix)]
use libc::{O_ACCMODE, O_APPEND, O_CREAT, O_EXCL, O_TRUNC};
#[cfg(windows)]
const O_ACCMODE: i32 = 3;
#[cfg(windows)]
const O_CREAT: i32 = 0x0100;
#[cfg(windows)]
const O_EXCL: i32 = 0x0400;
#[cfg(windows)]
const O_TRUNC: i32 = 0x0200;
#[cfg(windows)]
const O_APPEND: i32 = 0x0008;
#[cfg(unix)]
const TRANSLATED_FLAGS: i32 = O_ACCMODE | O_CREAT | O_EXCL | O_TRUNC | O_APPEND;
const MAX_UTF8_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024 - 1;

#[cfg(unix)]
pub(super) fn borrowed(fd: i32) -> Result<ManuallyDrop<File>, JsErrorBox> {
    if fd < 0 {
        return Err(errno_error(UV_EBADF));
    }
    // SAFETY: `fd` is non-negative (so never the `-1` niche of `OwnedFd`) and represents an open
    // descriptor owned by the caller. `ManuallyDrop` keeps ownership with the caller.
    Ok(ManuallyDrop::new(unsafe { File::from_raw_fd(fd) }))
}

#[cfg(windows)]
fn open_fds() -> MutexGuard<'static, FxHashSet<i32>> {
    // Track open host CRT descriptors so invalid or double-closed fds return
    // `UV_EBADF` instead of triggering UCRT's invalid-parameter process abort.
    static OPEN_FDS: LazyLock<Mutex<FxHashSet<i32>>> =
        LazyLock::new(|| Mutex::new([0, 1, 2].into_iter().collect()));
    OPEN_FDS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(windows)]
pub(super) fn borrowed(fd: i32) -> Result<ManuallyDrop<File>, JsErrorBox> {
    if fd < 0 || !open_fds().contains(&fd) {
        return Err(errno_error(UV_EBADF));
    }
    // SAFETY: `fd` is non-negative and tracked as open; `_get_osfhandle` maps
    // an open CRT descriptor to its OS handle or returns `-1` if invalid.
    let handle = unsafe { libc::get_osfhandle(fd) };
    if handle == -1 || handle == 0 {
        return Err(errno_error(UV_EBADF));
    }
    // SAFETY: `handle` is non-null and not `INVALID_HANDLE_VALUE`, and belongs to the open CRT
    // descriptor; `ManuallyDrop` keeps the handle open.
    Ok(ManuallyDrop::new(unsafe {
        File::from_raw_handle(handle as _)
    }))
}

fn open(path: &str, flags: i32, mode: u32) -> io::Result<File> {
    let mut options = OpenOptions::new();
    match flags & O_ACCMODE {
        1 => options.write(true),
        2 => options.read(true).write(true),
        _ => options.read(true),
    }
    .create(flags & O_CREAT != 0)
    .truncate(flags & O_TRUNC != 0)
    .append(flags & O_APPEND != 0);
    if flags & O_EXCL != 0 {
        options.create_new(true);
    }
    #[cfg(unix)]
    {
        options.mode(mode).custom_flags(flags & !TRANSLATED_FLAGS);
    }
    #[cfg(windows)]
    {
        let _ = mode;
    }
    options.open(path)
}

const fn opens_readonly(flags: i32) -> bool {
    flags & O_ACCMODE == 0 && flags & (O_CREAT | O_TRUNC | O_APPEND | O_EXCL) == 0
}

fn open_virtual(state: &OpState, path: &str, flags: i32) -> Option<Result<i32, JsErrorBox>> {
    let mount = payload_mount(state, path)?;
    if !opens_readonly(flags) {
        return Some(Err(errno_error(UV_EROFS)));
    }
    Some(mount.stat(path).map_or_else(
        || Err(errno_error(UV_ENOENT)),
        |_| mount.open(path).ok_or_else(|| errno_error(UV_EIO)),
    ))
}

#[cfg_attr(
    unix,
    expect(
        clippy::unnecessary_wraps,
        reason = "converting a Windows handle to a CRT descriptor can fail"
    )
)]
fn into_fd(file: File) -> Result<i32, JsErrorBox> {
    #[cfg(unix)]
    {
        Ok(ManuallyDrop::new(file).as_raw_fd())
    }
    #[cfg(windows)]
    {
        let handle = file.as_raw_handle();
        // SAFETY: the handle belongs to `file`; `_open_osfhandle` transfers its ownership
        // to the returned CRT descriptor.
        let fd = unsafe { libc::open_osfhandle(handle as _, 0) };
        if fd == -1 {
            return Err(fs_error(io::Error::last_os_error()));
        }
        std::mem::forget(file);
        open_fds().insert(fd);
        Ok(fd)
    }
}

fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    {
        FileExt::read_at(file, buffer, offset)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::FileExt::seek_read(file, buffer, offset)
    }
}

fn write_at(file: &File, buffer: &[u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    {
        FileExt::write_at(file, buffer, offset)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::FileExt::seek_write(file, buffer, offset)
    }
}

fn bytes_to_utf8_lossy(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

fn read_all_utf8(mut file: &File) -> Result<String, JsErrorBox> {
    let size = file.metadata().map_err(fs_error)?.len();
    if size > MAX_UTF8_FILE_BYTES {
        return Err(errno_error(UV_EFBIG));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "size is bounded by MAX_UTF8_FILE_BYTES (2 GiB - 1), which fits a 32-bit usize"
    )]
    let mut bytes = Vec::with_capacity(size as usize);
    file.read_to_end(&mut bytes).map_err(fs_error)?;
    Ok(bytes_to_utf8_lossy(bytes))
}

/// Byte counts reported back to JS, which types them as 32-bit like Node's fs binding.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the op ABI reports transferred byte counts as u32, matching Node's fs binding"
)]
const fn byte_count(transferred: usize) -> u32 {
    transferred as u32
}

/// File offsets arrive from JS as `f64`; callers have already rejected or clamped negatives.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "every caller proves the offset non-negative first, so the saturating float to integer cast is the conversion libuv performs for JS numbers"
)]
const fn file_offset(position: f64) -> u64 {
    position as u64
}

fn read_virtual(
    state: &OpState,
    fd: i32,
    buffer: &mut [u8],
    position: f64,
) -> Result<u32, JsErrorBox> {
    mount(state)
        .and_then(|mount| mount.read_at(fd, buffer, position))
        .map(byte_count)
        .ok_or_else(|| errno_error(UV_EIO))
}

fn read_fd(mut file: &File, buffer: &mut [u8], position: f64) -> Result<u32, JsErrorBox> {
    let read = if position < 0.0 {
        file.read(buffer)
    } else {
        read_at(file, buffer, file_offset(position))
    };
    read.map(byte_count).map_err(fs_error)
}

fn write_fd(mut file: &File, buffer: &[u8], position: f64) -> Result<u32, JsErrorBox> {
    let written = if position < 0.0 {
        file.write(buffer)
    } else {
        write_at(file, buffer, file_offset(position))
    };
    written.map(byte_count).map_err(fs_error)
}

fn close_fd(state: &OpState, fd: i32) -> Result<(), JsErrorBox> {
    if fd < 0 {
        return Err(errno_error(UV_EBADF));
    }
    if VirtualMount::is_virtual_fd(fd) {
        return if mount(state).is_some_and(|mount| mount.close(fd)) {
            Ok(())
        } else {
            Err(errno_error(UV_EBADF))
        };
    }
    #[cfg(unix)]
    {
        // SAFETY: `fd` is non-negative; POSIX `close(2)` handles any non-negative descriptor
        // and reports `EBADF` if it is not open.
        if unsafe { libc::close(fd) } == -1 {
            return Err(fs_error(io::Error::last_os_error()));
        }
    }
    #[cfg(windows)]
    {
        if !open_fds().remove(&fd) {
            return Err(errno_error(UV_EBADF));
        }
        // The CRT descriptor owns the handle; `_close` releases both.
        // SAFETY: `fd` is non-negative and was tracked as open until removed above.
        if unsafe { libc::close(fd) } == -1 {
            return Err(errno_error(UV_EBADF));
        }
    }
    Ok(())
}

#[op2]
pub(super) fn op_fs_open(
    state: &OpState,
    #[string] path: &str,
    flags: i32,
    mode: u32,
) -> Result<i32, JsErrorBox> {
    if let Some(fd) = open_virtual(state, path, flags) {
        return fd;
    }
    into_fd(open(path, flags, mode).map_err(fs_error)?)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_open_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    flags: i32,
    mode: u32,
) -> Result<i32, JsErrorBox> {
    if let Some(fd) = open_virtual(&state.borrow(), &path, flags) {
        return fd;
    }
    let file = spawn_blocking(move || open(&path, flags, mode).map_err(fs_error)).await??;
    into_fd(file)
}

#[op2]
pub(super) fn op_fs_close(state: &OpState, fd: i32) -> Result<(), JsErrorBox> {
    close_fd(state, fd)
}

#[op2]
pub(super) fn op_fs_read(
    state: &OpState,
    fd: i32,
    #[buffer] buffer: &mut [u8],
    position: f64,
) -> Result<u32, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return read_virtual(state, fd, buffer, position);
    }
    let file = borrowed(fd)?;
    read_fd(&file, buffer, position)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_fs_read_async(
    state: Rc<RefCell<OpState>>,
    fd: i32,
    length: u32,
    position: f64,
) -> Result<Vec<u8>, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        let mut buffer = vec![0; length as usize];
        let read = read_virtual(&state.borrow(), fd, &mut buffer, position)?;
        buffer.truncate(read as usize);
        return Ok(buffer);
    }
    let file = borrowed(fd)?.try_clone().map_err(fs_error)?;
    spawn_blocking(move || {
        let mut buffer = vec![0; length as usize];
        let read = read_fd(&file, &mut buffer, position)?;
        buffer.truncate(read as usize);
        Ok(buffer)
    })
    .await?
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used directly as a Result::map_err adapter"
)]
fn fs_read_error(error: JsErrorBox) -> JsErrorBox {
    JsErrorBox::new("FsReadError", error.get_message())
}

fn read_virtual_utf8(mount: &VirtualMount, path: &str, flags: i32) -> Result<String, JsErrorBox> {
    if !opens_readonly(flags) {
        return Err(errno_error(UV_EROFS));
    }
    let stat = mount.stat(path).ok_or_else(|| errno_error(UV_ENOENT))?;
    if !stat.is_file {
        return Err(fs_read_error(errno_error(UV_EISDIR)));
    }
    if stat.len > MAX_UTF8_FILE_BYTES {
        return Err(fs_read_error(errno_error(UV_EFBIG)));
    }
    let bytes = mount
        .read(path)
        .ok_or_else(|| fs_read_error(errno_error(UV_EIO)))?;
    Ok(bytes_to_utf8_lossy(bytes))
}

#[op2]
#[string]
pub(super) fn op_fs_read_all_utf8(state: &OpState, fd: i32) -> Result<String, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        let bytes = mount(state)
            .and_then(|mount| mount.read_to_end(fd))
            .ok_or_else(|| errno_error(UV_EIO))?;
        return Ok(bytes_to_utf8_lossy(bytes));
    }
    let file = borrowed(fd)?;
    read_all_utf8(&file)
}

#[op2]
#[string]
pub(super) fn op_fs_read_file_utf8(
    state: &OpState,
    #[string] path: &str,
    flags: i32,
) -> Result<String, JsErrorBox> {
    if let Some(mount) = payload_mount(state, path) {
        return read_virtual_utf8(mount, path, flags);
    }
    let file = open(path, flags, 0o666).map_err(fs_error)?;
    read_all_utf8(&file).map_err(fs_read_error)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_fs_read_file_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    flags: i32,
) -> Result<Vec<u8>, JsErrorBox> {
    let virtual_result = {
        let state = state.borrow();
        payload_mount(&state, &path).map(|mount| {
            if !opens_readonly(flags) {
                return Err(errno_error(UV_EROFS));
            }
            mount.read(&path).ok_or_else(|| errno_error(UV_ENOENT))
        })
    };
    if let Some(result) = virtual_result {
        return result;
    }
    spawn_blocking(move || {
        let file = open(&path, flags, 0o666).map_err(fs_error)?;
        let length = file.metadata().map_err(fs_error)?.len();
        let capacity = usize::try_from(length).map_err(|_| errno_error(UV_EFBIG))?;
        let mut bytes = Vec::with_capacity(capacity);
        (&file).read_to_end(&mut bytes).map_err(fs_error)?;
        Ok(bytes)
    })
    .await?
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_fs_read_fd_async(
    state: Rc<RefCell<OpState>>,
    fd: i32,
) -> Result<Vec<u8>, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return mount(&state.borrow())
            .and_then(|mount| mount.read_to_end(fd))
            .ok_or_else(|| errno_error(UV_EIO));
    }
    let file = borrowed(fd)?.try_clone().map_err(fs_error)?;
    spawn_blocking(move || {
        let mut bytes = Vec::new();
        (&file).read_to_end(&mut bytes).map_err(fs_error)?;
        Ok(bytes)
    })
    .await?
}

#[op2(async(lazy))]
pub(super) async fn op_fs_write_file_async(
    state: Rc<RefCell<OpState>>,
    #[string] path: String,
    flags: i32,
    mode: u32,
    #[buffer] data: JsBuffer,
) -> Result<(), JsErrorBox> {
    if is_virtual_path(&state.borrow(), &path) {
        return Err(errno_error(UV_EROFS));
    }
    let data = data.into_vec();
    spawn_blocking(move || {
        let file = open(&path, flags, mode).map_err(fs_error)?;
        (&file).write_all(&data).map_err(fs_error)
    })
    .await?
}

#[op2]
pub(super) fn op_fs_write(
    fd: i32,
    #[buffer] buffer: &[u8],
    position: f64,
) -> Result<u32, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let file = borrowed(fd)?;
    write_fd(&file, buffer, position)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_write_async(
    fd: i32,
    #[buffer(copy)] buffer: Vec<u8>,
    position: f64,
) -> Result<u32, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let file = borrowed(fd)?.try_clone().map_err(fs_error)?;
    spawn_blocking(move || write_fd(&file, &buffer, position)).await?
}

#[op2]
pub(super) fn op_fs_write_all_utf8(fd: i32, #[string] data: &str) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    let file = borrowed(fd)?;
    (&*file).write_all(data.as_bytes()).map_err(fs_error)
}

#[op2]
pub(super) fn op_fs_fsync(fd: i32) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Ok(());
    }
    borrowed(fd)?.sync_all().map_err(fs_error)
}

#[op2]
pub(super) fn op_fs_fdatasync(fd: i32) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Ok(());
    }
    borrowed(fd)?.sync_data().map_err(fs_error)
}

#[op2(async(lazy))]
pub(super) async fn op_fs_fsync_async(fd: i32) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Ok(());
    }
    let file = borrowed(fd)?.try_clone().map_err(fs_error)?;
    spawn_blocking(move || file.sync_all().map_err(fs_error)).await?
}

#[op2(async(lazy))]
pub(super) async fn op_fs_fdatasync_async(fd: i32) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Ok(());
    }
    let file = borrowed(fd)?.try_clone().map_err(fs_error)?;
    spawn_blocking(move || file.sync_data().map_err(fs_error)).await?
}

#[op2]
pub(super) fn op_fs_ftruncate(fd: i32, length: f64) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    borrowed(fd)?
        .set_len(file_offset(length.max(0.0)))
        .map_err(fs_error)
}

#[cfg(test)]
mod tests {
    use thinpack_core::uv::UV_EBADF;
    use thinpack_ops::OpState;

    use super::{borrowed, bytes_to_utf8_lossy, close_fd};

    #[test]
    fn negative_fd_is_rejected_without_ub() {
        for fd in [-1, -42, i32::MIN] {
            let error = borrowed(fd).expect_err("negative fd must fail with EBADF");
            assert_eq!(error.get_class(), "FsError");
            assert_eq!(error.get_message(), UV_EBADF.to_string());
        }
    }

    #[test]
    fn close_rejects_negative_fd_with_ebadf() {
        let state = OpState::default();
        let error = close_fd(&state, -1).expect_err("closing -1 must fail with EBADF");
        assert_eq!(error.get_class(), "FsError");
        assert_eq!(error.get_message(), UV_EBADF.to_string());
    }

    #[test]
    fn utf8_conversion_reuses_valid_buffer_and_replaces_invalid() {
        let valid = b"hello thinpack".to_vec();
        let ptr = valid.as_ptr();
        let text = bytes_to_utf8_lossy(valid);
        assert_eq!(text, "hello thinpack");
        assert_eq!(text.as_ptr(), ptr);

        let invalid = vec![b'a', 0xff, b'b'];
        assert_eq!(bytes_to_utf8_lossy(invalid), "a\u{FFFD}b");
    }
}
