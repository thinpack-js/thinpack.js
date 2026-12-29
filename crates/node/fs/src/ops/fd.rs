use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ops::Deref;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(unix)]
use std::os::unix::fs::{FileExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::{Arc, Weak};
#[cfg(windows)]
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use rustc_hash::FxHashMap;
#[cfg(windows)]
use rustc_hash::FxHashSet;
use thinpack_core::spawn_blocking;
use thinpack_core::uv::{UV_EBADF, UV_EFBIG, UV_EIO, UV_EISDIR, UV_ENOENT, UV_EROFS};
use thinpack_engine::{data_view_raw, typed_array_raw_inner};
use thinpack_ops::rquickjs::{Ctx, qjs};
use thinpack_ops::{
    DirectOpFuture, FromQjs, IntoOpError, IntoQjs, JsError, JsErrorBox, OpDecl, OpState,
    SharedOpState, op2, qjs_arg,
};

use crate::virtual_mount::VirtualMount;

use super::async_op::{
    FsOutput, FsStep, host_fd_u32, host_fd_unit, host_path_unit, lazy_op, ready_err,
};
use super::{errno_error, fs_error, mount, payload_mount};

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
const MAX_PREALLOC_READ_FD: usize = 64 * 1024 * 1024;
#[cfg(unix)]
const STACK_IOV_LIMIT: usize = 16;
#[cfg(unix)]
const MAX_IOV_CHUNK: usize = 1024;

#[cfg(unix)]
#[derive(Debug)]
pub(super) struct HostFile(File);

#[cfg(unix)]
impl HostFile {
    fn close(self) -> Result<(), JsErrorBox> {
        let fd = ManuallyDrop::new(self.0).as_raw_fd();
        // SAFETY: `self` was the sole owner of `fd` and `ManuallyDrop` disarms `File::drop`.
        if unsafe { libc::close(fd) } == -1 {
            return Err(fs_error(io::Error::last_os_error()));
        }
        Ok(())
    }
}

#[cfg(unix)]
impl Deref for HostFile {
    type Target = File;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(windows)]
#[derive(Debug)]
pub(super) struct HostFile {
    fd: i32,
    file: ManuallyDrop<File>,
    /// Serializes positioned (`seek_read`/`seek_write` + cursor restore) and
    /// sequential I/O on the same Windows handle so concurrent `fs.read` /
    /// `fs.write` ops cannot observe the temporary cursor shift of `OVERLAPPED` I/O.
    pos_lock: Mutex<()>,
    closed: bool,
}

#[cfg(windows)]
impl HostFile {
    fn lock_position(&self) -> MutexGuard<'_, ()> {
        self.pos_lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn close(mut self) -> Result<(), JsErrorBox> {
        self.closed = true;
        open_fds().remove(&self.fd);
        // SAFETY: `self.fd` owns the OS handle via `_open_osfhandle`; `_close` releases both.
        if unsafe { libc::close(self.fd) } == -1 {
            return Err(errno_error(UV_EBADF));
        }
        Ok(())
    }
}

#[cfg(windows)]
impl Drop for HostFile {
    fn drop(&mut self) {
        if !self.closed {
            self.closed = true;
            open_fds().remove(&self.fd);
            // SAFETY: `self.fd` owns the OS handle until this last reference drops.
            unsafe {
                libc::close(self.fd);
            }
        }
    }
}

#[cfg(windows)]
impl Deref for HostFile {
    type Target = File;

    fn deref(&self) -> &Self::Target {
        &self.file
    }
}

enum CloseWatch {
    /// Another async op still holds an `Arc<HostFile>`; closing happens on its drop.
    File(Weak<HostFile>),
    /// `op_fs_close_async` is closing the `HostFile` on the blocking pool.
    Pending(Weak<()>),
}

impl CloseWatch {
    fn is_alive(&self) -> bool {
        match self {
            Self::File(weak) => weak.strong_count() > 0,
            Self::Pending(weak) => weak.strong_count() > 0,
        }
    }
}

enum FdEntry {
    Open(Arc<HostFile>),
    /// Descriptor closed by JS while a worker thread still owns or is closing the `HostFile`.
    /// Prevents double-close or reuse of the underlying OS fd until the worker finishes.
    Closing(CloseWatch),
}

/// Per-isolate table of `Arc<HostFile>` descriptors opened through `node:fs`.
///
/// Sharing `Arc<HostFile>` across worker threads avoids `dup(2)` + `close(2)`
/// syscalls on every async fd operation while keeping descriptors alive until
/// any in-flight blocking task completes.
#[derive(Default)]
pub(crate) struct FdTable {
    entries: RefCell<FxHashMap<i32, FdEntry>>,
    closing_entries: Cell<usize>,
}

enum RemoveResult {
    CloseNow(HostFile),
    Deferred,
    AlreadyClosing,
    Untracked,
}

enum AsyncCloseResult {
    CloseOnPool(HostFile, Arc<()>),
    Deferred,
    AlreadyClosing,
    Untracked,
}

impl FdTable {
    fn insert(&self, fd: i32, file: HostFile) {
        let prev = self
            .entries
            .borrow_mut()
            .insert(fd, FdEntry::Open(Arc::new(file)));
        if matches!(prev, Some(FdEntry::Closing(_))) {
            self.closing_entries
                .set(self.closing_entries.get().saturating_sub(1));
        }
    }

    fn is_closing(&self, fd: i32) -> bool {
        if self.closing_entries.get() == 0 {
            return false;
        }
        let mut entries = self.entries.borrow_mut();
        match entries.get(&fd) {
            Some(FdEntry::Closing(watch)) if watch.is_alive() => true,
            Some(FdEntry::Closing(_)) => {
                entries.remove(&fd);
                self.closing_entries
                    .set(self.closing_entries.get().saturating_sub(1));
                false
            }
            _ => false,
        }
    }

    fn get_open(&self, fd: i32) -> Result<Option<Arc<HostFile>>, JsErrorBox> {
        let mut entries = self.entries.borrow_mut();
        match entries.get(&fd) {
            Some(FdEntry::Open(file)) => Ok(Some(Arc::clone(file))),
            Some(FdEntry::Closing(watch)) if watch.is_alive() => Err(errno_error(UV_EBADF)),
            Some(FdEntry::Closing(_)) => {
                entries.remove(&fd);
                self.closing_entries
                    .set(self.closing_entries.get().saturating_sub(1));
                Ok(None)
            }
            None => Ok(None),
        }
    }

    fn begin_close(&self, fd: i32) -> RemoveResult {
        let mut entries = self.entries.borrow_mut();
        match entries.remove(&fd) {
            Some(FdEntry::Open(arc)) => match Arc::try_unwrap(arc) {
                Ok(host_file) => RemoveResult::CloseNow(host_file),
                Err(in_flight) => {
                    entries.insert(
                        fd,
                        FdEntry::Closing(CloseWatch::File(Arc::downgrade(&in_flight))),
                    );
                    self.closing_entries.set(self.closing_entries.get() + 1);
                    RemoveResult::Deferred
                }
            },
            Some(FdEntry::Closing(watch)) if watch.is_alive() => {
                entries.insert(fd, FdEntry::Closing(watch));
                RemoveResult::AlreadyClosing
            }
            Some(FdEntry::Closing(_)) => {
                self.closing_entries
                    .set(self.closing_entries.get().saturating_sub(1));
                RemoveResult::Untracked
            }
            None => RemoveResult::Untracked,
        }
    }

    fn begin_close_async(&self, fd: i32) -> AsyncCloseResult {
        let mut entries = self.entries.borrow_mut();
        match entries.remove(&fd) {
            Some(FdEntry::Open(arc)) => match Arc::try_unwrap(arc) {
                Ok(host_file) => {
                    let token = Arc::new(());
                    entries.insert(
                        fd,
                        FdEntry::Closing(CloseWatch::Pending(Arc::downgrade(&token))),
                    );
                    self.closing_entries.set(self.closing_entries.get() + 1);
                    AsyncCloseResult::CloseOnPool(host_file, token)
                }
                Err(in_flight) => {
                    entries.insert(
                        fd,
                        FdEntry::Closing(CloseWatch::File(Arc::downgrade(&in_flight))),
                    );
                    self.closing_entries.set(self.closing_entries.get() + 1);
                    AsyncCloseResult::Deferred
                }
            },
            Some(FdEntry::Closing(watch)) if watch.is_alive() => {
                entries.insert(fd, FdEntry::Closing(watch));
                AsyncCloseResult::AlreadyClosing
            }
            Some(FdEntry::Closing(_)) => {
                self.closing_entries
                    .set(self.closing_entries.get().saturating_sub(1));
                AsyncCloseResult::Untracked
            }
            None => AsyncCloseResult::Untracked,
        }
    }

    fn cleanup_if_finished(&self, fd: i32) {
        if self.closing_entries.get() == 0 {
            return;
        }
        let mut entries = self.entries.borrow_mut();
        if matches!(entries.get(&fd), Some(FdEntry::Closing(watch)) if !watch.is_alive()) {
            entries.remove(&fd);
            self.closing_entries
                .set(self.closing_entries.get().saturating_sub(1));
        }
    }
}

#[derive(Debug)]
pub(super) enum AsyncFile {
    Tracked(Arc<HostFile>),
    Cloned(File),
}

impl AsyncFile {
    #[cfg(windows)]
    fn lock_position(&self) -> Option<MutexGuard<'_, ()>> {
        match self {
            Self::Tracked(file) => Some(file.lock_position()),
            Self::Cloned(_) => None,
        }
    }
}

