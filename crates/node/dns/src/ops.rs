use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::net::{IpAddr, SocketAddr};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use hickory_resolver::config::{NameServerConfig, ResolveHosts, ResolverConfig};
use hickory_resolver::lookup::Lookup;
use hickory_resolver::net::runtime::{RuntimeProvider, TokioRuntimeProvider};
use hickory_resolver::net::{DnsError, NetError};
use hickory_resolver::proto::op::ResponseCode;
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::{Resolver, ResolverBuilder, TokioResolver};
use thinpack_ops::serde::Serialize;
use thinpack_ops::{JsErrorBox, OpDecl, OpState, op2};

// libuv-style getaddrinfo errno numbers (`UV__EAI_*` in libuv's errno.h), the
// error contract of `op_dns_lookup`: the JS layer reports them as
// `error.errno` and derives `error.code` the way Node's `DNSException` does
// (EAI_NODATA/EAI_NONAME become ENOTFOUND, everything else keeps its EAI_*
// name).
const EAI_AGAIN: i32 = -3001;
const EAI_BADFLAGS: i32 = -3002;
const EAI_FAIL: i32 = -3004;
const EAI_FAMILY: i32 = -3005;
const EAI_MEMORY: i32 = -3006;
#[cfg(windows)]
const EAI_NODATA: i32 = -3007;
const EAI_NONAME: i32 = -3008;
const EAI_SERVICE: i32 = -3010;
const EAI_SOCKTYPE: i32 = -3011;

const MAX_CACHED_RESOLVERS: usize = 32;

/// The platform's `AI_*` values, which Node re-exports as `dns.V4MAPPED`,
/// `dns.ADDRCONFIG` and `dns.ALL` ("V4MAPPED", "ADDRCONFIG", "ALL" order).
/// The POSIX headers and Winsock number the flags differently.
#[cfg(unix)]
const AI_FLAGS: [u32; 3] = [
    libc::AI_V4MAPPED as u32,
    libc::AI_ADDRCONFIG as u32,
    libc::AI_ALL as u32,
];
#[cfg(windows)]
const AI_FLAGS: [u32; 3] = [
    windows_sys::Win32::Networking::WinSock::AI_V4MAPPED,
    windows_sys::Win32::Networking::WinSock::AI_ADDRCONFIG,
    windows_sys::Win32::Networking::WinSock::AI_ALL,
];

/// Mirrors libuv's `uv__getaddrinfo_translate_error`: the platform's EAI_*
/// codes become libuv's stable numbers. Codes without a translation (e.g.
/// `EAI_SYSTEM`) fall back to `EAI_NONAME`, the previous behavior.
#[cfg(unix)]
#[expect(
    clippy::match_same_arms,
    reason = "explicitly lists EAI_NONAME alongside the fallback arm"
)]
const fn eai_to_uv(code: i32) -> i32 {
    match code {
        libc::EAI_AGAIN => EAI_AGAIN,
        libc::EAI_BADFLAGS => EAI_BADFLAGS,
        libc::EAI_FAIL => EAI_FAIL,
        libc::EAI_FAMILY => EAI_FAMILY,
        libc::EAI_MEMORY => EAI_MEMORY,
        libc::EAI_NONAME => EAI_NONAME,
        libc::EAI_SERVICE => EAI_SERVICE,
        libc::EAI_SOCKTYPE => EAI_SOCKTYPE,
        _ => EAI_NONAME,
    }
}

