mod async_op;
mod fd;
mod path;
mod stat;
mod watch;

use std::borrow::Cow;
#[cfg(unix)]
use std::ffi::OsString;
use std::ffi::{OsStr, c_int};
use std::io;
#[cfg(any(not(windows), test))]
use std::path::Component;
use std::path::{Path, PathBuf};

use thinpack_core::uv::{UV_EINVAL, io_error_to_uv};
use thinpack_ops::rquickjs::{Ctx, qjs};
use thinpack_ops::{
    FromQjs, JsError, JsErrorBox, OpDecl, OpState, OpValue, op2, qjs_uint8_array_slice,
};

use crate::virtual_mount::VirtualMount;

pub(crate) use fd::FdTable;
pub(crate) use watch::WatchRegistry;

pub(crate) const OPS: &[OpDecl] = &[
    fd::op_fs_open(),
    fd::op_fs_open_async(),
    fd::op_fs_close(),
    fd::op_fs_close_async(),
    fd::op_fs_read(),
    fd::op_fs_read_async(),
    fd::op_fs_readv(),
    fd::op_fs_read_all_utf8(),
    fd::op_fs_read_file_utf8(),
    fd::op_fs_read_file_async(),
    fd::op_fs_read_fd_async(),
    fd::op_fs_write_file_async(),
    fd::op_fs_write(),
    fd::op_fs_write_async(),
    fd::op_fs_writev(),
    fd::op_fs_writev_async(),
    fd::op_fs_write_all_utf8(),
    fd::op_fs_fsync(),
    fd::op_fs_fsync_async(),
    fd::op_fs_fdatasync(),
    fd::op_fs_fdatasync_async(),
    fd::op_fs_ftruncate(),
    fd::op_fs_ftruncate_async(),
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
    path::op_fs_rmdir_async(),
    path::op_fs_rm(),
    path::op_fs_rm_async(),
    path::op_fs_unlink(),
    path::op_fs_unlink_async(),
    path::op_fs_rename(),
    path::op_fs_rename_async(),
    path::op_fs_copy_file(),
    path::op_fs_copy_file_async(),
    path::op_fs_chmod(),
    path::op_fs_chmod_async(),
    path::op_fs_utimes(),
    path::op_fs_utimes_async(),
    path::op_fs_readlink(),
    path::op_fs_readlink_async(),
    path::op_fs_symlink(),
    path::op_fs_symlink_async(),
    path::op_fs_mkdtemp(),
    path::op_fs_mkdtemp_async(),
    path::op_fs_realpath(),
    path::op_fs_realpath_async(),
    path::op_fs_access(),
    path::op_fs_access_async(),
    path::op_fs_exists(),
    op_fs_is_virtual_path(),
    path::op_fs_link(),
    path::op_fs_link_async(),
    path::op_fs_chown(),
    path::op_fs_chown_async(),
    path::op_fs_lchown(),
    path::op_fs_lchown_async(),
    path::op_fs_fchown(),
    path::op_fs_fchown_async(),
    stat::op_fs_statfs(),
    stat::op_fs_statfs_async(),
    path::op_fs_fchmod(),
    path::op_fs_fchmod_async(),
    path::op_fs_futimes(),
    path::op_fs_futimes_async(),
    path::op_fs_lutimes(),
    path::op_fs_lutimes_async(),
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

/// Path argument accepted by async fs ops: either a JS string (fast path) or
/// a raw `Uint8Array`/`Buffer` whose bytes are preserved losslessly on Unix.
#[derive(Debug)]
pub(super) struct FsPath(pub(super) PathBuf);

impl FromQjs for FsPath {
    fn from_qjs(ctx: &Ctx<'_>, raw: qjs::JSValue) -> Result<Self, JsError> {
        // SAFETY: `JS_IsString` only inspects the value tag.
        if unsafe { qjs::JS_IsString(raw) } {
            return String::from_qjs(ctx, raw).map(|path| Self(PathBuf::from(path)));
        }
        let slice = qjs_uint8_array_slice(ctx, raw)
            .map_err(|_| JsError::type_error("string or Uint8Array"))?;
        Ok(Self(bytes_to_path_buf(slice.as_slice())))
    }
}

fn bytes_to_path_buf(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        PathBuf::from(OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

fn vec_to_path_buf(bytes: Vec<u8>) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt as _;
        PathBuf::from(OsString::from_vec(bytes))
    }
    #[cfg(not(unix))]
    {
        let text = String::from_utf8(bytes)
            .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
        PathBuf::from(text)
    }
}

pub(super) fn path_from_op_value(value: OpValue) -> Result<PathBuf, JsErrorBox> {
    match value {
        OpValue::Text(path) => Ok(PathBuf::from(path)),
        OpValue::Bytes(bytes) => Ok(vec_to_path_buf(bytes)),
        _ => Err(errno_error(UV_EINVAL)),
    }
}

pub(super) fn os_str_to_bytes(os_str: &OsStr) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        os_str.as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        os_str.to_string_lossy().into_owned().into_bytes()
    }
}