#[cfg(windows)]
fn with_fd_position_lock<T>(
    state: &OpState,
    fd: i32,
    f: impl FnOnce() -> Result<T, JsErrorBox>,
) -> Result<T, JsErrorBox> {
    let tracked = state
        .try_borrow::<FdTable>()
        .map_or(Ok(None), |table| table.get_open(fd))?;
    let _pos = tracked.as_deref().map(HostFile::lock_position);
    f()
}

#[cfg(not(windows))]
fn with_fd_position_lock<T>(
    _state: &OpState,
    _fd: i32,
    f: impl FnOnce() -> Result<T, JsErrorBox>,
) -> Result<T, JsErrorBox> {
    f()
}

impl Deref for AsyncFile {
    type Target = File;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Tracked(file) => file,
            Self::Cloned(file) => file,
        }
    }
}

pub(super) fn async_file(state: &OpState, fd: i32) -> Result<AsyncFile, JsErrorBox> {
    if fd < 0 {
        return Err(errno_error(UV_EBADF));
    }
    if let Some(table) = state.try_borrow::<FdTable>()
        && let Some(file) = table.get_open(fd)?
    {
        return Ok(AsyncFile::Tracked(file));
    }
    borrowed(fd)?
        .try_clone()
        .map(AsyncFile::Cloned)
        .map_err(fs_error)
}

pub(super) fn check_not_closing(state: &OpState, fd: i32) -> Result<(), JsErrorBox> {
    if fd < 0 {
        return Err(errno_error(UV_EBADF));
    }
    if state
        .try_borrow::<FdTable>()
        .is_some_and(|table| table.is_closing(fd))
    {
        return Err(errno_error(UV_EBADF));
    }
    Ok(())
}

pub(super) fn borrowed_checked(state: &OpState, fd: i32) -> Result<ManuallyDrop<File>, JsErrorBox> {
    check_not_closing(state, fd)?;
    borrowed(fd)
}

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
        if flags & O_CREAT != 0 && (mode & 0o200) == 0 {
            use std::os::windows::fs::OpenOptionsExt;
            // `FILE_ATTRIBUTE_READONLY` (0x1) applies only when creating a new file;
            // `CreateFileW` ignores it for existing files, matching libuv's `uv__fs_open`.
            options.attributes(0x1);
        }
    }
    options.open(path)
}

const fn opens_readonly(flags: i32) -> bool {
    flags & O_ACCMODE == 0 && flags & (O_CREAT | O_TRUNC | O_APPEND | O_EXCL) == 0
}

const fn is_traceable_read_open(flags: i32) -> bool {
    flags & O_ACCMODE != 1 && flags & (O_CREAT | O_TRUNC | O_APPEND | O_EXCL) == 0
}

