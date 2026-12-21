use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use socket2::{SockRef, Socket};
#[cfg(unix)]
use thinpack_core::fd::{FdKind, fd_kind, set_nonblocking};
use thinpack_ops::JsErrorBox;
use tokio::net::UdpSocket;

use super::invalid;

#[cfg(all(
    unix,
    not(any(
        target_os = "solaris",
        target_os = "illumos",
        target_os = "cygwin",
        target_os = "nuttx",
        target_os = "wasi"
    ))
))]
pub(super) fn set_reuse_port(socket: &Socket) -> io::Result<()> {
    socket.set_reuse_port(true)
}

#[cfg(not(all(
    unix,
    not(any(
        target_os = "solaris",
        target_os = "illumos",
        target_os = "cygwin",
        target_os = "nuttx",
        target_os = "wasi"
    ))
)))]
pub(super) fn set_reuse_port(_socket: &Socket) -> io::Result<()> {
    // Windows and targets without SO_REUSEPORT do not select one in libuv either.
    Ok(())
}

/// libuv's `uv__udp_disconnect` treats `EAFNOSUPPORT` and `EINVAL` as success on BSD
/// and QNX: some kernels drop the peer before reporting that the `AF_UNSPEC`
/// address is unsupported.
#[cfg(unix)]
const DISCONNECT_ERRORS_DROP_PEER: bool = cfg!(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly",
    target_os = "nto",
));

#[cfg(unix)]
pub(super) fn disconnect(socket: &UdpSocket) -> io::Result<()> {
    use std::os::fd::AsRawFd;

    // `connect` to AF_UNSPEC is how libuv's uv__udp_disconnect drops a UDP peer.
    // The address is a bare `sockaddr`, not `sockaddr_storage`: the BSDs compare
    // the caller's length against the connected address and libuv passes 16 bytes.
    // SAFETY: an all-zero `sockaddr` is a valid value; the family is set below.
    let mut address: libc::sockaddr = unsafe { std::mem::zeroed() };
    #[expect(
        clippy::cast_possible_truncation,
        reason = "AF_UNSPEC is zero, which fits every `sa_family_t`"
    )]
    let family = libc::AF_UNSPEC as libc::sa_family_t;
    address.sa_family = family;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "`sockaddr` is 16 bytes, far smaller than `socklen_t`"
    )]
    let length = std::mem::size_of::<libc::sockaddr>() as libc::socklen_t;

    let result = loop {
        // SAFETY: `socket` owns an open descriptor, and `address` is a correctly
        // sized `sockaddr` whose family is AF_UNSPEC.
        let result = unsafe { libc::connect(socket.as_raw_fd(), &raw const address, length) };
        if result == 0 {
            break Ok(());
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINTR) {
            break Err(error);
        }
    };

    match result {
        Err(error)
            if DISCONNECT_ERRORS_DROP_PEER
                && matches!(
                    error.raw_os_error(),
                    Some(libc::EAFNOSUPPORT | libc::EINVAL)
                ) =>
        {
            Ok(())
        }
        result => result,
    }
}

