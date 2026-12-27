use std::fmt;

use thinpack_core::uv::io_error_to_uv;
use thinpack_ops::{IntoOpError, JsError, JsErrorBox};

/// A failed operation on a child process, in the shape both JavaScript surfaces need.
///
/// `code` is the symbolic name `node:child_process` sets on `error.code`; `errno` is the
/// libuv code when the failure came from the operating system, carried as an `errno`
/// property on the resulting JavaScript error so both `node:child_process` and
/// `node:cluster` can inspect it without re-encoding on the wire.
#[derive(Clone, Debug)]
pub struct ChildError {
    code: &'static str,
    errno: Option<i32>,
    detail: String,
}

impl ChildError {
    #[must_use]
    pub fn new(code: &'static str, detail: impl fmt::Display) -> Self {
        Self {
            code,
            errno: None,
            detail: detail.to_string(),
        }
    }

    /// Wraps an OS failure under the symbolic code the calling op reports for it.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "`io::Error` is a `map_err` sink; taking a reference would force a closure at every call site"
    )]
    #[must_use]
    pub fn io(code: &'static str, error: std::io::Error) -> Self {
        Self {
            code,
            errno: Some(io_error_to_uv(&error)),
            detail: error.to_string(),
        }
    }

    /// A failed signal: the two answers `kill()` callers distinguish are a process that is
    /// already gone and one this process may not signal.
    #[must_use]
    pub fn signal(error: std::io::Error) -> Self {
        Self::io(signal_code(&error), error)
    }

    /// A failure to start a process, mapping raw OS errors before falling back to `ErrorKind`.
    #[must_use]
    pub fn spawn(error: std::io::Error) -> Self {
        Self::io(spawn_code(&error), error)
    }
}

#[cfg(unix)]
const fn unix_spawn_code(errno: i32) -> Option<&'static str> {
    match errno {
        libc::E2BIG => Some("E2BIG"),
        libc::EACCES => Some("EACCES"),
        libc::EAGAIN => Some("EAGAIN"),
        libc::EBADF => Some("EBADF"),
        libc::EBUSY => Some("EBUSY"),
        libc::EFAULT => Some("EFAULT"),
        libc::EINTR => Some("EINTR"),
        libc::EINVAL => Some("EINVAL"),
        libc::EIO => Some("EIO"),
        libc::EISDIR => Some("EISDIR"),
        libc::ELOOP => Some("ELOOP"),
        libc::EMFILE => Some("EMFILE"),
        libc::ENAMETOOLONG => Some("ENAMETOOLONG"),
        libc::ENFILE => Some("ENFILE"),
        libc::ENOENT => Some("ENOENT"),
        libc::ENOEXEC => Some("ENOEXEC"),
        libc::ENOMEM => Some("ENOMEM"),
        libc::ENOTDIR => Some("ENOTDIR"),
        libc::EPERM => Some("EPERM"),
        libc::EPIPE => Some("EPIPE"),
        libc::ETXTBSY => Some("ETXTBSY"),
        _ => None,
    }
}

fn spawn_code(error: &std::io::Error) -> &'static str {
    #[cfg(unix)]
    if let Some(code) = error.raw_os_error().and_then(unix_spawn_code) {
        return code;
    }

    match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        std::io::ErrorKind::IsADirectory => "EISDIR",
        std::io::ErrorKind::NotADirectory => "ENOTDIR",
        std::io::ErrorKind::InvalidInput => "EINVAL",
        std::io::ErrorKind::BrokenPipe => "EPIPE",
        std::io::ErrorKind::WouldBlock => "EAGAIN",
        std::io::ErrorKind::Interrupted => "EINTR",
        std::io::ErrorKind::OutOfMemory => "ENOMEM",
        std::io::ErrorKind::ResourceBusy => "EBUSY",
        _ => "EIO",
    }
}

impl From<ChildError> for JsErrorBox {
    fn from(error: ChildError) -> Self {
        let boxed = Self::coded(error.code, error.detail);
        match error.errno {
            Some(errno) => boxed.with_property("errno", errno.to_string()),
            None => boxed,
        }
    }
}

impl IntoOpError for ChildError {
    fn into_op_error(self) -> JsError {
        JsErrorBox::from(self).into_op_error()
    }
}

/// The code for a failed `kill`, from the OS error that produced it.
#[cfg(unix)]
fn signal_code(error: &std::io::Error) -> &'static str {
    match error.raw_os_error() {
        Some(libc::ESRCH) => "ESRCH",
        Some(libc::EPERM) => "EPERM",
        _ => "EIO",
    }
}

#[cfg(windows)]
fn signal_code(error: &std::io::Error) -> &'static str {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER};

    match error.raw_os_error().map(i32::cast_unsigned) {
        // `OpenProcess` reports a pid that no longer exists as an invalid parameter.
        Some(ERROR_INVALID_PARAMETER) => "ESRCH",
        Some(ERROR_ACCESS_DENIED) => "EPERM",
        _ => "EIO",
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use thinpack_ops::{IntoOpError as _, JsErrorBox};

    use super::ChildError;

    #[test]
    fn child_error_preserves_code_detail_and_optional_errno() {
        let plain = JsErrorBox::from(ChildError::new("ESRCH", "gone"));
        assert_eq!(plain.get_message(), "ESRCH\0gone");
        assert_eq!(plain.property("errno"), None);

        let os =
            ChildError::spawn(io::Error::new(io::ErrorKind::NotFound, "missing")).into_op_error();
        assert_eq!(os.message, "ENOENT\0missing");
        assert_eq!(
            os.property("errno"),
            Some(thinpack_core::uv::UV_ENOENT.to_string().as_str())
        );
    }

    #[cfg(unix)]
    #[test]
    fn spawn_error_maps_unix_ebadf() {
        let os = ChildError::spawn(io::Error::from_raw_os_error(libc::EBADF)).into_op_error();
        assert!(os.message.starts_with("EBADF\0"), "got: {}", os.message);
        assert_eq!(
            os.property("errno"),
            Some(thinpack_core::uv::UV_EBADF.to_string().as_str())
        );
    }
}