fn open_virtual(state: &OpState, path: &str, flags: i32) -> Option<Result<i32, JsErrorBox>> {
    let (mount, virtual_path) = payload_mount(state, path)?;
    if !opens_readonly(flags) {
        return Some(Err(errno_error(UV_EROFS)));
    }
    Some(mount.stat(&virtual_path).map_or_else(
        || Err(errno_error(UV_ENOENT)),
        |_| mount.open(&virtual_path).ok_or_else(|| errno_error(UV_EIO)),
    ))
}

#[cfg_attr(
    unix,
    expect(
        clippy::unnecessary_wraps,
        reason = "converting a Windows handle to a CRT descriptor can fail"
    )
)]
fn into_fd(state: &OpState, file: File) -> Result<i32, JsErrorBox> {
    #[cfg(unix)]
    {
        let fd = file.as_raw_fd();
        if let Some(table) = state.try_borrow::<FdTable>() {
            table.insert(fd, HostFile(file));
        } else {
            let _ = ManuallyDrop::new(file);
        }
        Ok(fd)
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
        open_fds().insert(fd);
        if let Some(table) = state.try_borrow::<FdTable>() {
            table.insert(
                fd,
                HostFile {
                    fd,
                    file: ManuallyDrop::new(file),
                    pos_lock: Mutex::new(()),
                    closed: false,
                },
            );
        } else {
            std::mem::forget(file);
        }
        Ok(fd)
    }
}

/// Win32 `ReadFile`/`WriteFile` with an `OVERLAPPED` offset updates the file
/// pointer on synchronous handles, whereas POSIX `pread`/`pwrite` and Node's
/// positioned `fs.read`/`fs.write` leave the sequential file offset unchanged.
#[cfg(any(windows, test))]
fn with_preserved_position<T>(
    mut file: &File,
    op: impl FnOnce(&File) -> io::Result<T>,
) -> io::Result<T> {
    use std::io::{Seek as _, SeekFrom};

    let saved = file.stream_position().ok();
    let result = op(file);
    if let Some(pos) = saved {
        let _ = file.seek(SeekFrom::Start(pos));
    }
    result
}

fn read_at(file: &File, buffer: &mut [u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    {
        FileExt::read_at(file, buffer, offset)
    }
    #[cfg(windows)]
    {
        with_preserved_position(file, |f| {
            std::os::windows::fs::FileExt::seek_read(f, buffer, offset)
        })
    }
}

fn write_at(file: &File, buffer: &[u8], offset: u64) -> io::Result<usize> {
    #[cfg(unix)]
    {
        FileExt::write_at(file, buffer, offset)
    }
    #[cfg(windows)]
    {
        with_preserved_position(file, |f| {
            std::os::windows::fs::FileExt::seek_write(f, buffer, offset)
        })
    }
}

fn bytes_to_utf8_lossy(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

#[inline(never)]
fn read_all_utf8(mut file: &File) -> Result<String, JsErrorBox> {
    let size = file.metadata().map_err(fs_error)?.len();
    if size > MAX_UTF8_FILE_BYTES {
        return Err(errno_error(UV_EFBIG));
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "size is bounded by MAX_UTF8_FILE_BYTES (2 GiB - 1), which fits a 32-bit usize"
    )]
    // Reserve one extra byte so `read_to_end`'s trailing EOF probe does not reallocate.
    let mut bytes = Vec::with_capacity((size as usize).saturating_add(1));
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

fn write_fd_error(error: io::Error) -> JsErrorBox {
    #[cfg(windows)]
    if error.raw_os_error() == Some(5) {
        // Win32 `WriteFile` returns `ERROR_ACCESS_DENIED` (5) when writing to a handle
        // opened read-only; Node/libuv reports `EBADF` across all platforms.
        return errno_error(UV_EBADF);
    }
    fs_error(error)
}

fn write_fd(mut file: &File, buffer: &[u8], position: f64) -> Result<u32, JsErrorBox> {
    let written = if position < 0.0 {
        file.write(buffer)
    } else {
        write_at(file, buffer, file_offset(position))
    };
    written.map(byte_count).map_err(write_fd_error)
}

fn close_raw_fd(fd: i32) -> Result<(), JsErrorBox> {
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
    if let Some(table) = state.try_borrow::<FdTable>() {
        match table.begin_close(fd) {
            RemoveResult::CloseNow(host_file) => return host_file.close(),
            RemoveResult::Deferred => return Ok(()),
            RemoveResult::AlreadyClosing => return Err(errno_error(UV_EBADF)),
            RemoveResult::Untracked => {}
        }
    }
    close_raw_fd(fd)
}

fn extract_js_view(
    ctx: &Ctx<'_>,
    raw: qjs::JSValue,
    mutable: bool,
) -> Result<NonNull<[u8]>, JsError> {
    // SAFETY: `JS_VALUE_GET_NORM_TAG` only inspects the value tag.
    if unsafe { qjs::JS_VALUE_GET_NORM_TAG(raw) } != qjs::JS_TAG_OBJECT {
        return Err(JsError::type_error("ArrayBufferView"));
    }
    // SAFETY: `JS_GetTypedArrayType` only inspects the object's class.
    if unsafe { qjs::JS_GetTypedArrayType(raw) } >= 0 {
        return typed_array_raw_inner(ctx, raw, mutable)
            .ok_or_else(|| JsError::type_error("live non-shared ArrayBuffer view"));
    }
    // SAFETY: `JS_IsDataView` only inspects the object's class.
    if unsafe { qjs::JS_IsDataView(raw) } {
        return data_view_raw(ctx, raw, mutable)
            .ok_or_else(|| JsError::type_error("live non-shared ArrayBuffer view"));
    }
    Err(JsError::type_error("ArrayBufferView"))
}

/// RAII guard keeping every fetched JS view element rooted while its backing
/// pointer is in use. All `JS_GetPropertyUint32` calls finish before any raw
/// slice pointer is extracted so getters/accessors cannot invalidate earlier views.
struct JsViews<'ctx> {
    ctx: *mut qjs::JSContext,
    owned: Vec<qjs::JSValue>,
    views: Vec<NonNull<[u8]>>,
    _marker: PhantomData<&'ctx ()>,
}

impl JsViews<'_> {
    fn as_slice(&self) -> &[NonNull<[u8]>] {
        &self.views
    }
}