/// Mirrors libuv's `uv__getaddrinfo_translate_error` in
/// `src/win/getaddrinfo.c`: Winsock error codes become libuv's stable EAI_*
/// numbers. WSANO_DATA keeps the existing ENOTFOUND mapping used by the JS
/// layer, and unknown codes fall back to EAI_NONAME like the unix path.
#[cfg(windows)]
#[expect(
    clippy::match_same_arms,
    reason = "explicitly lists WSAHOST_NOT_FOUND alongside the fallback arm"
)]
const fn wsa_to_uv(code: i32) -> i32 {
    use windows_sys::Win32::Networking::WinSock::{
        WSA_NOT_ENOUGH_MEMORY, WSAEAFNOSUPPORT, WSAEINVAL, WSAESOCKTNOSUPPORT, WSAHOST_NOT_FOUND,
        WSANO_DATA, WSANO_RECOVERY, WSATRY_AGAIN, WSATYPE_NOT_FOUND,
    };

    match code {
        WSATRY_AGAIN => EAI_AGAIN,
        WSAEINVAL => EAI_BADFLAGS,
        WSANO_RECOVERY => EAI_FAIL,
        WSAEAFNOSUPPORT => EAI_FAMILY,
        WSA_NOT_ENOUGH_MEMORY => EAI_MEMORY,
        WSAHOST_NOT_FOUND => EAI_NONAME,
        WSATYPE_NOT_FOUND => EAI_SERVICE,
        WSAESOCKTNOSUPPORT => EAI_SOCKTYPE,
        WSANO_DATA => EAI_NODATA,
        _ => EAI_NONAME,
    }
}

/// Starts Winsock once, matching libuv's `uv__once_init` / `uv__winsock_init`
/// on Windows. Direct `GetAddrInfoW` callers do not touch Rust's `std::net`
/// startup path, so without this every lookup fails with WSANOTINITIALISED.
#[cfg(windows)]
fn init_winsock() {
    use std::sync::Once;

    use windows_sys::Win32::Networking::WinSock::{WSADATA, WSAStartup};

    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // SAFETY: `WSADATA` is a plain C output struct; an all-zero value is a
        // valid buffer WSAStartup fills in. Winsock is reference counted, so
        // calling this before `std::net` also starts Winsock is supported.
        let mut data: WSADATA = unsafe { std::mem::zeroed() };
        // 2.2 is the highest Winsock version and matches libuv's MAKEWORD(2, 2).
        let _ = unsafe { WSAStartup(0x0202, &raw mut data) };
    });
}

/// Calls getaddrinfo directly, the way libuv's `uv_getaddrinfo` does:
/// `std::net::ToSocketAddrs` (and with it `tokio::net::lookup_host`) drops
/// the platform's EAI_* code from its error, and neither exposes the
/// `AI_*` flags `dns.lookup` accepts. Returns the addresses in getaddrinfo
/// order, with the libuv-style errno on failure.
#[cfg(unix)]
fn getaddrinfo_addresses(hostname: &str, family: u8, flags: i32) -> Result<Vec<IpAddr>, i32> {
    use std::ffi::CString;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::ptr;

    // A hostname cannot contain a NUL byte; report it as unresolvable.
    let Ok(name) = CString::new(hostname) else {
        return Err(EAI_NONAME);
    };
    // SAFETY: `libc::addrinfo` is a plain C struct of pointers and integers,
    // so an all-zero value is a valid (empty) hints record that is fully
    // assigned before use.
    let mut hints: libc::addrinfo = unsafe { std::mem::zeroed() };
    hints.ai_socktype = libc::SOCK_STREAM;
    hints.ai_flags = flags;
    if family == 4 {
        hints.ai_family = libc::AF_INET;
    } else if family == 6 {
        hints.ai_family = libc::AF_INET6;
    }
    let mut head: *mut libc::addrinfo = ptr::null_mut();
    // SAFETY: `hints` is fully initialized and outlives the call, and `head`
    // is a valid out-parameter. On success getaddrinfo stores a heap-allocated
    // linked list in `head` that is freed exactly once by `freeaddrinfo`
    // below.
    let status =
        unsafe { libc::getaddrinfo(name.as_ptr(), ptr::null(), &raw const hints, &raw mut head) };
    if status != 0 {
        return Err(eai_to_uv(status));
    }

    let mut addresses = Vec::new();
    let mut entry = head;
    while !entry.is_null() {
        // SAFETY: `entry` walks the list getaddrinfo returned, whose nodes
        // and `ai_addr` sockaddrs stay valid until `freeaddrinfo` below; each
        // sockaddr is read through the type its `ai_family` selects.
        let info = unsafe { &*entry };
        if info.ai_family == libc::AF_INET {
            // SAFETY: covered by the comment on the list walk above.
            let address = unsafe { &*info.ai_addr.cast::<libc::sockaddr_in>() };
            addresses.push(IpAddr::V4(Ipv4Addr::from(
                address.sin_addr.s_addr.to_ne_bytes(),
            )));
        } else if info.ai_family == libc::AF_INET6 {
            // SAFETY: covered by the comment on the list walk above.
            let address = unsafe { &*info.ai_addr.cast::<libc::sockaddr_in6>() };
            addresses.push(IpAddr::V6(Ipv6Addr::from(address.sin6_addr.s6_addr)));
        }
        entry = info.ai_next;
    }
    // SAFETY: `head` is the list getaddrinfo produced; it is released exactly
    // once here and not used afterwards.
    unsafe { libc::freeaddrinfo(head) };
    Ok(addresses)
}

