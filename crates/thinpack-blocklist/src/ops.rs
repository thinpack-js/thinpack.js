//! Ops backing `net.SocketAddress` and `net.BlockList`.

#![expect(
    clippy::cast_possible_truncation,
    reason = "a BlockList rule count fits in u32"
)]

use std::cmp::Ordering;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::IpNet;
use thinpack_engine::ResourceId;
use thinpack_ops::{OpDecl, OpState, op2};

pub(crate) const OPS: &[OpDecl] = &[
    op_net_blocklist_add_address(),
    op_net_blocklist_add_range(),
    op_net_blocklist_add_subnet(),
    op_net_blocklist_check(),
    op_net_blocklist_clear(),
    op_net_blocklist_close(),
    op_net_blocklist_create(),
    op_net_blocklist_remove_address(),
    op_net_blocklist_remove_range(),
    op_net_blocklist_remove_subnet(),
    op_net_blocklist_rules(),
    op_net_canonical_ip(),
    op_net_compare_ip(),
];

fn parse_ipv6_with_zone(input: &str) -> Option<Ipv6Addr> {
    let addr = match input.split_once('%') {
        Some((addr, zone)) => {
            if zone.is_empty()
                || !zone
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b':'))
            {
                return None;
            }
            addr
        }
        None => input,
    };
    addr.parse::<Ipv6Addr>().ok()
}

fn parse_ip(input: &str, ipv6: bool) -> Option<IpAddr> {
    if ipv6 {
        parse_ipv6_with_zone(input).map(IpAddr::V6)
    } else {
        input.parse::<Ipv4Addr>().ok().map(IpAddr::V4)
    }
}

fn matches_range(addr: IpAddr, start: IpAddr, end: IpAddr) -> bool {
    match (addr, start, end) {
        (IpAddr::V4(ip), IpAddr::V4(s), IpAddr::V4(e)) => ip >= s && ip <= e,
        (IpAddr::V6(ip), IpAddr::V6(s), IpAddr::V6(e)) => ip >= s && ip <= e,
        (IpAddr::V6(ip), IpAddr::V4(s), IpAddr::V4(e)) => ip
            .to_ipv4_mapped()
            .is_some_and(|mapped| mapped >= s && mapped <= e),
        (IpAddr::V4(ip), IpAddr::V6(s), IpAddr::V6(e)) => {
            let mapped = ip.to_ipv6_mapped();
            mapped >= s && mapped <= e
        }
        _ => false,
    }
}