impl Drop for JsViews<'_> {
    fn drop(&mut self) {
        for raw in self.owned.drain(..) {
            // SAFETY: each `raw` is an owned JSValue returned by `JS_GetPropertyUint32` for `self.ctx`.
            unsafe { qjs::JS_FreeValue(self.ctx, raw) };
        }
    }
}

fn read_js_array_views<'ctx>(
    ctx: &'ctx Ctx<'_>,
    array: qjs::JSValue,
    mutable: bool,
) -> Result<JsViews<'ctx>, JsError> {
    // SAFETY: `JS_IsArray` inspects the object's class.
    if !unsafe { qjs::JS_IsArray(array) } {
        return Err(JsError::type_error("Array of ArrayBufferView"));
    }
    let ctx_ptr = ctx.as_raw().as_ptr();
    let mut len: i64 = 0;
    // SAFETY: `ctx_ptr` is live and `array` is a rooted JS Array.
    if unsafe { qjs::JS_GetLength(ctx_ptr, array, &raw mut len) } < 0 {
        if ctx.has_exception() {
            let _ = ctx.catch();
        }
        return Err(JsError::type_error("failed to read buffers length"));
    }
    let count = usize::try_from(len).map_err(|_| JsError::range_error("invalid buffers length"))?;
    let mut guard = JsViews {
        ctx: ctx_ptr,
        owned: Vec::with_capacity(count),
        views: Vec::with_capacity(count),
        _marker: PhantomData,
    };
    // Pass 1: fetch and root every element before extracting any backing pointer,
    // so getter side effects cannot detach/free an earlier view.
    for index in 0..count {
        let idx = u32::try_from(index)
            .map_err(|_| JsError::range_error("buffers length exceeds u32::MAX"))?;
        // SAFETY: `ctx_ptr` is live and `array` is a rooted JS Array.
        let elem = unsafe { qjs::JS_GetPropertyUint32(ctx_ptr, array, idx) };
        // SAFETY: `JS_IsException` only inspects the value tag.
        if unsafe { qjs::JS_IsException(elem) } {
            if ctx.has_exception() {
                let _ = ctx.catch();
            }
            return Err(JsError::generic("failed to read buffer element"));
        }
        guard.owned.push(elem);
    }
    // Pass 2: no JS executes here; extract raw pointers while every element stays rooted.
    for &elem in &guard.owned {
        guard.views.push(extract_js_view(ctx, elem, mutable)?);
    }
    Ok(guard)
}

/// Performs a vectored read (`is_write == false`) or write (`is_write == true`) on `fd`.
///
/// # Safety
/// Every `NonNull<[u8]>` in `views` must point to a live, rooted buffer valid for
/// the duration of this call; when `is_write` is `false`, every buffer must be writable.
#[cfg(unix)]
#[inline(never)]
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "chunk length is bounded by MAX_IOV_CHUNK (1024) and file offsets match POSIX off_t"
)]
unsafe fn iovec_unix(
    fd: i32,
    views: &[NonNull<[u8]>],
    position: f64,
    is_write: bool,
) -> Result<u32, JsErrorBox> {
    if fd < 0 {
        return Err(errno_error(UV_EBADF));
    }
    if views.is_empty() {
        return Ok(0);
    }
    let mut total = 0usize;
    let mut offset = if position < 0.0 {
        None
    } else {
        Some(file_offset(position))
    };
    let mut stack = [libc::iovec {
        iov_base: std::ptr::null_mut(),
        iov_len: 0,
    }; STACK_IOV_LIMIT];
    let mut heap = Vec::new();

    for chunk in views.chunks(MAX_IOV_CHUNK) {
        let mut expected = 0usize;
        let iovs: &mut [libc::iovec] = if chunk.len() <= STACK_IOV_LIMIT {
            &mut stack[..chunk.len()]
        } else {
            heap.clear();
            heap.resize(
                chunk.len(),
                libc::iovec {
                    iov_base: std::ptr::null_mut(),
                    iov_len: 0,
                },
            );
            &mut heap
        };
        for (slot, view) in iovs.iter_mut().zip(chunk) {
            let len = view.len();
            expected = expected.saturating_add(len);
            slot.iov_base = view.as_ptr().cast::<u8>().cast::<libc::c_void>();
            slot.iov_len = len;
        }
        let transferred = loop {
            let res = match (is_write, offset) {
                (false, None) => {
                    // SAFETY: caller guarantees each `iovec` points to a live writable buffer.
                    unsafe { libc::readv(fd, iovs.as_ptr(), iovs.len() as libc::c_int) }
                }
                (false, Some(pos)) => {
                    // SAFETY: caller guarantees each `iovec` points to a live writable buffer.
                    unsafe {
                        libc::preadv(
                            fd,
                            iovs.as_ptr(),
                            iovs.len() as libc::c_int,
                            pos as libc::off_t,
                        )
                    }
                }
                (true, None) => {
                    // SAFETY: caller guarantees each `iovec` points to a live readable buffer.
                    unsafe { libc::writev(fd, iovs.as_ptr(), iovs.len() as libc::c_int) }
                }
                (true, Some(pos)) => {
                    // SAFETY: caller guarantees each `iovec` points to a live readable buffer.
                    unsafe {
                        libc::pwritev(
                            fd,
                            iovs.as_ptr(),
                            iovs.len() as libc::c_int,
                            pos as libc::off_t,
                        )
                    }
                }
            };
            if res >= 0 {
                break res.cast_unsigned();
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(fs_error(err));
        };
        total = total.saturating_add(transferred);
        if let Some(pos) = offset.as_mut() {
            *pos = pos.saturating_add(transferred as u64);
        }
        if transferred < expected {
            break;
        }
    }
    Ok(byte_count(total))
}

/// Performs a vectored read (`is_write == false`) or write (`is_write == true`) on `fd`.
///
/// # Safety
/// Every `NonNull<[u8]>` in `views` must point to a live, rooted buffer valid for
/// the duration of this call; when `is_write` is `false`, every buffer must be writable.
#[cfg(windows)]
#[inline(never)]
unsafe fn iovec_windows(
    fd: i32,
    views: &[NonNull<[u8]>],
    position: f64,
    is_write: bool,
) -> Result<u32, JsErrorBox> {
    let file = borrowed(fd)?;
    let mut total = 0usize;
    for &view in views {
        #[expect(
            clippy::cast_precision_loss,
            reason = "file offsets fit comfortably in JS f64 safe integers"
        )]
        let offset = if position < 0.0 {
            -1.0
        } else {
            position + total as f64
        };
        let (transferred, len) = if is_write {
            // SAFETY: caller guarantees each `view` points to a live readable buffer.
            let slice = unsafe { view.as_ref() };
            (write_fd(&file, slice, offset)? as usize, slice.len())
        } else {
            let mut ptr = view;
            // SAFETY: caller guarantees each `view` is writable, and only one `&mut [u8]`
            // is live per iteration, preventing aliasing UB.
            let slice = unsafe { ptr.as_mut() };
            (read_fd(&file, slice, offset)? as usize, slice.len())
        };
        total = total.saturating_add(transferred);
        if transferred < len {
            break;
        }
    }
    Ok(byte_count(total))
}

