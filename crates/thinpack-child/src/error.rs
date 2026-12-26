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

    /// A failure to start a process, which is the one place the error kind selects the code.
    #[must_use]
    pub fn spawn(error: std::io::Error) -> Self {
        let code = match error.kind() {
            std::io::ErrorKind::NotFound => "ENOENT",
            std::io::ErrorKind::PermissionDenied => "EACCES",
            _ => "EIO",
        };
        Self::io(code, error)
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
}
