//! UDP datagram sockets for `node:dgram`.
//!
//! `dgram.js` owns Node's public API: argument parsing, lookup, the receive pump, and
//! the wait that lets `send()` implicitly bind. This layer is the libuv-shaped core:
//! a per-runtime table of bound sockets addressed by an id, one pending `recv_from` per
//! bound socket, and the socket options `dgram.Socket` exposes. Addresses are always numeric here;
//! `op_dgram_lookup` is the only name-resolution entry point, which keeps a custom
//! `lookup` option in JavaScript where Node keeps it.

mod options;
mod platform;

use std::cell::RefCell;
use std::io;
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::rc::Rc;

use rustc_hash::FxHashMap;
use socket2::{Domain, Protocol, Socket, Type};
use thinpack_core::CancelFlag;
use thinpack_core::uv::{UV_EBADF, UV_EINVAL, io_error_to_uv};
use thinpack_ops::serde::Serialize;
use thinpack_ops::{JsErrorBox, OpDecl, OpState, op2};
use tokio::net::UdpSocket;

/// Receive buffer large enough for any UDP payload (the IPv6 maximum is 65527 bytes).
const MAX_DATAGRAM: usize = 65536;

/// `op_dgram_bind` flags: the requested address family and the bind options
/// Node's `createSocket` accepts.
const FLAG_UDP6: u8 = 1 << 0;
const FLAG_REUSE_ADDR: u8 = 1 << 1;
const FLAG_REUSE_PORT: u8 = 1 << 2;
const FLAG_IPV6_ONLY: u8 = 1 << 3;

pub(crate) const OPS: &[OpDecl] = &[
    op_dgram_lookup(),
    op_dgram_bind(),
    op_dgram_open_fd(),
    op_dgram_connect(),
    op_dgram_connect_sync(),
    op_dgram_disconnect(),
    op_dgram_try_send(),
    op_dgram_send(),
    op_dgram_recv(),
    op_dgram_last_remote(),
    op_dgram_close(),
    op_dgram_local_info(),
    op_dgram_remote_info(),
    options::op_dgram_set_broadcast(),
    options::op_dgram_set_ttl(),
    options::op_dgram_set_multicast_ttl(),
    options::op_dgram_set_multicast_loopback(),
    options::op_dgram_set_multicast_interface(),
    options::op_dgram_add_membership(),
    options::op_dgram_drop_membership(),
    options::op_dgram_add_source_membership(),
    options::op_dgram_drop_source_membership(),
    options::op_dgram_get_buffer_size(),
    options::op_dgram_set_buffer_size(),
];

/// Sockets owned by one runtime. Keeping the table in `OpState` gives every isolate
/// (including a worker) its own handles and cancellation state; closing an entry
/// cancels its pending receive before the socket is dropped.
#[derive(Debug)]
pub(crate) struct DgramSockets {
    next_id: u32,
    sockets: FxHashMap<u32, Rc<DgramSocket>>,
}

#[derive(Debug)]
struct DgramSocket {
    socket: UdpSocket,
    is_ipv6: bool,
    cancel: CancelFlag,
    last_remote: RefCell<Option<SocketAddr>>,
}

impl DgramSocket {
    async fn recv_vec(&self) -> Result<(Vec<u8>, SocketAddr), JsErrorBox> {
        let mut buffer = Vec::with_capacity(MAX_DATAGRAM);
        loop {
            match self.socket.try_recv_buf_from(&mut buffer) {
                Ok((_read, remote)) => return Ok((buffer, remote)),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    drop(buffer);
                    break;
                }
                Err(error) => return Err(io_error(error)),
            }
        }
        loop {
            self.cancel
                .race(self.socket.readable())
                .await
                .ok_or_else(cancelled_error)?
                .map_err(io_error)?;
            let mut buffer = Vec::with_capacity(MAX_DATAGRAM);
            match self.socket.try_recv_buf_from(&mut buffer) {
                Ok((_read, remote)) => return Ok((buffer, remote)),
                Err(error)
                    if error.kind() == io::ErrorKind::Interrupted
                        || error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(io_error(error)),
            }
        }
    }
}