/// Windows counterpart of the unix `getaddrinfo_addresses`. Mirrors libuv's
/// `uv_getaddrinfo` in `src/win/getaddrinfo.c`: use the Unicode
/// `GetAddrInfoW` API after ensuring Winsock is initialized, and translate its
/// WSA error codes to libuv's stable EAI_* numbers.
#[cfg(windows)]
fn getaddrinfo_addresses(hostname: &str, family: u8, flags: i32) -> Result<Vec<IpAddr>, i32> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::ptr;

    use windows_sys::Win32::Networking::WinSock::{
        ADDRINFOW, AF_INET, AF_INET6, FreeAddrInfoW, GetAddrInfoW, SOCK_STREAM, SOCKADDR_IN,
        SOCKADDR_IN6,
    };

    // A hostname cannot contain a NUL byte; report it as unresolvable.
    if hostname.contains('\0') {
        return Err(EAI_NONAME);
    }
    init_winsock();

    let name: Vec<u16> = hostname.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `ADDRINFOW` is a plain C struct of pointers and integers, so an
    // all-zero value is a valid (empty) hints record that is fully assigned
    // before use.
    let mut hints: ADDRINFOW = unsafe { std::mem::zeroed() };
    hints.ai_socktype = SOCK_STREAM;
    hints.ai_flags = flags;
    if family == 4 {
        hints.ai_family = i32::from(AF_INET);
    } else if family == 6 {
        hints.ai_family = i32::from(AF_INET6);
    }
    let mut head: *mut ADDRINFOW = ptr::null_mut();
    // SAFETY: `name` and `hints` are fully initialized and outlive the call,
    // and `head` is a valid out-parameter. On success Winsock stores a
    // heap-allocated linked list in `head` freed exactly once by
    // `FreeAddrInfoW` below.
    let status =
        unsafe { GetAddrInfoW(name.as_ptr(), ptr::null(), &raw const hints, &raw mut head) };
    if status != 0 {
        return Err(wsa_to_uv(status));
    }

    let mut addresses = Vec::new();
    let mut entry = head;
    while !entry.is_null() {
        // SAFETY: `entry` walks the list GetAddrInfoW returned, whose nodes
        // and `ai_addr` sockaddrs stay valid until `FreeAddrInfoW` below; each
        // sockaddr is read through the type its `ai_family` selects.
        let info = unsafe { &*entry };
        if info.ai_family == i32::from(AF_INET) {
            // SAFETY: covered by the comment on the list walk above.
            let address = unsafe { &*info.ai_addr.cast::<SOCKADDR_IN>() };
            // SAFETY: `S_addr` is the network-order address word in memory.
            let bytes = unsafe { address.sin_addr.S_un.S_addr }.to_ne_bytes();
            addresses.push(IpAddr::V4(Ipv4Addr::from(bytes)));
        } else if info.ai_family == i32::from(AF_INET6) {
            // SAFETY: covered by the comment on the list walk above.
            let address = unsafe { &*info.ai_addr.cast::<SOCKADDR_IN6>() };
            // SAFETY: the `Byte` arm is the 16-byte network-order address.
            let bytes = unsafe { address.sin6_addr.u.Byte };
            addresses.push(IpAddr::V6(Ipv6Addr::from(bytes)));
        }
        entry = info.ai_next;
    }
    // SAFETY: `head` is the list GetAddrInfoW produced; it is released exactly
    // once here and not used afterwards.
    unsafe { FreeAddrInfoW(head) };
    Ok(addresses)
}

