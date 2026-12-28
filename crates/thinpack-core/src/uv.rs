//! Portable libuv-compatible error codes and `std::io::Error` mapping shared by
//! Node capability crates.

use std::ffi::c_int;
use std::io::ErrorKind;

/// libuv's end-of-file sentinel (`UV__EOF` in `include/uv/errno.h`).
pub const UV_EOF: c_int = -4095;

macro_rules! uv_errno {
    ($name:ident, $unix:expr, $win:expr) => {
        #[cfg(unix)]
        pub const $name: c_int = -($unix);
        #[cfg(not(unix))]
        pub const $name: c_int = $win;
    };
}

uv_errno!(UV_EACCES, libc::EACCES, -4092);
uv_errno!(UV_EADDRINUSE, libc::EADDRINUSE, -4091);
uv_errno!(UV_EADDRNOTAVAIL, libc::EADDRNOTAVAIL, -4090);
uv_errno!(UV_EAGAIN, libc::EAGAIN, -4088);
uv_errno!(UV_EBADF, libc::EBADF, -4083);
uv_errno!(UV_EBUSY, libc::EBUSY, -4082);
uv_errno!(UV_ECANCELED, libc::ECANCELED, -4081);
uv_errno!(UV_ECONNABORTED, libc::ECONNABORTED, -4079);
uv_errno!(UV_ECONNREFUSED, libc::ECONNREFUSED, -4078);
uv_errno!(UV_ECONNRESET, libc::ECONNRESET, -4077);
uv_errno!(UV_EEXIST, libc::EEXIST, -4075);
uv_errno!(UV_EINTR, libc::EINTR, -4072);
uv_errno!(UV_EINVAL, libc::EINVAL, -4071);
uv_errno!(UV_EIO, libc::EIO, -4070);
uv_errno!(UV_EISDIR, libc::EISDIR, -4068);
uv_errno!(UV_EMSGSIZE, libc::EMSGSIZE, -4065);
uv_errno!(UV_ENOENT, libc::ENOENT, -4058);
uv_errno!(UV_ENOSPC, libc::ENOSPC, -4055);
uv_errno!(UV_ENOTCONN, libc::ENOTCONN, -4053);
uv_errno!(UV_ENOTDIR, libc::ENOTDIR, -4052);
uv_errno!(UV_ENOTEMPTY, libc::ENOTEMPTY, -4051);
uv_errno!(UV_ENOTSOCK, libc::ENOTSOCK, -4050);
uv_errno!(UV_ENOTSUP, libc::ENOTSUP, -4049);
uv_errno!(UV_EPERM, libc::EPERM, -4048);
uv_errno!(UV_EPIPE, libc::EPIPE, -4047);
uv_errno!(UV_EROFS, libc::EROFS, -4043);
uv_errno!(UV_ESRCH, libc::ESRCH, -4040);
uv_errno!(UV_ETIMEDOUT, libc::ETIMEDOUT, -4039);
uv_errno!(UV_EXDEV, libc::EXDEV, -4037);
uv_errno!(UV_EFBIG, libc::EFBIG, -4036);

#[cfg(windows)]
const fn windows_os_error_to_uv(code: i32) -> Option<c_int> {
    match code {
        2 | 3 | 123 | 206 => Some(UV_ENOENT),
        5 | 10013 => Some(UV_EACCES),
        6 | 10009 => Some(UV_EBADF),
        19 => Some(UV_EROFS),
        32 | 33 | 170 | 231 => Some(UV_EBUSY),
        39 | 112 => Some(UV_ENOSPC),
        80 | 183 => Some(UV_EEXIST),
        87 | 10022 => Some(UV_EINVAL),
        109 | 230 | 232 | 233 => Some(UV_EPIPE),
        145 => Some(UV_ENOTEMPTY),
        267 => Some(UV_ENOTDIR),
        536 | 10035 => Some(UV_EAGAIN),
        995 => Some(UV_ECANCELED),
        1225 | 10061 => Some(UV_ECONNREFUSED),
        10004 => Some(UV_EINTR),
        10038 => Some(UV_ENOTSOCK),
        10040 => Some(UV_EMSGSIZE),
        10045 => Some(UV_ENOTSUP),
        10048 => Some(UV_EADDRINUSE),
        10049 => Some(UV_EADDRNOTAVAIL),
        10053 => Some(UV_ECONNABORTED),
        10054 => Some(UV_ECONNRESET),
        10057 => Some(UV_ENOTCONN),
        10060 => Some(UV_ETIMEDOUT),
        _ => None,
    }
}