fn matches_subnet(addr: IpAddr, net: IpNet) -> bool {
    match (addr, net) {
        (IpAddr::V4(ip), IpNet::V4(subnet)) => subnet.contains(&ip),
        (IpAddr::V6(ip), IpNet::V6(subnet)) => subnet.contains(&ip),
        (IpAddr::V6(ip), IpNet::V4(subnet)) => ip
            .to_ipv4_mapped()
            .is_some_and(|mapped| subnet.contains(&mapped)),
        (IpAddr::V4(ip), IpNet::V6(subnet)) => subnet.contains(&ip.to_ipv6_mapped()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlockListRule {
    Address(IpAddr),
    Range(IpAddr, IpAddr),
    Subnet(IpNet),
}

impl BlockListRule {
    fn format_text(self) -> String {
        match self {
            Self::Address(IpAddr::V4(ip)) => format!("Address: IPv4 {ip}"),
            Self::Address(IpAddr::V6(ip)) => format!("Address: IPv6 {ip}"),
            Self::Range(IpAddr::V4(start), IpAddr::V4(end)) => {
                format!("Range: IPv4 {start}-{end}")
            }
            Self::Range(IpAddr::V6(start), IpAddr::V6(end)) => {
                format!("Range: IPv6 {start}-{end}")
            }
            Self::Range(start, end) => format!("Range: IPv6 {start}-{end}"),
            Self::Subnet(IpNet::V4(net)) => format!("Subnet: IPv4 {net}"),
            Self::Subnet(IpNet::V6(net)) => format!("Subnet: IPv6 {net}"),
        }
    }

    fn matches(self, addr: IpAddr) -> bool {
        match self {
            Self::Address(target) => matches_range(addr, target, target),
            Self::Range(start, end) => matches_range(addr, start, end),
            Self::Subnet(subnet) => matches_subnet(addr, subnet),
        }
    }
}

const fn canonical_v6(addr: IpAddr) -> Ipv6Addr {
    match addr {
        IpAddr::V4(ip) => ip.to_ipv6_mapped(),
        IpAddr::V6(ip) => ip,
    }
}

#[derive(Debug, Default)]
struct BlockListResource {
    rules: Vec<BlockListRule>,
}

impl BlockListResource {
    fn add_address(&mut self, addr: IpAddr) -> u32 {
        let key = canonical_v6(addr);
        self.rules
            .retain(|rule| !matches!(*rule, BlockListRule::Address(ip) if canonical_v6(ip) == key));
        self.rules.push(BlockListRule::Address(addr));
        self.rules.len() as u32
    }

    fn add_range(&mut self, start: IpAddr, end: IpAddr) -> u32 {
        self.rules.push(BlockListRule::Range(start, end));
        self.rules.len() as u32
    }

    fn add_subnet(&mut self, net: IpNet) -> u32 {
        self.rules.push(BlockListRule::Subnet(net));
        self.rules.len() as u32
    }

    fn remove_address(&mut self, addr: IpAddr) -> u32 {
        let key = canonical_v6(addr);
        self.rules
            .retain(|rule| !matches!(*rule, BlockListRule::Address(ip) if canonical_v6(ip) == key));
        self.rules.len() as u32
    }

    fn remove_range(&mut self, start: IpAddr, end: IpAddr) -> u32 {
        self.rules
            .retain(|rule| *rule != BlockListRule::Range(start, end));
        self.rules.len() as u32
    }

    fn remove_subnet(&mut self, net: IpNet) -> u32 {
        self.rules
            .retain(|rule| *rule != BlockListRule::Subnet(net));
        self.rules.len() as u32
    }

    fn clear(&mut self) {
        self.rules.clear();
    }

    fn matches(&self, addr: IpAddr) -> bool {
        self.rules.iter().any(|rule| rule.matches(addr))
    }

    fn format_rules(&self) -> Vec<String> {
        self.rules
            .iter()
            .rev()
            .map(|rule| rule.format_text())
            .collect()
    }
}

/// Parses and formats an IPv4 or IPv6 address (stripping any zone ID) into its
/// canonical RFC 5952 string representation.
#[op2]
#[string]
pub(crate) fn op_net_canonical_ip(#[string] value: &str, ipv6: bool) -> Option<String> {
    parse_ip(value, ipv6).map(|addr| addr.to_string())
}

/// Compares two canonical IP addresses of the same family (`-1`, `0`, or `1`).
#[op2]
pub(crate) fn op_net_compare_ip(#[string] left: &str, #[string] right: &str, ipv6: bool) -> i32 {
    let (Some(left), Some(right)) = (parse_ip(left, ipv6), parse_ip(right, ipv6)) else {
        return 0;
    };
    match left.cmp(&right) {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

#[op2]
pub(crate) fn op_net_blocklist_create(state: &mut OpState) -> u32 {
    state.insert_resource(BlockListResource::default()).0
}

#[op2]
pub(crate) fn op_net_blocklist_close(state: &mut OpState, #[smi] handle: u32) {
    let _ = state.remove_resource(ResourceId(handle));
}

#[op2]
pub(crate) fn op_net_blocklist_add_address(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] address: &str,
    ipv6: bool,
) -> u32 {
    let Some(addr) = parse_ip(address, ipv6) else {
        return 0;
    };
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map_or(0, |list| list.add_address(addr))
}

#[op2]
pub(crate) fn op_net_blocklist_add_range(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] start: &str,
    #[string] end: &str,
    ipv6: bool,
) -> u32 {
    let (Some(start), Some(end)) = (parse_ip(start, ipv6), parse_ip(end, ipv6)) else {
        return 0;
    };
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map_or(0, |list| list.add_range(start, end))
}

#[op2]
pub(crate) fn op_net_blocklist_add_subnet(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] network: &str,
    #[smi] prefix: u8,
    ipv6: bool,
) -> Option<u32> {
    let addr = parse_ip(network, ipv6)?;
    let net = IpNet::new(addr, prefix).ok()?.trunc();
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map(|list| list.add_subnet(net))
}

#[op2]
pub(crate) fn op_net_blocklist_remove_address(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] address: &str,
    ipv6: bool,
) -> u32 {
    let Some(addr) = parse_ip(address, ipv6) else {
        return 0;
    };
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map_or(0, |list| list.remove_address(addr))
}

#[op2]
pub(crate) fn op_net_blocklist_remove_range(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] start: &str,
    #[string] end: &str,
    ipv6: bool,
) -> u32 {
    let (Some(start), Some(end)) = (parse_ip(start, ipv6), parse_ip(end, ipv6)) else {
        return 0;
    };
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map_or(0, |list| list.remove_range(start, end))
}