/// `spawn_blocking` only fails when the task panics; `JoinError` has no JS
/// representation, so surface it as an internal failure.
#[cfg(unix)]
fn task_panic(error: &tokio::task::JoinError) -> JsErrorBox {
    JsErrorBox::coded("ERR_DNS_INTERNAL", error)
}

pub(crate) const OPS: &[OpDecl] = &[
    op_dns_flags(),
    op_dns_lookup(),
    op_dns_resolve(),
    op_dns_reverse(),
];

/// The `AI_FLAGS` values, NUL-separated for the module's one-time read.
#[op2]
#[string]
pub(crate) fn op_dns_flags() -> String {
    format!("{}\0{}\0{}", AI_FLAGS[0], AI_FLAGS[1], AI_FLAGS[2])
}

#[op2(async(lazy))]
#[string]
async fn op_dns_lookup(
    #[string] hostname: String,
    family: u8,
    #[smi] hints: i32,
) -> Result<String, JsErrorBox> {
    // getaddrinfo can block on network I/O for seconds, so it runs off the
    // event loop on both platforms, like libuv does for `uv_getaddrinfo`.
    #[cfg(unix)]
    let addresses: Vec<IpAddr> = {
        tokio::task::spawn_blocking(move || getaddrinfo_addresses(&hostname, family, hints))
            .await
            .map_err(|error| task_panic(&error))?
            .map_err(|errno| JsErrorBox::generic(errno.to_string()))?
    };
    #[cfg(windows)]
    let addresses: Vec<IpAddr> =
        tokio::task::spawn_blocking(move || getaddrinfo_addresses(&hostname, family, hints))
            .await
            .map_err(|error| JsErrorBox::coded("ERR_DNS_INTERNAL", error))?
            .map_err(|errno| JsErrorBox::generic(errno.to_string()))?;

    format_lookup_addresses(&addresses, family)
}

fn format_lookup_addresses(addresses: &[IpAddr], family: u8) -> Result<String, JsErrorBox> {
    let mut out = String::with_capacity(addresses.len() * 20);
    for address in addresses {
        let address_family = match address {
            IpAddr::V4(_) => 4u8,
            IpAddr::V6(_) => 6u8,
        };
        if family != 0 && family != address_family {
            continue;
        }
        if !out.is_empty() {
            out.push('\0');
        }
        let _ = write!(out, "{address_family}\0{address}");
    }
    if out.is_empty() {
        return Err(JsErrorBox::generic(EAI_NONAME.to_string()));
    }
    Ok(out)
}

#[derive(Debug, Default)]
struct ResolverCache {
    entries: HashMap<String, TokioResolver>,
    order: VecDeque<String>,
}

impl ResolverCache {
    fn get(&mut self, key: &str) -> Option<TokioResolver> {
        let resolver = self.entries.get(key)?.clone();
        if !key.is_empty()
            && let Some(pos) = self.order.iter().position(|entry| entry == key)
            && let Some(entry) = self.order.remove(pos)
        {
            self.order.push_back(entry);
        }
        Some(resolver)
    }

    fn insert(&mut self, key: String, resolver: TokioResolver) {
        if self.entries.len() >= MAX_CACHED_RESOLVERS
            && let Some(oldest) = self.order.pop_front()
        {
            self.entries.remove(&oldest);
        }
        if !key.is_empty() {
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, resolver);
    }
}

/// Resolvers are `Clone` over a name-server pool and a cache, so one per server set
/// is shared by every query. Building one reads the system configuration (and
/// `/etc/hosts`), which must not happen per call.
#[derive(Debug, Default)]
pub(crate) struct Resolvers(Mutex<ResolverCache>);