impl Default for DgramSockets {
    fn default() -> Self {
        Self {
            next_id: 1,
            sockets: FxHashMap::default(),
        }
    }
}

impl DgramSockets {
    fn insert(&mut self, socket: UdpSocket, is_ipv6: bool) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        self.sockets.insert(
            id,
            Rc::new(DgramSocket {
                socket,
                is_ipv6,
                cancel: CancelFlag::new(),
                last_remote: RefCell::new(None),
            }),
        );
        id
    }

    fn get(&self, id: u32) -> Result<Rc<DgramSocket>, JsErrorBox> {
        self.sockets
            .get(&id)
            .map(Rc::clone)
            .ok_or_else(|| uv_error(UV_EBADF))
    }

    fn remove(&mut self, id: u32) -> Option<Rc<DgramSocket>> {
        self.sockets.remove(&id)
    }
}

impl Drop for DgramSockets {
    fn drop(&mut self) {
        for socket in self.sockets.values() {
            socket.cancel.cancel();
        }
    }
}

fn socket_of(state: &OpState, id: u32) -> Result<Rc<DgramSocket>, JsErrorBox> {
    state.borrow::<DgramSockets>().get(id)
}

fn socket_in(state: &Rc<RefCell<OpState>>, id: u32) -> Result<Rc<DgramSocket>, JsErrorBox> {
    let state = state.borrow();
    socket_of(&state, id)
}

fn uv_error(code: std::ffi::c_int) -> JsErrorBox {
    JsErrorBox::new("Error", code.to_string())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "`io::Error` is a `map_err` sink: taking a reference would only force a closure at every call site"
)]
fn io_error(error: io::Error) -> JsErrorBox {
    uv_error(io_error_to_uv(&error))
}

fn invalid() -> JsErrorBox {
    uv_error(UV_EINVAL)
}

fn cancelled_error() -> JsErrorBox {
    JsErrorBox::coded("ECANCELED", "receive aborted")
}

fn family_name(address: &IpAddr) -> String {
    if address.is_ipv4() {
        "IPv4".to_owned()
    } else {
        "IPv6".to_owned()
    }
}

#[derive(Debug, Serialize)]
#[serde(crate = "thinpack_ops::serde")]
struct SocketInfo {
    address: String,
    family: String,
    port: u16,
}

#[op2(async(lazy))]
#[string]
async fn op_dgram_lookup(#[string] host: String, family: u8) -> Result<String, JsErrorBox> {
    let mut addresses = tokio::net::lookup_host((host.as_str(), 0))
        .await
        .map_err(|_| name_error())?;
    addresses
        .find(|address| {
            if family == 4 {
                address.is_ipv4()
            } else {
                address.is_ipv6()
            }
        })
        .map(|address| address.ip().to_string())
        .ok_or_else(name_error)
}

fn name_error() -> JsErrorBox {
    JsErrorBox::new("Error", "ENOTFOUND")
}

#[op2]
fn op_dgram_bind(
    state: &mut OpState,
    #[string] address: &str,
    #[smi] port: u16,
    flags: u8,
) -> Result<u32, JsErrorBox> {
    let address = socket_addr(address, port)?;
    let is_ipv6 = flags & FLAG_UDP6 != 0;
    if address.is_ipv6() != is_ipv6 {
        return Err(invalid());
    }
    let domain = if is_ipv6 { Domain::IPV6 } else { Domain::IPV4 };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP)).map_err(io_error)?;
    socket
        .set_reuse_address(flags & FLAG_REUSE_ADDR != 0)
        .map_err(io_error)?;
    if flags & FLAG_REUSE_PORT != 0
        || (platform::REUSE_ADDR_SETS_REUSE_PORT && flags & FLAG_REUSE_ADDR != 0)
    {
        platform::set_reuse_port(&socket).map_err(io_error)?;
    }
    if is_ipv6 && flags & FLAG_IPV6_ONLY != 0 {
        socket.set_only_v6(true).map_err(io_error)?;
    }
    socket.bind(&address.into()).map_err(io_error)?;
    socket.set_nonblocking(true).map_err(io_error)?;

    let socket: std::net::UdpSocket = socket.into();
    let socket = UdpSocket::from_std(socket).map_err(io_error)?;
    Ok(state.borrow_mut::<DgramSockets>().insert(socket, is_ipv6))
}