#[cfg(windows)]
pub(super) fn disconnect(socket: &UdpSocket) -> io::Result<()> {
    use std::os::windows::io::AsRawSocket;

    use windows_sys::Win32::Networking::WinSock::{AF_UNSPEC, SOCKADDR, connect};

    let address = SOCKADDR {
        sa_family: AF_UNSPEC,
        sa_data: [0; 14],
    };
    let length = i32::try_from(std::mem::size_of::<SOCKADDR>()).expect("SOCKADDR fits in i32");
    // SAFETY: the socket is open, and `address` is a correctly sized `sockaddr`
    // with AF_UNSPEC, which Winsock treats as a disconnect.
    let result = unsafe { connect(socket.as_raw_socket() as usize, &raw const address, length) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// `connect(2)` on a UDP socket records the peer locally without waiting for
/// network I/O, which is what `connectSync` calls directly.
pub(super) fn connect(socket: &UdpSocket, address: SocketAddr) -> io::Result<()> {
    let address = socket2::SockAddr::from(address);
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;

        loop {
            // SAFETY: `socket` owns an open descriptor and `address` is a valid
            // `sockaddr` for its length; `connect` reports failure by return value.
            let result = unsafe {
                libc::connect(socket.as_raw_fd(), address.as_ptr().cast(), address.len())
            };
            if result == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EINTR) {
                return Err(error);
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;

        use windows_sys::Win32::Networking::WinSock::connect;

        let length = address.len();
        // SAFETY: `socket` owns an open SOCKET and `address` is a valid sockaddr
        // for `length` bytes; `connect` reports failure by return value.
        let result = unsafe {
            connect(
                socket.as_raw_socket() as usize,
                address.as_ptr().cast(),
                length,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

/// Adopts an existing UDP descriptor, matching `uv_udp_open`: the descriptor
/// becomes non-blocking and the returned socket owns it.
#[cfg(unix)]
pub(super) fn open_udp_fd(fd: i32) -> Result<(UdpSocket, bool), JsErrorBox> {
    use std::os::fd::FromRawFd;

    let kind = fd_kind(fd);
    if !matches!(kind, FdKind::Udp) {
        return Err(JsErrorBox::coded("ERR_INVALID_FD_TYPE", kind.name()));
    }
    set_nonblocking(fd).map_err(super::io_error)?;
    // SAFETY: `fd` was verified to be a UDP socket above; `from_raw_fd` takes
    // ownership so the descriptor closes exactly once with the socket.
    let socket = unsafe { std::net::UdpSocket::from_raw_fd(fd) };
    let is_ipv6 = socket.local_addr().map_err(super::io_error)?.is_ipv6();
    let socket = UdpSocket::from_std(socket).map_err(super::io_error)?;
    Ok((socket, is_ipv6))
}

#[cfg(windows)]
pub(super) fn open_udp_fd(_fd: i32) -> Result<(UdpSocket, bool), JsErrorBox> {
    Err(JsErrorBox::coded(
        "ENOTSUP",
        "socket handles are not supported on Windows yet",
    ))
}

#[cfg(not(any(
    target_os = "dragonfly",
    target_os = "haiku",
    target_os = "hurd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "redox",
    target_os = "fuchsia",
    target_os = "nto",
    target_os = "espidf",
    target_os = "vita",
    target_os = "wasi",
    target_os = "horizon"
)))]
pub(super) fn source_membership_socket(
    socket: &UdpSocket,
    source: Ipv4Addr,
    group: Ipv4Addr,
    interface: Ipv4Addr,
    join: bool,
) -> io::Result<()> {
    let sock = SockRef::from(socket);
    if join {
        sock.join_ssm_v4(&source, &group, &interface)
    } else {
        sock.leave_ssm_v4(&source, &group, &interface)
    }
}

#[cfg(any(
    target_os = "dragonfly",
    target_os = "haiku",
    target_os = "hurd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "redox",
    target_os = "fuchsia",
    target_os = "nto",
    target_os = "espidf",
    target_os = "vita",
    target_os = "wasi",
    target_os = "horizon"
))]
pub(super) fn source_membership_socket(
    _socket: &UdpSocket,
    _source: Ipv4Addr,
    _group: Ipv4Addr,
    _interface: Ipv4Addr,
    _join: bool,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "source-specific multicast is not supported on this platform",
    ))
}

/// Resolves an IPv6 zone identifier the way libuv's `uv_ip6_addr` does: a
/// numeric scope is used directly, and a name is looked up with
/// `if_nametoindex` on Unix (Windows scopes are numeric).
pub(super) fn scope_id(scope: &str) -> Result<u32, JsErrorBox> {
    if let Ok(index) = scope.parse::<u32>() {
        return Ok(index);
    }
    #[cfg(unix)]
    {
        use std::ffi::CString;

        let name = CString::new(scope).map_err(|_| invalid())?;
        // SAFETY: `name` is a valid NUL-terminated C string that outlives the call.
        Ok(unsafe { libc::if_nametoindex(name.as_ptr()) })
    }
    #[cfg(not(unix))]
    {
        Ok(0)
    }
}

/// Resolves the interface part of an IPv6 multicast address, which libuv's
/// `setMulticastInterface` accepts as a bare address or an address with a zone.
pub(super) fn interface_index(interface: &str) -> Result<u32, JsErrorBox> {
    let Some((address, scope)) = interface.split_once('%') else {
        interface.parse::<Ipv6Addr>().map_err(|_| invalid())?;
        return Ok(0);
    };
    address.parse::<Ipv6Addr>().map_err(|_| invalid())?;
    scope_id(scope)
}
