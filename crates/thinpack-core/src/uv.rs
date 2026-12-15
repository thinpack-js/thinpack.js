//! Minimal libuv-compatible error-code mapping shared by Node capability crates.

use std::ffi::c_int;

macro_rules! uv_errno {
    ($name:ident, $unix:expr, $win:expr) => {
        #[cfg(unix)]
        const $name: c_int = -($unix);
        #[cfg(windows)]
        const $name: c_int = $win;
    };
}

uv_errno!(UV_EAGAIN, libc::EAGAIN, -4088);
uv_errno!(UV_EADDRINUSE, libc::EADDRINUSE, -4091);
uv_errno!(UV_ECONNREFUSED, libc::ECONNREFUSED, -4078);
uv_errno!(UV_EINVAL, libc::EINVAL, -4071);
uv_errno!(UV_ENOTCONN, libc::ENOTCONN, -4053);
uv_errno!(UV_EPIPE, libc::EPIPE, -4047);
uv_errno!(UV_ENOENT, libc::ENOENT, -4058);
uv_errno!(UV_ECONNRESET, libc::ECONNRESET, -4077);
uv_errno!(UV_ECONNABORTED, libc::ECONNABORTED, -4079);
uv_errno!(UV_ETIMEDOUT, libc::ETIMEDOUT, -4039);
uv_errno!(UV_EACCES, libc::EACCES, -4092);

#[cfg(windows)]
const UV_EBUSY: c_int = -4082;
#[cfg(windows)]
const UV_ENOTSOCK: c_int = -4050;

/// Maps an OS I/O error to the closest libuv error code used by Node bindings.
///
/// Unix preserves the raw negative errno when no more specific kind mapping applies;
/// Windows maps the common Winsock and pipe errors to libuv's fixed values.
#[must_use]
pub fn io_error_to_uv(error: &std::io::Error) -> c_int {
    use std::io::ErrorKind;

    #[cfg(windows)]
    if let Some(code) = error.raw_os_error() {
        match code {
            231 => return UV_EBUSY,
            536 => return UV_EAGAIN,
            230 | 233 => return UV_EPIPE,
            _ => {}
        }
    }
    match error.kind() {
        ErrorKind::AddrInUse => UV_EADDRINUSE,
        ErrorKind::AddrNotAvailable => UV_EINVAL,
        ErrorKind::ConnectionRefused => UV_ECONNREFUSED,
        ErrorKind::ConnectionReset => UV_ECONNRESET,
        ErrorKind::ConnectionAborted => UV_ECONNABORTED,
        ErrorKind::NotConnected => UV_ENOTCONN,
        ErrorKind::NotFound => UV_ENOENT,
        ErrorKind::BrokenPipe => UV_EPIPE,
        ErrorKind::InvalidInput => UV_EINVAL,
        ErrorKind::WouldBlock => UV_EAGAIN,
        ErrorKind::TimedOut => UV_ETIMEDOUT,
        ErrorKind::PermissionDenied => UV_EACCES,
        _ => {
            #[cfg(unix)]
            if let Some(code) = error.raw_os_error() {
                return -code;
            }
            #[cfg(windows)]
            if let Some(code) = error.raw_os_error() {
                return match code {
                    10054 => UV_ECONNRESET,
                    10053 => UV_ECONNABORTED,
                    10061 => UV_ECONNREFUSED,
                    10048 => UV_EADDRINUSE,
                    10060 => UV_ETIMEDOUT,
                    10057 => UV_ENOTCONN,
                    10038 => UV_ENOTSOCK,
                    10035 => UV_EAGAIN,
                    _ => UV_EINVAL,
                };
            }
            UV_EINVAL
        }
    }
}