#[op2]
pub(crate) fn op_net_blocklist_remove_subnet(
    state: &mut OpState,
    #[smi] handle: u32,
    #[string] network: &str,
    #[smi] prefix: u8,
    ipv6: bool,
) -> Option<u32> {
    let addr = parse_ip(network, ipv6)?;
    let net = IpNet::new(addr, prefix).ok()?.trunc();
    state
        .get_resource_mut::<BlockListResource>(ResourceId(handle))
        .map(|list| list.remove_subnet(net))
}

#[op2]
pub(crate) fn op_net_blocklist_clear(state: &mut OpState, #[smi] handle: u32) {
    if let Some(list) = state.get_resource_mut::<BlockListResource>(ResourceId(handle)) {
        list.clear();
    }
}

#[op2]
#[serde]
pub(crate) fn op_net_blocklist_rules(state: &OpState, #[smi] handle: u32) -> Vec<String> {
    state
        .get_resource::<BlockListResource>(ResourceId(handle))
        .map_or_else(Vec::new, BlockListResource::format_rules)
}

/// Checks whether `address` matches any parsed rule stored in the `BlockList` resource.
#[op2]
pub(crate) fn op_net_blocklist_check(
    state: &OpState,
    #[smi] handle: u32,
    #[string] address: &str,
    ipv6: bool,
) -> bool {
    let Some(addr) = parse_ip(address, ipv6) else {
        return false;
    };
    state
        .get_resource::<BlockListResource>(ResourceId(handle))
        .is_some_and(|list| list.matches(addr))
}

#[cfg(test)]
mod tests {
    use ipnet::IpNet;

    use super::{BlockListResource, parse_ip};

    #[test]
    fn blocklist_helpers_match_node() {
        assert_eq!(
            parse_ip("0:0:0:0:0:ffff:c000:0280", true)
                .map(|ip| ip.to_string())
                .as_deref(),
            Some("::ffff:192.0.2.128")
        );
        assert_eq!(
            parse_ip("fe80::1%eth0", true)
                .map(|ip| ip.to_string())
                .as_deref(),
            Some("fe80::1")
        );
        assert_eq!(
            "10.1.2.3/8".parse::<IpNet>().unwrap().trunc().to_string(),
            "10.0.0.0/8"
        );

        let mut list = BlockListResource::default();
        assert_eq!(list.add_subnet("10.0.0.0/8".parse().unwrap()), 1);
        assert!(list.matches(parse_ip("::ffff:10.1.2.3", true).unwrap()));
        assert_eq!(list.remove_subnet("10.0.0.0/8".parse().unwrap()), 0);

        assert_eq!(list.add_subnet("fc00::/7".parse().unwrap()), 1);
        assert!(!list.matches(parse_ip("10.1.2.3", false).unwrap()));
        list.clear();

        assert_eq!(
            list.add_address(parse_ip("::ffff:1.2.3.4", true).unwrap()),
            1
        );
        assert!(list.matches(parse_ip("1.2.3.4", false).unwrap()));
        // IPv4-mapped deduplication preserves the newest rule's family label.
        assert_eq!(list.add_address(parse_ip("1.2.3.4", false).unwrap()), 1);
        assert_eq!(list.format_rules(), ["Address: IPv4 1.2.3.4"]);
        assert_eq!(
            list.remove_address(parse_ip("::ffff:1.2.3.4", true).unwrap()),
            0
        );

        assert_eq!(
            list.add_range(
                parse_ip("1.2.3.0", false).unwrap(),
                parse_ip("1.2.3.9", false).unwrap(),
            ),
            1
        );
        assert!(list.matches(parse_ip("::ffff:1.2.3.4", true).unwrap()));
        list.clear();

        assert_eq!(
            list.add_range(
                parse_ip("::ffff:1.2.3.0", true).unwrap(),
                parse_ip("::ffff:1.2.3.9", true).unwrap(),
            ),
            1
        );
        assert!(list.matches(parse_ip("1.2.3.4", false).unwrap()));
    }
}