/// Parses a numeric address, accepting an IPv6 zone identifier for the scope
/// ID the way libuv's `uv_ip6_addr` does.
fn parse_ip(address: &str) -> Result<(IpAddr, u32), JsErrorBox> {
    if let Some((address, scope)) = address.split_once('%') {
        let ip: Ipv6Addr = address.parse().map_err(|_| invalid())?;
        return Ok((IpAddr::V6(ip), platform::scope_id(scope)?));
    }
    address.parse().map(|ip| (ip, 0)).map_err(|_| invalid())
}

fn socket_addr(address: &str, port: u16) -> Result<SocketAddr, JsErrorBox> {
    let (ip, scope) = parse_ip(address)?;
    Ok(match ip {
        IpAddr::V4(ip) => SocketAddr::new(IpAddr::V4(ip), port),
        IpAddr::V6(ip) => SocketAddr::V6(SocketAddrV6::new(ip, port, 0, scope)),
    })
}

#[op2]
fn op_dgram_open_fd(state: &mut OpState, fd: i32) -> Result<u32, JsErrorBox> {
    if fd <= 0 {
        return Err(uv_error(UV_EBADF));
    }
    let (socket, is_ipv6) = platform::open_udp_fd(fd)?;
    Ok(state.borrow_mut::<DgramSockets>().insert(socket, is_ipv6))
}

#[op2(async(lazy))]
async fn op_dgram_connect(
    state: Rc<RefCell<OpState>>,
    id: u32,
    #[string] address: String,
    #[smi] port: u16,
) -> Result<(), JsErrorBox> {
    let socket = socket_in(&state, id)?;
    let address = socket_addr(&address, port)?;
    socket.socket.connect(address).await.map_err(io_error)
}

#[op2]
fn op_dgram_connect_sync(
    state: &OpState,
    id: u32,
    #[string] address: &str,
    #[smi] port: u16,
) -> Result<(), JsErrorBox> {
    let socket = socket_of(state, id)?;
    let address = socket_addr(address, port)?;
    platform::connect(&socket.socket, address).map_err(io_error)
}

#[op2]
fn op_dgram_disconnect(state: &OpState, id: u32) -> Result<(), JsErrorBox> {
    platform::disconnect(&socket_of(state, id)?.socket).map_err(io_error)
}

#[op2]
fn op_dgram_try_send(
    state: &OpState,
    id: u32,
    #[buffer] data: &[u8],
    #[string] address: Option<&str>,
    #[smi] port: u16,
) -> Result<i32, JsErrorBox> {
    let socket = socket_of(state, id)?;
    let target = match address {
        Some(address) => Some(socket_addr(address, port)?),
        None => None,
    };
    loop {
        let result = target.map_or_else(
            || socket.socket.try_send(data),
            |addr| socket.socket.try_send_to(data, addr),
        );
        match result {
            Ok(sent) => return Ok(i32::try_from(sent).unwrap_or(i32::MAX)),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(-1),
            Err(error) => return Err(io_error(error)),
        }
    }
}