impl Resolvers {
    async fn get(&self, servers: String) -> Result<TokioResolver, JsErrorBox> {
        let cached = self.0.lock().expect("dns resolver cache").get(&servers);
        if let Some(resolver) = cached {
            return Ok(resolver);
        }
        let (servers, resolver) = tokio::task::spawn_blocking(move || {
            let resolver = if servers.is_empty() {
                system_resolver()?
            } else {
                custom_resolver(&servers)?
            };
            Ok::<_, JsErrorBox>((servers, resolver))
        })
        .await
        .map_err(|error| JsErrorBox::coded("ESERVFAIL", error))??;
        let mut cache = self.0.lock().expect("dns resolver cache");
        if let Some(existing) = cache.get(&servers) {
            return Ok(existing);
        }
        cache.insert(servers, resolver.clone());
        Ok(resolver)
    }
}

/// c-ares never reads the hosts file and never caches; keep the same contract so
/// `dns.resolve*` and `dns.lookup` do not disagree about a name.
fn configure<P: RuntimeProvider>(builder: &mut ResolverBuilder<P>) {
    builder.options_mut().cache_size = 0;
    builder.options_mut().use_hosts_file = ResolveHosts::Never;
}

fn system_resolver() -> Result<TokioResolver, JsErrorBox> {
    let mut builder = TokioResolver::builder_tokio().map_err(resolver_error)?;
    configure(&mut builder);
    builder.build().map_err(resolver_error)
}

fn parse_server_address(server: &str) -> std::io::Result<SocketAddr> {
    use std::net::ToSocketAddrs as _;

    if let Ok(address) = server.parse::<SocketAddr>() {
        return Ok(address);
    }
    if let Ok(ip) = server.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, 53));
    }
    (server, 53)
        .to_socket_addrs()
        .ok()
        .and_then(|mut addresses| addresses.next())
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unknown resolver address {server}"),
            )
        })
}

fn custom_config(servers: &str) -> Result<ResolverConfig, JsErrorBox> {
    let mut configs = Vec::new();
    for server in servers.split(',').filter(|value| !value.is_empty()) {
        let address =
            parse_server_address(server).map_err(|error| JsErrorBox::coded("EINVAL", error))?;
        // c-ares retries a truncated answer over TCP; configure both transports.
        let mut name_server = NameServerConfig::udp_and_tcp(address.ip());
        for connection in &mut name_server.connections {
            connection.port = address.port();
        }
        configs.push(name_server);
    }
    Ok(ResolverConfig::from_parts(None, Vec::new(), configs))
}

fn custom_resolver(servers: &str) -> Result<TokioResolver, JsErrorBox> {
    let mut builder =
        Resolver::builder_with_config(custom_config(servers)?, TokioRuntimeProvider::default());
    configure(&mut builder);
    builder.build().map_err(resolver_error)
}

fn resolver_error(error: NetError) -> JsErrorBox {
    JsErrorBox::coded("ESERVFAIL", error)
}

fn request_error(error: NetError) -> JsErrorBox {
    let code = match &error {
        NetError::Dns(DnsError::NoRecordsFound(no_records)) => {
            if no_records.response_code == ResponseCode::NXDomain {
                "ENOTFOUND"
            } else {
                "ENODATA"
            }
        }
        _ => "ESERVFAIL",
    };
    JsErrorBox::coded(code, error)
}

#[derive(Serialize)]
#[serde(crate = "thinpack_ops::serde", untagged)]
enum DnsRecord {
    Text(String),
    Mx { priority: u16, exchange: String },
    Txt(Vec<String>),
}

fn name_text(name: &hickory_resolver::proto::rr::Name) -> String {
    let mut text = name.to_string();
    let trimmed = text.trim_end_matches('.').len();
    text.truncate(trimmed);
    text
}

fn record_value(record: &RData) -> Option<DnsRecord> {
    match record {
        RData::A(address) => Some(DnsRecord::Text(address.0.to_string())),
        RData::AAAA(address) => Some(DnsRecord::Text(address.0.to_string())),
        RData::CNAME(name) => Some(DnsRecord::Text(name_text(&name.0))),
        RData::NS(name) => Some(DnsRecord::Text(name_text(&name.0))),
        RData::PTR(name) => Some(DnsRecord::Text(name_text(&name.0))),
        RData::MX(mx) => Some(DnsRecord::Mx {
            priority: mx.preference,
            exchange: name_text(&mx.exchange),
        }),
        RData::TXT(txt) => Some(DnsRecord::Txt(
            txt.txt_data
                .iter()
                .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
                .collect(),
        )),
        _ => None,
    }
}