fn readv_virtual(
    state: &OpState,
    fd: i32,
    views: &[NonNull<[u8]>],
    position: f64,
) -> Result<u32, JsErrorBox> {
    let mount = mount(state).ok_or_else(|| errno_error(UV_EIO))?;
    let mut total = 0usize;
    for &view in views {
        let mut ptr = view;
        #[expect(
            clippy::cast_precision_loss,
            reason = "virtual file offsets fit comfortably in JS f64 safe integers"
        )]
        let offset = if position < 0.0 {
            -1.0
        } else {
            position + total as f64
        };
        // SAFETY: only one `&mut [u8]` view is created at a time, preventing aliasing UB.
        let slice = unsafe { ptr.as_mut() };
        let read = mount
            .read_at(fd, slice, offset)
            .ok_or_else(|| errno_error(UV_EIO))?;
        total = total.saturating_add(read);
        if read < slice.len() {
            break;
        }
    }
    Ok(byte_count(total))
}

fn vectored_sync(
    ctx: &Ctx<'_>,
    state: &SharedOpState,
    args: &[qjs::JSValue],
    is_write: bool,
) -> Result<qjs::JSValue, JsError> {
    let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
    let views = read_js_array_views(ctx, qjs_arg(args, 1), !is_write)?;
    let position = f64::from_qjs(ctx, qjs_arg(args, 2))?;
    let state = state.borrow();
    let result = if VirtualMount::is_virtual_fd(fd) {
        if is_write {
            Err(errno_error(UV_EROFS))
        } else {
            readv_virtual(&state, fd, views.as_slice(), position)
        }
    } else {
        check_not_closing(&state, fd).and_then(|()| {
            #[cfg(unix)]
            {
                // SAFETY: `views` roots every buffer for this sync call, and requested
                // `mutable = !is_write` from `read_js_array_views`.
                unsafe { iovec_unix(fd, views.as_slice(), position, is_write) }
            }
            #[cfg(windows)]
            {
                with_fd_position_lock(&state, fd, || {
                    // SAFETY: `views` roots every buffer for this sync call, and requested
                    // `mutable = !is_write` from `read_js_array_views`.
                    unsafe { iovec_windows(fd, views.as_slice(), position, is_write) }
                })
            }
        })
    };
    drop(views);
    result.map_err(IntoOpError::into_op_error)?.into_qjs(ctx)
}

pub(super) const fn op_fs_readv() -> OpDecl {
    OpDecl::direct_sync_with_shared_state_ref("op_fs_readv", |ctx, state, args| {
        vectored_sync(ctx, state, args, false)
    })
}

pub(super) const fn op_fs_writev() -> OpDecl {
    OpDecl::direct_sync_with_shared_state_ref("op_fs_writev", |ctx, state, args| {
        vectored_sync(ctx, state, args, true)
    })
}

pub(super) const fn op_fs_writev_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_writev_async",
        |ctx, state: SharedOpState, args| -> Result<DirectOpFuture, JsError> {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let views = read_js_array_views(ctx, qjs_arg(args, 1), false)?;
            let position = f64::from_qjs(ctx, qjs_arg(args, 2))?;
            if VirtualMount::is_virtual_fd(fd) {
                return Ok(ready_err(state, errno_error(UV_EROFS)));
            }
            let slices = views.as_slice();
            let total: usize = slices.iter().map(|view| view.len()).sum();
            let mut data = Vec::with_capacity(total);
            for view in slices {
                // SAFETY: each `view` is rooted in `views` for the duration of this copy.
                data.extend_from_slice(unsafe { view.as_ref() });
            }
            drop(views);
            Ok(host_fd_u32(state, fd, move |file| {
                #[cfg(windows)]
                let _pos = file.lock_position();
                write_fd(&file, &data, position)
            }))
        },
        true,
    )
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
    let file = open(path, flags, mode).map_err(fs_error)?;
    if thinpack_core::trace::is_enabled()
        && is_traceable_read_open(flags)
        && file.metadata().is_ok_and(|meta| meta.is_file())
    {
        thinpack_core::trace::record_asset(Path::new(path));
    }
    into_fd(state, file)
}

pub(super) const fn op_fs_open_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_open_async",
        |ctx, state, args| {
            let path = String::from_qjs(ctx, qjs_arg(args, 0))?;
            let flags = i32::from_qjs(ctx, qjs_arg(args, 1))?;
            let mode = u32::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(Box::pin(async move {
                let virtual_fd = open_virtual(&state.borrow(), &path, flags);
                let fd = if let Some(result) = virtual_fd {
                    result
                } else {
                    let file = spawn_blocking(move || {
                        let file = open(&path, flags, mode).map_err(fs_error)?;
                        if thinpack_core::trace::is_enabled()
                            && is_traceable_read_open(flags)
                            && file.metadata().is_ok_and(|meta| meta.is_file())
                        {
                            thinpack_core::trace::record_asset(Path::new(&path));
                        }
                        Ok::<File, JsErrorBox>(file)
                    })
                    .await
                    .map_err(IntoOpError::into_op_error)?
                    .map_err(IntoOpError::into_op_error)?;
                    into_fd(&state.borrow(), file)
                }
                .map_err(IntoOpError::into_op_error)?;
                Ok(FsOutput::I32(fd).into_direct_output())
            }))
        },
        true,
    )
}