#[op2]
fn op_fs_is_virtual_path(state: &OpState, path: OpValue) -> bool {
    path_from_op_value(path).is_ok_and(|path| is_virtual_path(state, &path))
}

#[cfg(any(not(windows), test))]
fn normalize_unix_virtual_path(path: &str) -> Option<Cow<'_, str>> {
    let raw = Path::new(path);
    if !raw.has_root() {
        return None;
    }
    let root_segment = OsStr::new(thinpack_vfs::ROOT_SEGMENT);
    // Fast path: without `..`, no component can cancel a previous one, so the first
    // normal component decides without any heap allocation.
    if !path.contains("..") {
        for component in raw.components() {
            match component {
                Component::Prefix(_) => return None,
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => {
                    return (name == root_segment).then_some(Cow::Borrowed(path));
                }
                Component::ParentDir => unreachable!("path contains no `..`"),
            }
        }
        return None;
    }
    let mut components: Vec<&OsStr> = Vec::new();
    for component in raw.components() {
        match component {
            Component::Prefix(_) => return None,
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                components.pop();
            }
            Component::Normal(name) => components.push(name),
        }
    }
    components
        .first()
        .is_some_and(|name| *name == root_segment)
        .then_some(Cow::Borrowed(path))
}

#[cfg(any(windows, test))]
fn normalize_windows_virtual_path(path: &str) -> Option<Cow<'_, str>> {
    // Peel optional drive prefix (`C:\...`, `C:/...`, or verbatim `\\?\C:\...`).
    // Reject UNC paths (`\\server\...`, `//server/...`, `\\?\UNC\...`) and
    // drive-relative paths (`C:foo`).
    let (had_prefix, after_prefix) = if let Some(rest) = path.strip_prefix(r"\\?\") {
        let bytes = rest.as_bytes();
        if bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\')
        {
            (true, &rest[2..])
        } else {
            return None;
        }
    } else if path.starts_with(r"\\") || path.starts_with("//") {
        return None;
    } else {
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            if bytes.get(2).is_some_and(|b| matches!(b, b'/' | b'\\')) {
                (true, &path[2..])
            } else {
                return None;
            }
        } else {
            (false, path)
        }
    };

    if !after_prefix.starts_with(['/', '\\']) {
        return None;
    }
    // Collapse redundant leading separators (e.g. `C:\\__thinpack__\...`) so the
    // normalized POSIX path starts with a single `/` and never looks like a UNC
    // path to `std::path::Path` on Windows.
    let body = after_prefix.trim_start_matches(['/', '\\']);
    if body.is_empty() {
        return None;
    }

    let in_root = if body.contains("..") {
        let mut components: Vec<&str> = Vec::new();
        for seg in body.split(['/', '\\']) {
            match seg {
                "" | "." => {}
                ".." => {
                    components.pop();
                }
                normal => components.push(normal),
            }
        }
        components
            .first()
            .is_some_and(|first| first.eq_ignore_ascii_case(thinpack_vfs::ROOT_SEGMENT))
    } else {
        body.split(['/', '\\'])
            .find(|seg| !seg.is_empty() && *seg != ".")
            .is_some_and(|first| first.eq_ignore_ascii_case(thinpack_vfs::ROOT_SEGMENT))
    };
    if !in_root {
        return None;
    }

    let has_exact_root = body == thinpack_vfs::ROOT_SEGMENT
        || body
            .strip_prefix(thinpack_vfs::ROOT_SEGMENT)
            .is_some_and(|rest| rest.starts_with('/'));
    if after_prefix.starts_with('/')
        && has_exact_root
        && !body.contains('\\')
        && after_prefix.len() == body.len() + 1
    {
        return Some(Cow::Borrowed(if had_prefix { after_prefix } else { path }));
    }

    // Rewrite separators to `/` while preserving `.`, `..`, and any trailing `/`
    // so `Vfs` handles `lstat`, `readlink`, and symlink-aware `..` identically to
    // POSIX, and canonicalize the root segment casing to `ROOT_SEGMENT`.
    let mut normalized = String::with_capacity(body.len() + 1);
    normalized.push('/');
    let mut fixed_root = false;
    let mut start = 0usize;
    for (idx, ch) in body.char_indices() {
        if ch == '/' || ch == '\\' {
            let seg = &body[start..idx];
            if !fixed_root && !seg.is_empty() && seg != "." {
                fixed_root = true;
                if seg.eq_ignore_ascii_case(thinpack_vfs::ROOT_SEGMENT) {
                    normalized.push_str(thinpack_vfs::ROOT_SEGMENT);
                } else {
                    normalized.push_str(seg);
                }
            } else {
                normalized.push_str(seg);
            }
            normalized.push('/');
            start = idx + ch.len_utf8();
        }
    }
    let tail = &body[start..];
    if !fixed_root && tail.eq_ignore_ascii_case(thinpack_vfs::ROOT_SEGMENT) {
        normalized.push_str(thinpack_vfs::ROOT_SEGMENT);
    } else {
        normalized.push_str(tail);
    }
    Some(Cow::Owned(normalized))
}