#[op2(async(lazy))]
async fn op_dgram_send(
    state: Rc<RefCell<OpState>>,
    id: u32,
    #[buffer(copy)] data: Vec<u8>,
    #[string] address: Option<String>,
    #[smi] port: u16,
) -> Result<u32, JsErrorBox> {
    let socket = socket_in(&state, id)?;
    let sent = match address {
        Some(address) => {
            let address = socket_addr(&address, port)?;
            socket
                .socket
                .send_to(&data, address)
                .await
                .map_err(io_error)?
        }
        None => socket.socket.send(&data).await.map_err(io_error)?,
    };
    Ok(u32::try_from(sent).unwrap_or(u32::MAX))
}

#[op2(async(lazy))]
#[buffer]
async fn op_dgram_recv(state: Rc<RefCell<OpState>>, id: u32) -> Result<Vec<u8>, JsErrorBox> {
    let socket = socket_in(&state, id)?;
    let (mut buffer, remote) = socket.recv_vec().await?;
    *socket.last_remote.borrow_mut() = Some(remote);
    if buffer.len() > 256 && buffer.capacity() > buffer.len().saturating_mul(4) {
        buffer.shrink_to_fit();
    }
    Ok(buffer)
}

#[op2]
#[string]
fn op_dgram_last_remote(state: &OpState, id: u32) -> Result<String, JsErrorBox> {
    let socket = socket_of(state, id)?;
    let remote = socket
        .last_remote
        .borrow_mut()
        .take()
        .ok_or_else(|| uv_error(UV_EBADF))?;
    Ok(format!("{}\0{}", remote.ip(), remote.port()))
}

#[op2]
fn op_dgram_close(state: &mut OpState, id: u32) {
    if let Some(socket) = state.borrow_mut::<DgramSockets>().remove(id) {
        socket.cancel.cancel();
    }
}

#[op2]
#[serde]
fn op_dgram_local_info(state: &OpState, id: u32) -> Result<SocketInfo, JsErrorBox> {
    let socket = socket_of(state, id)?;
    let local = socket.socket.local_addr().map_err(io_error)?;
    Ok(SocketInfo {
        address: local.ip().to_string(),
        family: family_name(&local.ip()),
        port: local.port(),
    })
}

#[op2]
#[serde]
fn op_dgram_remote_info(state: &OpState, id: u32) -> Result<SocketInfo, JsErrorBox> {
    let socket = socket_of(state, id)?;
    let remote = socket.socket.peer_addr().map_err(io_error)?;
    Ok(SocketInfo {
        address: remote.ip().to_string(),
        family: family_name(&remote.ip()),
        port: remote.port(),
    })
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};

    use super::{parse_ip, socket_addr};

    #[test]
    fn address_parsing_carries_ipv6_zone_scope() {
        let (ip, scope) = parse_ip("fe80::1%42").expect("zone identifier");
        assert_eq!(ip, IpAddr::V6("fe80::1".parse::<Ipv6Addr>().expect("IPv6")));
        assert_eq!(scope, 42);
        assert_eq!(
            socket_addr("fe80::1%42", 5353).expect("scoped address"),
            SocketAddr::V6(SocketAddrV6::new(
                "fe80::1".parse().expect("IPv6"),
                5353,
                0,
                42,
            ))
        );
        assert!(parse_ip("127.0.0.1%1").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn open_udp_fd_adopts_udp_and_rejects_other_sockets() {
        use std::os::fd::{AsRawFd, IntoRawFd};

        use super::platform;

        let tcp = std::net::TcpListener::bind("127.0.0.1:0").expect("TCP listener");
        let error = platform::open_udp_fd(tcp.as_raw_fd()).expect_err("TCP is not UDP");
        assert_eq!(error.get_message(), "ERR_INVALID_FD_TYPE\0TCP");
        drop(tcp);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .expect("Tokio runtime");
        let _guard = runtime.enter();

        let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("UDP socket");
        let local = udp.local_addr().expect("local address");
        let (socket, is_ipv6) =
            platform::open_udp_fd(udp.into_raw_fd()).expect("UDP descriptor opens");
        assert!(!is_ipv6);
        assert_eq!(socket.local_addr().expect("adopted address"), local);
    }
}