#[op2]
pub(super) fn op_fs_close(state: &OpState, fd: i32) -> Result<(), JsErrorBox> {
    close_fd(state, fd)
}

pub(super) const fn op_fs_close_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_close_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            Ok(lazy_op(state, move |state| {
                if fd < 0 {
                    return Err(errno_error(UV_EBADF));
                }
                if VirtualMount::is_virtual_fd(fd) {
                    return if mount(state).is_some_and(|mount| mount.close(fd)) {
                        Ok(FsStep::ready_ok(FsOutput::Unit))
                    } else {
                        Err(errno_error(UV_EBADF))
                    };
                }
                let outcome = state
                    .try_borrow::<FdTable>()
                    .map_or(AsyncCloseResult::Untracked, |table| {
                        table.begin_close_async(fd)
                    });
                Ok(match outcome {
                    AsyncCloseResult::CloseOnPool(host_file, token) => FsStep::blocking_then_unit(
                        move || {
                            let res = host_file.close();
                            drop(token);
                            res
                        },
                        move |state, result| {
                            if let Some(table) = state.try_borrow::<FdTable>() {
                                table.cleanup_if_finished(fd);
                            }
                            result
                        },
                    ),
                    AsyncCloseResult::Deferred => FsStep::ready_ok(FsOutput::Unit),
                    AsyncCloseResult::AlreadyClosing => FsStep::ready_err(errno_error(UV_EBADF)),
                    AsyncCloseResult::Untracked => FsStep::blocking_unit(move || close_raw_fd(fd)),
                })
            }))
        },
        true,
    )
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
    with_fd_position_lock(state, fd, || {
        let file = borrowed_checked(state, fd)?;
        read_fd(&file, buffer, position)
    })
}

pub(super) const fn op_fs_read_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_read_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let length = u32::from_qjs(ctx, qjs_arg(args, 1))?;
            let position = f64::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(lazy_op(state, move |state| {
                if VirtualMount::is_virtual_fd(fd) {
                    let bytes = mount(state)
                        .and_then(|mount| mount.read_slice_vec(fd, length as usize, position))
                        .ok_or_else(|| errno_error(UV_EIO))?;
                    return Ok(FsStep::ready_ok(FsOutput::Bytes(bytes)));
                }
                let file = async_file(state, fd)?;
                if length == 0 {
                    return Ok(FsStep::ready_ok(FsOutput::Bytes(Vec::new())));
                }
                Ok(FsStep::blocking_bytes(move || {
                    #[cfg(windows)]
                    let _pos = file.lock_position();
                    let mut buffer = vec![0; length as usize];
                    let read = read_fd(&file, &mut buffer, position)? as usize;
                    buffer.truncate(read);
                    if buffer.capacity() >= 4096
                        && buffer.capacity() > buffer.len().saturating_mul(4)
                    {
                        buffer.shrink_to_fit();
                    }
                    Ok(buffer)
                }))
            }))
        },
        true,
    )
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
        .read_cow(path)
        .ok_or_else(|| fs_read_error(errno_error(UV_EIO)))?;
    Ok(match bytes {
        Cow::Owned(owned) => bytes_to_utf8_lossy(owned),
        Cow::Borrowed(slice) => String::from_utf8_lossy(slice).into_owned(),
    })
}

#[op2]
#[string]
pub(super) fn op_fs_read_all_utf8(state: &OpState, fd: i32) -> Result<String, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return mount(state)
            .and_then(|mount| mount.read_to_end_utf8(fd))
            .ok_or_else(|| errno_error(UV_EIO));
    }
    with_fd_position_lock(state, fd, || {
        let file = borrowed_checked(state, fd)?;
        read_all_utf8(&file)
    })
}

#[op2]
#[string]
pub(super) fn op_fs_read_file_utf8(
    state: &OpState,
    #[string] path: &str,
    flags: i32,
) -> Result<String, JsErrorBox> {
    if let Some((mount, virtual_path)) = payload_mount(state, path) {
        return read_virtual_utf8(mount, &virtual_path, flags);
    }
    let file = open(path, flags, 0o666).map_err(fs_error)?;
    let content = read_all_utf8(&file).map_err(fs_read_error)?;
    if thinpack_core::trace::is_enabled()
        && is_traceable_read_open(flags)
        && file.metadata().is_ok_and(|meta| meta.is_file())
    {
        thinpack_core::trace::record_asset(Path::new(path));
    }
    Ok(content)
}

pub(super) const fn op_fs_read_file_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_read_file_async",
        |ctx, state, args| {
            let path = String::from_qjs(ctx, qjs_arg(args, 0))?;
            let flags = i32::from_qjs(ctx, qjs_arg(args, 1))?;
            Ok(lazy_op(state, move |state| {
                if let Some((mount, virtual_path)) = payload_mount(state, &path) {
                    if !opens_readonly(flags) {
                        return Err(errno_error(UV_EROFS));
                    }
                    let bytes = mount
                        .read_cow(&virtual_path)
                        .map(Cow::into_owned)
                        .ok_or_else(|| errno_error(UV_ENOENT))?;
                    return Ok(FsStep::ready_ok(FsOutput::Bytes(bytes)));
                }
                Ok(FsStep::blocking_bytes(move || {
                    let file = open(&path, flags, 0o666).map_err(fs_error)?;
                    let meta = file.metadata().map_err(fs_error)?;
                    let length = meta.len();
                    let capacity = usize::try_from(length).map_err(|_| errno_error(UV_EFBIG))?;
                    let mut bytes = Vec::with_capacity(capacity.saturating_add(1));
                    (&file).read_to_end(&mut bytes).map_err(fs_error)?;
                    if thinpack_core::trace::is_enabled()
                        && is_traceable_read_open(flags)
                        && meta.is_file()
                    {
                        thinpack_core::trace::record_asset(Path::new(&path));
                    }
                    Ok(bytes)
                }))
            }))
        },
        true,
    )
}

