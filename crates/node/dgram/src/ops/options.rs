use std::net::{IpAddr, Ipv4Addr};

use socket2::SockRef;
use thinpack_ops::{JsErrorBox, OpState, op2};

use super::platform;
use super::{invalid, io_error, socket_of};

#[op2(fast)]
pub(super) fn op_dgram_set_broadcast(
    state: &OpState,
    id: u32,
    broadcast: bool,
) -> Result<(), JsErrorBox> {
    socket_of(state, id)?
        .socket
        .set_broadcast(broadcast)
        .map_err(io_error)
}

#[op2(fast)]
pub(super) fn op_dgram_set_ttl(
    state: &OpState,
    id: u32,
    #[smi] ttl: i32,
) -> Result<(), JsErrorBox> {
    let ttl = ttl_value(ttl, 1)?;
    SockRef::from(&socket_of(state, id)?.socket)
        .set_ttl_v4(ttl)
        .map_err(io_error)
}

#[op2(fast)]
pub(super) fn op_dgram_set_multicast_ttl(
    state: &OpState,
    id: u32,
    #[smi] ttl: i32,
) -> Result<(), JsErrorBox> {
    let ttl = ttl_value(ttl, 0)?;
    let socket = socket_of(state, id)?;
    let sock = SockRef::from(&socket.socket);
    if socket.is_ipv6 {
        sock.set_multicast_hops_v6(ttl).map_err(io_error)
    } else {
        sock.set_multicast_ttl_v4(ttl).map_err(io_error)
    }
}

/// libuv rejects an out-of-range TTL itself: unicast TTL starts at 1, multicast
/// TTL at 0, and both end at 255.
fn ttl_value(value: i32, minimum: i32) -> Result<u32, JsErrorBox> {
    if !(minimum..=255).contains(&value) {
        return Err(invalid());
    }
    #[expect(
        clippy::cast_sign_loss,
        reason = "the range check above proves the value is non-negative"
    )]
    Ok(value as u32)
}

#[op2(fast)]
pub(super) fn op_dgram_set_multicast_loopback(
    state: &OpState,
    id: u32,
    enabled: bool,
) -> Result<(), JsErrorBox> {
    let socket = socket_of(state, id)?;
    let sock = SockRef::from(&socket.socket);
    if socket.is_ipv6 {
        sock.set_multicast_loop_v6(enabled).map_err(io_error)
    } else {
        sock.set_multicast_loop_v4(enabled).map_err(io_error)
    }
}

#[op2(fast)]
pub(super) fn op_dgram_set_multicast_interface(
    state: &OpState,
    id: u32,
    #[string] interface: &str,
) -> Result<(), JsErrorBox> {
    // libuv accepts either family regardless of the socket's own family, and parses
    // the interface before the descriptor is used, so an invalid address reports
    // EINVAL on an unbound socket just as it does on a bound one.
    if let Ok(interface) = interface.parse::<Ipv4Addr>() {
        SockRef::from(&socket_of(state, id)?.socket)
            .set_multicast_if_v4(&interface)
            .map_err(io_error)
    } else {
        let index = platform::interface_index(interface)?;
        SockRef::from(&socket_of(state, id)?.socket)
            .set_multicast_if_v6(index)
            .map_err(io_error)
    }
}

#[op2]
pub(super) fn op_dgram_add_membership(
    state: &OpState,
    id: u32,
    #[string] group: &str,
    #[string] interface: Option<String>,
) -> Result<(), JsErrorBox> {
    membership(state, id, group, interface, true)
}

#[op2]
pub(super) fn op_dgram_drop_membership(
    state: &OpState,
    id: u32,
    #[string] group: &str,
    #[string] interface: Option<String>,
) -> Result<(), JsErrorBox> {
    membership(state, id, group, interface, false)
}

fn membership(
    state: &OpState,
    id: u32,
    group: &str,
    interface: Option<String>,
    join: bool,
) -> Result<(), JsErrorBox> {
    // libuv parses the group before it inspects the handle, so an invalid address
    // reports EINVAL even on a socket that has not been bound yet.
    let group: IpAddr = group.parse().map_err(|_| invalid())?;
    let socket = socket_of(state, id)?;
    let sock = SockRef::from(&socket.socket);
    match (socket.is_ipv6, group) {
        (false, IpAddr::V4(group)) => {
            let interface = match interface {
                Some(interface) if !interface.is_empty() => {
                    interface.parse::<Ipv4Addr>().map_err(|_| invalid())?
                }
                _ => Ipv4Addr::UNSPECIFIED,
            };
            if join {
                sock.join_multicast_v4(&group, &interface)
            } else {
                sock.leave_multicast_v4(&group, &interface)
            }
            .map_err(io_error)
        }
        (true, IpAddr::V6(group)) => {
            let interface = interface
                .as_deref()
                .map_or(Ok(0), platform::interface_index)?;
            if join {
                sock.join_multicast_v6(&group, interface)
            } else {
                sock.leave_multicast_v6(&group, interface)
            }
            .map_err(io_error)
        }
        _ => Err(invalid()),
    }
}

#[op2]
pub(super) fn op_dgram_add_source_membership(
    state: &OpState,
    id: u32,
    #[string] source: &str,
    #[string] group: &str,
    #[string] interface: Option<String>,
) -> Result<(), JsErrorBox> {
    source_membership(state, id, source, group, interface, true)
}

#[op2]
pub(super) fn op_dgram_drop_source_membership(
    state: &OpState,
    id: u32,
    #[string] source: &str,
    #[string] group: &str,
    #[string] interface: Option<String>,
) -> Result<(), JsErrorBox> {
    source_membership(state, id, source, group, interface, false)
}

fn source_membership(
    state: &OpState,
    id: u32,
    source: &str,
    group: &str,
    interface: Option<String>,
    join: bool,
) -> Result<(), JsErrorBox> {
    let source: Ipv4Addr = source.parse().map_err(|_| invalid())?;
    let group: Ipv4Addr = group.parse().map_err(|_| invalid())?;
    let interface = match interface {
        Some(interface) if !interface.is_empty() => {
            interface.parse::<Ipv4Addr>().map_err(|_| invalid())?
        }
        _ => Ipv4Addr::UNSPECIFIED,
    };
    let socket = socket_of(state, id)?;
    if socket.is_ipv6 {
        return Err(invalid());
    }
    platform::source_membership_socket(&socket.socket, source, group, interface, join)
        .map_err(io_error)
}

#[op2(fast)]
pub(super) fn op_dgram_get_buffer_size(
    state: &OpState,
    id: u32,
    recv: bool,
) -> Result<u32, JsErrorBox> {
    let socket = socket_of(state, id)?;
    let sock = SockRef::from(&socket.socket);
    let size = if recv {
        sock.recv_buffer_size()
    } else {
        sock.send_buffer_size()
    }
    .map_err(io_error)?;
    u32::try_from(size).map_err(|_| invalid())
}

#[op2(fast)]
pub(super) fn op_dgram_set_buffer_size(
    state: &OpState,
    id: u32,
    #[smi] size: u32,
    recv: bool,
) -> Result<(), JsErrorBox> {
    let socket = socket_of(state, id)?;
    let size = usize::try_from(size).map_err(|_| invalid())?;
    let sock = SockRef::from(&socket.socket);
    if recv {
        sock.set_recv_buffer_size(size).map_err(io_error)
    } else {
        sock.set_send_buffer_size(size).map_err(io_error)
    }
}