fn lookup_records(lookup: &Lookup) -> Vec<DnsRecord> {
    lookup
        .answers()
        .iter()
        .filter_map(|record| record_value(&record.data))
        .collect()
}

#[op2(async(lazy))]
#[serde]
async fn op_dns_resolve(
    state: Rc<RefCell<OpState>>,
    #[string] servers: String,
    #[string] hostname: String,
    #[string] rrtype: String,
) -> Result<Vec<DnsRecord>, JsErrorBox> {
    let record_type = match rrtype.as_str() {
        "A" => RecordType::A,
        "AAAA" => RecordType::AAAA,
        "CNAME" => RecordType::CNAME,
        "MX" => RecordType::MX,
        "TXT" => RecordType::TXT,
        "NS" => RecordType::NS,
        "PTR" => RecordType::PTR,
        _ => {
            return Err(JsErrorBox::coded(
                "ERR_NOT_IMPLEMENTED",
                format!("dns.resolve({rrtype})"),
            ));
        }
    };
    let resolvers = Arc::clone(state.borrow().borrow::<Arc<Resolvers>>());
    let resolver = resolvers.get(servers).await?;
    let lookup = resolver
        .lookup(hostname.as_str(), record_type)
        .await
        .map_err(request_error)?;
    Ok(lookup_records(&lookup))
}