/// Maps an OS I/O error to the closest libuv error code used by Node bindings.
///
/// Unix preserves the raw negative errno directly so specific POSIX errors
/// (`EMSGSIZE`, `EADDRNOTAVAIL`, `EBADF`, `ENOTSUP`, etc.) are never collapsed
/// by [`ErrorKind`]. Windows translates common Win32 and Winsock codes first,
/// then falls back to [`ErrorKind`].
#[must_use]
pub fn io_error_to_uv(error: &std::io::Error) -> c_int {
    #[cfg(unix)]
    if let Some(code) = error.raw_os_error() {
        return -code;
    }

    #[cfg(windows)]
    if let Some(code) = error.raw_os_error().and_then(windows_os_error_to_uv) {
        return code;
    }

    match error.kind() {
        ErrorKind::AlreadyExists => UV_EEXIST,
        ErrorKind::AddrInUse => UV_EADDRINUSE,
        ErrorKind::AddrNotAvailable => UV_EADDRNOTAVAIL,
        ErrorKind::BrokenPipe => UV_EPIPE,
        ErrorKind::ConnectionAborted => UV_ECONNABORTED,
        ErrorKind::ConnectionRefused => UV_ECONNREFUSED,
        ErrorKind::ConnectionReset => UV_ECONNRESET,
        ErrorKind::CrossesDevices => UV_EXDEV,
        ErrorKind::DirectoryNotEmpty => UV_ENOTEMPTY,
        ErrorKind::FileTooLarge => UV_EFBIG,
        ErrorKind::Interrupted => UV_EINTR,
        ErrorKind::IsADirectory => UV_EISDIR,
        ErrorKind::NotADirectory => UV_ENOTDIR,
        ErrorKind::NotConnected => UV_ENOTCONN,
        ErrorKind::NotFound => UV_ENOENT,
        ErrorKind::PermissionDenied => UV_EACCES,
        ErrorKind::ReadOnlyFilesystem => UV_EROFS,
        ErrorKind::ResourceBusy => UV_EBUSY,
        ErrorKind::StorageFull => UV_ENOSPC,
        ErrorKind::TimedOut => UV_ETIMEDOUT,
        ErrorKind::Unsupported => UV_ENOTSUP,
        ErrorKind::WouldBlock => UV_EAGAIN,
        _ => UV_EINVAL,
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, ErrorKind};

    use super::{
        UV_EACCES, UV_EADDRNOTAVAIL, UV_EAGAIN, UV_EBADF, UV_EEXIST, UV_EINVAL, UV_EISDIR,
        UV_EMSGSIZE, UV_ENOENT, UV_ENOTSUP, UV_EPIPE, io_error_to_uv,
    };

    #[cfg(unix)]
    #[test]
    fn unix_preserves_raw_os_errno_before_error_kind_fallback() {
        // `EMSGSIZE` maps to `ErrorKind::InvalidInput` on some platforms;
        // raw errno preservation keeps it distinct from `EINVAL`.
        assert_eq!(
            io_error_to_uv(&io::Error::from_raw_os_error(libc::EMSGSIZE)),
            UV_EMSGSIZE
        );
        assert_eq!(
            io_error_to_uv(&io::Error::from_raw_os_error(libc::ENOENT)),
            UV_ENOENT
        );
        assert_eq!(
            io_error_to_uv(&io::Error::from_raw_os_error(libc::EADDRNOTAVAIL)),
            UV_EADDRNOTAVAIL
        );
        assert_eq!(
            io_error_to_uv(&io::Error::from_raw_os_error(libc::EBADF)),
            UV_EBADF
        );
        assert_eq!(
            io_error_to_uv(&io::Error::from_raw_os_error(libc::ENOTSUP)),
            UV_ENOTSUP
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_maps_winsock_and_pipe_codes_before_error_kind_fallback() {
        assert_eq!(
            io_error_to_uv(&io::Error::from_raw_os_error(10040)),
            UV_EMSGSIZE
        );
        assert_eq!(
            io_error_to_uv(&io::Error::from_raw_os_error(10049)),
            UV_EADDRNOTAVAIL
        );
        assert_eq!(io_error_to_uv(&io::Error::from_raw_os_error(6)), UV_EBADF);
        assert_eq!(io_error_to_uv(&io::Error::from_raw_os_error(230)), UV_EPIPE);
        assert_eq!(
            io_error_to_uv(&io::Error::from_raw_os_error(536)),
            UV_EAGAIN
        );
    }

    #[test]
    fn error_kind_fallback_maps_synthetic_io_errors() {
        assert_eq!(
            io_error_to_uv(&io::Error::new(ErrorKind::NotFound, "missing")),
            UV_ENOENT
        );
        assert_eq!(
            io_error_to_uv(&io::Error::new(ErrorKind::PermissionDenied, "denied")),
            UV_EACCES
        );
        assert_eq!(
            io_error_to_uv(&io::Error::new(ErrorKind::AlreadyExists, "exists")),
            UV_EEXIST
        );
        assert_eq!(
            io_error_to_uv(&io::Error::new(ErrorKind::IsADirectory, "dir")),
            UV_EISDIR
        );
        assert_eq!(
            io_error_to_uv(&io::Error::new(ErrorKind::WouldBlock, "again")),
            UV_EAGAIN
        );
        assert_eq!(
            io_error_to_uv(&io::Error::new(ErrorKind::BrokenPipe, "pipe")),
            UV_EPIPE
        );
        assert_eq!(
            io_error_to_uv(&io::Error::new(ErrorKind::Unsupported, "unsupported")),
            UV_ENOTSUP
        );
        assert_eq!(io_error_to_uv(&io::Error::other("unknown")), UV_EINVAL);
    }
}