pub(super) const fn op_fs_read_fd_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_read_fd_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            Ok(lazy_op(state, move |state| {
                if VirtualMount::is_virtual_fd(fd) {
                    let bytes = mount(state)
                        .and_then(|mount| mount.read_to_end(fd))
                        .ok_or_else(|| errno_error(UV_EIO))?;
                    return Ok(FsStep::ready_ok(FsOutput::Bytes(bytes)));
                }
                let file = async_file(state, fd)?;
                Ok(FsStep::blocking_bytes(move || {
                    #[cfg(windows)]
                    let _pos = file.lock_position();
                    let initial_cap = file
                        .metadata()
                        .ok()
                        .filter(std::fs::Metadata::is_file)
                        .map_or(0, |meta| {
                            usize::try_from(meta.len())
                                .unwrap_or(0)
                                .min(MAX_PREALLOC_READ_FD)
                                .saturating_add(1)
                        });
                    let mut bytes = Vec::with_capacity(initial_cap);
                    (&*file).read_to_end(&mut bytes).map_err(fs_error)?;
                    Ok(bytes)
                }))
            }))
        },
        true,
    )
}

pub(super) const fn op_fs_write_file_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_write_file_async",
        |ctx, state, args| {
            let path = String::from_qjs(ctx, qjs_arg(args, 0))?;
            let flags = i32::from_qjs(ctx, qjs_arg(args, 1))?;
            let mode = u32::from_qjs(ctx, qjs_arg(args, 2))?;
            let data = Vec::<u8>::from_qjs(ctx, qjs_arg(args, 3))?;
            Ok(host_path_unit(state, path, move |path| {
                let file = open(&path, flags, mode).map_err(fs_error)?;
                (&file).write_all(&data).map_err(write_fd_error)
            }))
        },
        true,
    )
}

#[op2]
pub(super) fn op_fs_write(
    state: &OpState,
    fd: i32,
    #[buffer] buffer: &[u8],
    position: f64,
) -> Result<u32, JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    with_fd_position_lock(state, fd, || {
        let file = borrowed_checked(state, fd)?;
        write_fd(&file, buffer, position)
    })
}

pub(super) const fn op_fs_write_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_write_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let buffer = Vec::<u8>::from_qjs(ctx, qjs_arg(args, 1))?;
            let position = f64::from_qjs(ctx, qjs_arg(args, 2))?;
            Ok(host_fd_u32(state, fd, move |file| {
                #[cfg(windows)]
                let _pos = file.lock_position();
                write_fd(&file, &buffer, position)
            }))
        },
        true,
    )
}

#[op2]
pub(super) fn op_fs_write_all_utf8(
    state: &OpState,
    fd: i32,
    #[string] data: &str,
) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    with_fd_position_lock(state, fd, || {
        let file = borrowed_checked(state, fd)?;
        (&*file).write_all(data.as_bytes()).map_err(write_fd_error)
    })
}

#[op2]
pub(super) fn op_fs_fsync(state: &OpState, fd: i32) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Ok(());
    }
    borrowed_checked(state, fd)?.sync_all().map_err(fs_error)
}

#[op2]
pub(super) fn op_fs_fdatasync(state: &OpState, fd: i32) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Ok(());
    }
    borrowed_checked(state, fd)?.sync_data().map_err(fs_error)
}

fn fsync_async(
    ctx: &Ctx<'_>,
    state: SharedOpState,
    args: &[qjs::JSValue],
    sync: fn(&File) -> io::Result<()>,
) -> Result<DirectOpFuture, JsError> {
    let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
    Ok(host_fd_unit(state, fd, true, move |file| {
        sync(&file).map_err(fs_error)
    }))
}

pub(super) const fn op_fs_fsync_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_fsync_async",
        |ctx, state, args| fsync_async(ctx, state, args, File::sync_all),
        true,
    )
}

pub(super) const fn op_fs_fdatasync_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_fdatasync_async",
        |ctx, state, args| fsync_async(ctx, state, args, File::sync_data),
        true,
    )
}

#[op2]
pub(super) fn op_fs_ftruncate(state: &OpState, fd: i32, length: f64) -> Result<(), JsErrorBox> {
    if VirtualMount::is_virtual_fd(fd) {
        return Err(errno_error(UV_EROFS));
    }
    borrowed_checked(state, fd)?
        .set_len(file_offset(length.max(0.0)))
        .map_err(fs_error)
}

pub(super) const fn op_fs_ftruncate_async() -> OpDecl {
    OpDecl::direct_async_with_shared_state(
        "op_fs_ftruncate_async",
        |ctx, state, args| {
            let fd = i32::from_qjs(ctx, qjs_arg(args, 0))?;
            let length = f64::from_qjs(ctx, qjs_arg(args, 1))?;
            let target = file_offset(length.max(0.0));
            Ok(host_fd_unit(state, fd, false, move |file| {
                file.set_len(target).map_err(fs_error)
            }))
        },
        true,
    )
}

#[cfg(test)]
mod tests {
    use thinpack_core::uv::UV_EBADF;
    use thinpack_ops::OpState;

    use super::{FdTable, async_file, borrowed, bytes_to_utf8_lossy, close_fd, into_fd, open};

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