/// Classifies `path` lexically against [`thinpack_vfs::ROOT`] and returns the
/// POSIX virtual path spelling to hand to [`VirtualMount`].
///
/// Classification is component-aware and runs before any filesystem lookup:
/// `..` cancels the directory before it, so `/__thinpack__/../etc` is a host path while
/// `/__thinpack__/lib/../data.txt` stays in the payload. `.` and `..` segments and
/// trailing separators are preserved so `VirtualMount` resolves symlinks, `lstat`,
/// `readlink`, and `..` through missing directories with POSIX semantics.
pub(super) fn normalize_virtual_path(path: &str) -> Option<Cow<'_, str>> {
    #[cfg(windows)]
    {
        normalize_windows_virtual_path(path)
    }
    #[cfg(not(windows))]
    {
        normalize_unix_virtual_path(path)
    }
}

/// Returns the payload mount and normalized virtual path when `path` belongs to
/// [`thinpack_vfs::ROOT`] in a packed runtime.
pub(super) fn payload_mount<'s, 'p>(
    state: &'s OpState,
    path: &'p Path,
) -> Option<(&'s VirtualMount, Cow<'p, str>)> {
    let mount = mount(state)?;
    let utf8 = path.to_str()?;
    let virtual_path = normalize_virtual_path(utf8)?;
    Some((mount, virtual_path))
}

pub(super) fn is_virtual_path(state: &OpState, path: &Path) -> bool {
    payload_mount(state, path).is_some()
}

#[cfg(test)]
mod tests {
    use super::{normalize_unix_virtual_path, normalize_windows_virtual_path};

