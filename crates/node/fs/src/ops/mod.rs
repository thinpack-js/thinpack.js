mod fd;
mod path;
mod stat;
mod watch;

use std::ffi::c_int;
use std::io;

use thinpack_core::uv::io_error_to_uv;
use thinpack_ops::{JsErrorBox, OpDecl, OpState};

use crate::virtual_mount::VirtualMount;

pub(crate) use watch::WatchRegistry;

pub(crate) const OPS: &[OpDecl] = &[
    fd::op_fs_open(),
    fd::op_fs_open_async(),
    fd::op_fs_close(),
    fd::op_fs_read(),
    fd::op_fs_read_async(),
    fd::op_fs_read_all_utf8(),
    fd::op_fs_read_file_async(),
    fd::op_fs_read_fd_async(),
    fd::op_fs_write_file_async(),
    fd::op_fs_write(),
    fd::op_fs_write_async(),
    fd::op_fs_write_all_utf8(),
    fd::op_fs_fsync(),
    fd::op_fs_fsync_async(),
    fd::op_fs_fdatasync(),
    fd::op_fs_fdatasync_async(),
    fd::op_fs_ftruncate(),
    stat::op_fs_fstat(),
    stat::op_fs_fstat_async(),
    stat::op_fs_stat(),
    stat::op_fs_stat_async(),
    stat::op_fs_lstat(),
    stat::op_fs_lstat_async(),
    path::op_fs_readdir(),
    path::op_fs_readdir_async(),
    path::op_fs_mkdir(),
    path::op_fs_mkdir_async(),
    path::op_fs_rmdir(),
    path::op_fs_rm(),
    path::op_fs_rm_async(),
    path::op_fs_unlink(),
    path::op_fs_rename(),
    path::op_fs_copy_file(),
    path::op_fs_copy_file_async(),
    path::op_fs_chmod(),
    path::op_fs_utimes(),
    path::op_fs_readlink(),
    path::op_fs_symlink(),
    path::op_fs_mkdtemp(),
    path::op_fs_realpath(),
    path::op_fs_realpath_async(),
    path::op_fs_access(),
    path::op_fs_exists(),
    path::op_fs_link(),
    path::op_fs_chown(),
    path::op_fs_lchown(),
    path::op_fs_fchown(),
    stat::op_fs_statfs(),
    path::op_fs_fchmod(),
    path::op_fs_futimes(),
    path::op_fs_lutimes(),
    watch::op_fs_watch_start(),
    watch::op_fs_watch_wait(),
    watch::op_fs_watch_close(),
];

#[expect(
    clippy::needless_pass_by_value,
    reason = "fs_error is used directly as the adapter for Result::map_err at every fallible call site; taking a reference would force a closure at each of them"
)]
pub(super) fn fs_error(error: io::Error) -> JsErrorBox {
    // The shared mapping translates both POSIX errno and Win32 error codes to
    // the negative libuv codes Node's fs binding reports.
    errno_error(io_error_to_uv(&error))
}

pub(super) fn errno_error(uv_errno: c_int) -> JsErrorBox {
    JsErrorBox::new("FsError", uv_errno.to_string())
}

pub(super) fn mount(state: &OpState) -> Option<&VirtualMount> {
    state.try_borrow::<VirtualMount>()
}

pub(super) fn has_virtual_path(state: &OpState, path: &str) -> bool {
    mount(state).is_some_and(|mount| mount.stat(path).is_some())
}