    #[test]
    fn fd_table_shares_arc_without_dup_and_guards_closing_fd() {
        let mut state = OpState::default();
        state.put(FdTable::default());

        let path = std::env::temp_dir().join(format!("thinpack-fd-table-{}", std::process::id()));
        std::fs::write(&path, b"hello").expect("write temp file");
        let file = open(path.to_str().expect("utf8 path"), 0, 0o666).expect("open temp file");
        let fd = into_fd(&state, file).expect("register fd");

        let handle = async_file(&state, fd).expect("lookup tracked fd");
        assert!(matches!(handle, super::AsyncFile::Tracked(_)));

        // Closing while an async clone is alive defers OS close and rejects further uses with EBADF.
        close_fd(&state, fd).expect("close tracked fd");
        assert_eq!(
            super::borrowed_checked(&state, fd)
                .expect_err("sync op on closing fd must fail with EBADF")
                .get_message(),
            UV_EBADF.to_string()
        );
        assert_eq!(
            async_file(&state, fd)
                .expect_err("async op on closing fd must fail with EBADF")
                .get_message(),
            UV_EBADF.to_string()
        );
        assert_eq!(
            close_fd(&state, fd)
                .expect_err("double close on closing fd must fail with EBADF without closing OS fd")
                .get_message(),
            UV_EBADF.to_string()
        );
        drop(handle);
        // Once the in-flight worker drops its `Arc<HostFile>`, the stale `Closing` entry
        // clears cleanly and reports `Untracked` rather than `AlreadyClosing`.
        assert!(matches!(
            state.borrow::<FdTable>().begin_close(fd),
            super::RemoveResult::Untracked
        ));

        // Async close keeps `fd` marked `Closing` while the blocking-pool close is pending.
        let file2 = open(path.to_str().expect("utf8 path"), 0, 0o666).expect("reopen temp file");
        let fd2 = into_fd(&state, file2).expect("register fd2");
        let super::AsyncCloseResult::CloseOnPool(host_file, token) =
            state.borrow::<FdTable>().begin_close_async(fd2)
        else {
            panic!("expected CloseOnPool for uncontended fd");
        };
        assert_eq!(
            close_fd(&state, fd2)
                .expect_err("concurrent sync close during async close must fail with EBADF")
                .get_message(),
            UV_EBADF.to_string()
        );
        assert_eq!(
            super::borrowed_checked(&state, fd2)
                .expect_err("sync op during async close must fail with EBADF")
                .get_message(),
            UV_EBADF.to_string()
        );
        host_file.close().expect("close on pool");
        drop(token);
        state.borrow::<FdTable>().cleanup_if_finished(fd2);
        assert!(!state.borrow::<FdTable>().is_closing(fd2));

        std::fs::remove_file(&path).expect("cleanup temp file");
    }

    #[cfg(unix)]
    #[test]
    fn readv_and_writev_roundtrip_with_and_without_position() {
        use std::ptr::NonNull;

        let path = std::env::temp_dir().join(format!("thinpack-iovec-{}", std::process::id()));
        let file = open(
            path.to_str().expect("utf8 path"),
            libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC,
            0o666,
        )
        .expect("open temp file");
        let fd = std::os::fd::AsRawFd::as_raw_fd(&file);

        let mut a = *b"hello ";
        let mut b = *b"vectored";
        let mut c = *b" world";
        let write_views = [
            NonNull::from(&mut a[..]),
            NonNull::from(&mut b[..]),
            NonNull::from(&mut c[..]),
        ];
        assert_eq!(
            // SAFETY: all views point to live local buffers for this call.
            unsafe { super::iovec_unix(fd, &write_views, -1.0, true) }.expect("writev"),
            20
        );

        let mut r1 = [0u8; 6];
        let mut r2 = [0u8; 8];
        let mut r3 = [0u8; 6];
        let read_views = [
            NonNull::from(&mut r1[..]),
            NonNull::from(&mut r2[..]),
            NonNull::from(&mut r3[..]),
        ];
        assert_eq!(
            // SAFETY: all views point to live mutable local buffers for this call.
            unsafe { super::iovec_unix(fd, &read_views, 0.0, false) }.expect("preadv"),
            20
        );
        assert_eq!(&r1, b"hello ");
        assert_eq!(&r2, b"vectored");
        assert_eq!(&r3, b" world");

        let mut update = *b"IOVEC!";
        assert_eq!(
            // SAFETY: view points to a live local buffer for this call.
            unsafe { super::iovec_unix(fd, &[NonNull::from(&mut update[..])], 6.0, true) }
                .expect("pwritev"),
            6
        );
        let mut verify = [0u8; 8];
        assert_eq!(
            // SAFETY: view points to a live mutable local buffer for this call.
            unsafe { super::iovec_unix(fd, &[NonNull::from(&mut verify[..])], 6.0, false) }
                .expect("preadv patch"),
            8
        );
        assert_eq!(&verify, b"IOVEC!ed");

        drop(file);
        std::fs::remove_file(&path).expect("cleanup temp file");
    }

    #[test]
    fn positional_read_write_and_cursor_guard_preserve_file_offset() {
        use std::io::{Read as _, Seek as _, SeekFrom, Write as _};

        let path = std::env::temp_dir().join(format!("thinpack-pos-io-{}", std::process::id()));
        #[cfg(unix)]
        let flags = libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC;
        #[cfg(windows)]
        let flags = 2 | 0x0100 | 0x0200;

        let file = open(path.to_str().expect("utf8 path"), flags, 0o666).expect("open temp file");

        assert_eq!(super::write_fd(&file, b"abcd", 0.0).expect("pwrite 0"), 4);
        assert_eq!(super::write_fd(&file, b"efgh", 4.0).expect("pwrite 4"), 4);
        assert_eq!((&file).stream_position().expect("cursor after pwrite"), 0);

        let mut part = [0u8; 4];
        assert_eq!(super::read_fd(&file, &mut part, 2.0).expect("pread 2"), 4);
        assert_eq!(&part, b"cdef");
        assert_eq!((&file).stream_position().expect("cursor after pread"), 0);

        let mut all = Vec::new();
        (&file).read_to_end(&mut all).expect("read_to_end");
        assert_eq!(all, b"abcdefgh");

        // Verify `with_preserved_position` restores the cursor on both Ok and Err even
        // when the inner operation advances the handle's file pointer (as Win32 does).
        (&file).seek(SeekFrom::Start(3)).expect("seek to 3");
        let n = super::with_preserved_position(&file, |mut f| {
            f.seek(SeekFrom::Start(0))?;
            f.write(b"XY")
        })
        .expect("guarded write");
        assert_eq!(n, 2);
        assert_eq!((&file).stream_position().expect("restored after Ok"), 3);

        let err = super::with_preserved_position(&file, |mut f| -> std::io::Result<()> {
            f.seek(SeekFrom::End(0))?;
            Err(std::io::Error::other("simulated failure"))
        });
        assert!(err.is_err());
        assert_eq!((&file).stream_position().expect("restored after Err"), 3);

        drop(file);
        std::fs::remove_file(&path).expect("cleanup temp file");
    }
}