    #[test]
    fn virtual_root_classification_is_lexical() {
        for path in [
            "/__thinpack__",
            "/__thinpack__/",
            "/__thinpack__/data.txt",
            "/__thinpack__/lib/../data.txt",
            "/__thinpack__/missing/../data.txt",
            "/__thinpack__/../__thinpack__/data.txt",
            "/../__thinpack__/data.txt",
        ] {
            assert_eq!(
                normalize_unix_virtual_path(path).as_deref(),
                Some(path),
                "{path} must belong to {}",
                thinpack_vfs::ROOT
            );
        }
        for path in [
            "/",
            "/__thinpack__/..",
            "/__thinpack__/../etc",
            "/__thinpack__/../etc/passwd",
            "/__thinpack__extra",
            "/etc/__thinpack__",
            "__thinpack__/data.txt",
            "./__thinpack__/data.txt",
            "/app",
            "/app/",
            "/app/foo.txt",
            "/app/data.txt",
        ] {
            assert!(
                normalize_unix_virtual_path(path).is_none(),
                "{path} must belong to the host"
            );
        }
    }

    #[test]
    fn windows_virtual_path_normalization_handles_separators_drives_and_edges() {
        for (input, expected) in [
            ("/__thinpack__", "/__thinpack__"),
            ("/__thinpack__/", "/__thinpack__/"),
            ("/__thinpack__/link.txt", "/__thinpack__/link.txt"),
            (r"\__thinpack__", "/__thinpack__"),
            (r"\__thinpack__\", "/__thinpack__/"),
            (r"\__thinpack__\link.txt", "/__thinpack__/link.txt"),
            (r"C:\__thinpack__", "/__thinpack__"),
            (r"C:\__thinpack__\", "/__thinpack__/"),
            (r"C:\__thinpack__\link.txt", "/__thinpack__/link.txt"),
            ("c:/__thinpack__/link.txt", "/__thinpack__/link.txt"),
            (r"D:\__THINPACK__\link.txt", "/__thinpack__/link.txt"),
            (r"C:\\__thinpack__\link.txt", "/__thinpack__/link.txt"),
            (r"\\?\C:\__thinpack__\link.txt", "/__thinpack__/link.txt"),
            (
                r"C:\__thinpack__\node_modules\pkg\",
                "/__thinpack__/node_modules/pkg/",
            ),
            (
                r"\__thinpack__\node_modules\pkg\..\sibling.txt",
                "/__thinpack__/node_modules/pkg/../sibling.txt",
            ),
            (r"C:\__thinpack__\link.txt\.", "/__thinpack__/link.txt/."),
            (
                r"C:\__thinpack__\missing\..\data.txt",
                "/__thinpack__/missing/../data.txt",
            ),
            (r"C:\.\__THINPACK__\data.txt", "/./__thinpack__/data.txt"),
            (
                r"C:\__thinpack__\..\__thinpack__\data.txt",
                "/__thinpack__/../__thinpack__/data.txt",
            ),
        ] {
            assert_eq!(
                normalize_windows_virtual_path(input).as_deref(),
                Some(expected),
                "input: {input}"
            );
        }

        for host in [
            "/",
            r"\",
            r"C:\",
            r"C:\__thinpack__\..",
            r"C:\__thinpack__\..\etc",
            r"\__thinpack__\..\etc",
            r"C:\__thinpack__extra\a",
            r"C:\tmp\__thinpack__\a",
            r"C:__thinpack__\a",
            r"\\server\share\__thinpack__\a",
            r"//server/share/__thinpack__/a",
            r"\\?\UNC\server\share\__thinpack__\a",
            r"\\?\Volume{1234}\__thinpack__\a",
            "__thinpack__/a",
            r".\__thinpack__\a",
        ] {
            assert!(
                normalize_windows_virtual_path(host).is_none(),
                "{host} must belong to the host"
            );
        }
    }
}