#[op2(async(lazy))]
#[serde]
async fn op_dns_reverse(
    state: Rc<RefCell<OpState>>,
    #[string] servers: String,
    #[string] address: String,
) -> Result<Vec<DnsRecord>, JsErrorBox> {
    let ip: IpAddr = address
        .parse()
        .map_err(|error| JsErrorBox::coded("EINVAL", error))?;
    let resolvers = Arc::clone(state.borrow().borrow::<Arc<Resolvers>>());
    let resolver = resolvers.get(servers).await?;
    let lookup = resolver
        .reverse_lookup(hickory_resolver::proto::rr::Name::from(ip))
        .await
        .map_err(request_error)?;
    Ok(lookup_records(&lookup))
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use hickory_resolver::proto::rr::rdata::{A, AAAA, CNAME, MX, NS, PTR, TXT};
    use hickory_resolver::proto::rr::{Name, RData};
    use thinpack_engine::js_value_to_op_value;
    use thinpack_engine::rquickjs::{Context, Runtime};
    use thinpack_ops::{OpValue, to_serde_js};

    use super::{custom_config, format_lookup_addresses, record_value};

    #[test]
    fn custom_servers_get_udp_and_tcp_on_the_requested_port() {
        let config =
            custom_config("127.0.0.1:5353,::1,[::1]:5354,8.8.8.8").expect("valid server list");
        assert_eq!(config.name_servers.len(), 4);
        for server in &config.name_servers {
            assert_eq!(server.connections.len(), 2);
        }
        assert!(
            server_ports(&config.name_servers[0])
                .iter()
                .all(|port| *port == 5353)
        );
        assert!(
            server_ports(&config.name_servers[1])
                .iter()
                .all(|port| *port == 53)
        );
        assert!(
            server_ports(&config.name_servers[2])
                .iter()
                .all(|port| *port == 5354)
        );
        assert!(
            server_ports(&config.name_servers[3])
                .iter()
                .all(|port| *port == 53)
        );
    }

    fn server_ports(server: &hickory_resolver::config::NameServerConfig) -> Vec<u16> {
        server
            .connections
            .iter()
            .map(|connection| connection.port)
            .collect()
    }

    #[test]
    fn resolve_resolvers_disable_hosts_and_cache() {
        use super::{ResolveHosts, Resolver, TokioRuntimeProvider, configure};

        let mut builder = Resolver::builder_with_config(
            custom_config("127.0.0.1:53").expect("valid server"),
            TokioRuntimeProvider::default(),
        );
        configure(&mut builder);
        let resolver = builder.build().expect("the resolver builds");
        assert_eq!(resolver.options().cache_size, 0);
        assert_eq!(resolver.options().use_hosts_file, ResolveHosts::Never);
    }

    #[test]
    fn serde_record_shapes_match_node_dns() {
        let runtime = Runtime::new().expect("runtime");
        let context = Context::full(&runtime).expect("context");
        context.with(|ctx| {
            let ser = |value: &super::DnsRecord| {
                let js = to_serde_js(&ctx, value).expect("serialize record");
                js_value_to_op_value(js).expect("convert to OpValue")
            };
            let a = record_value(&RData::A(A(Ipv4Addr::LOCALHOST))).expect("A record");
            assert_eq!(ser(&a), OpValue::Text("127.0.0.1".to_owned()));

            let aaaa = record_value(&RData::AAAA(AAAA(Ipv6Addr::LOCALHOST))).expect("AAAA record");
            assert_eq!(ser(&aaaa), OpValue::Text("::1".to_owned()));

            let name = Name::from_ascii("example.com.").expect("valid name");
            for record in [
                RData::CNAME(CNAME(name.clone())),
                RData::NS(NS(name.clone())),
                RData::PTR(PTR(name.clone())),
            ] {
                let value = record_value(&record).expect("name record");
                assert_eq!(ser(&value), OpValue::Text("example.com".to_owned()));
            }

            let mx = record_value(&RData::MX(MX::new(10, name))).expect("MX record");
            assert_eq!(
                ser(&mx),
                OpValue::Object(vec![
                    ("priority".to_owned(), OpValue::Number(10.0)),
                    (
                        "exchange".to_owned(),
                        OpValue::Text("example.com".to_owned())
                    ),
                ])
            );

            let txt = record_value(&RData::TXT(
                TXT::try_new([b"v=spf1".as_slice(), b"-all".as_slice()].into_iter())
                    .expect("valid TXT"),
            ))
            .expect("TXT record");
            assert_eq!(
                ser(&txt),
                OpValue::Array(vec![
                    OpValue::Text("v=spf1".to_owned()),
                    OpValue::Text("-all".to_owned()),
                ])
            );
        });
    }

    #[test]
    fn lookup_hints_forward_v4mapped_flags() {
        let v4mapped = i32::try_from(super::AI_FLAGS[0]).expect("V4MAPPED fits in i32");
        let all = i32::try_from(super::AI_FLAGS[2]).expect("ALL fits in i32");
        let expected = vec![IpAddr::V6(Ipv6Addr::new(
            0, 0, 0, 0, 0, 0xFFFF, 0x7F00, 0x0001,
        ))];

        let mapped = super::getaddrinfo_addresses("127.0.0.1", 6, v4mapped)
            .expect("V4MAPPED lookup for an IPv4 literal");
        assert_eq!(mapped, expected);
        // Darwin treats a zero ai_flags value as AI_DEFAULT, which includes
        // AI_V4MAPPED_CFG and therefore maps IPv4 literals for AF_INET6 even
        // when AI_V4MAPPED was not requested.
        #[cfg(target_os = "macos")]
        assert_eq!(
            super::getaddrinfo_addresses("127.0.0.1", 6, 0)
                .expect("macOS AI_DEFAULT lookup for an IPv4 literal"),
            expected
        );
        #[cfg(not(target_os = "macos"))]
        assert!(super::getaddrinfo_addresses("127.0.0.1", 6, 0).is_err());

        let all = super::getaddrinfo_addresses("127.0.0.1", 6, v4mapped | all)
            .expect("V4MAPPED | ALL lookup for an IPv4 literal");
        assert_eq!(all, expected);
    }

    #[test]
    fn lookup_formatting_filters_family() {
        let addresses = [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ];
        assert_eq!(
            format_lookup_addresses(&addresses, 0).expect("all"),
            "4\x00127.0.0.1\x006\0::1"
        );
        assert_eq!(
            format_lookup_addresses(&addresses, 4).expect("v4"),
            "4\x00127.0.0.1"
        );
        assert_eq!(
            format_lookup_addresses(&addresses, 6).expect("v6"),
            "6\0::1"
        );
    }
}
