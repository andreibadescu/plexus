//! Per-node address management: hands out /32 addresses from the node's pod CIDR and, in a
//! dual-stack cluster, /128 addresses from its IPv6 pod CIDR, both to one lease.
//!
//! The network address, the broadcast address and the first host are never handed out; the
//! first host is the overlay and WireGuard devices' address. Of the IPv6 range, the network
//! address and the first host are never handed out, nor the subnet anycast addresses of any
//! /64 in it (the subnet-router anycast address and RFC 2526's reserved ones).

use std::collections::{BTreeMap, BTreeSet};
use std::net::{Ipv4Addr, Ipv6Addr};

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use plexus_api::{Attachment, PodRef};

pub use plexus_api::Lease;

/// No address is left.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no free address left in {0}")]
pub struct Exhausted(pub IpNet);

/// A saved lease [`Pool::restore`] did not take as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dropped {
    /// The lease as saved.
    pub lease: Lease,
    /// Whether only its IPv6 address was dropped and the rest kept.
    pub only_ip6: bool,
}

/// The addresses of one node's pod CIDRs and who holds them.
#[derive(Debug, Clone)]
pub struct Pool {
    cidr: Ipv4Net,
    cidr6: Option<Ipv6Net>,
    leases: BTreeMap<Ipv4Addr, Lease>,
    /// The IPv6 addresses the leases hold.
    held6: BTreeSet<Ipv6Addr>,
    /// The last address handed out; the search continues after it, so a freed address is
    /// not reused straight away.
    cursor: u32,
    /// The same for IPv6.
    cursor6: u128,
}

impl Pool {
    /// An empty pool for `cidr` and, in a dual-stack cluster, `cidr6`.
    #[must_use]
    pub fn new(cidr: Ipv4Net, cidr6: Option<Ipv6Net>) -> Self {
        let cidr = cidr.trunc();
        let cidr6 = cidr6.map(|c| c.trunc());
        let (_, last) = usable(cidr);
        Self {
            cidr,
            cidr6,
            leases: BTreeMap::new(),
            held6: BTreeSet::new(),
            cursor: last,
            cursor6: cidr6.map_or(0, |c| usable6(c).1),
        }
    }

    /// A pool holding saved leases. Returns the leases it dropped because they are outside
    /// the CIDR, reserved, or duplicate an address or attachment; of a lease whose IPv4
    /// address is valid and IPv6 address is not, it drops only the IPv6 address, so the IPv4
    /// address a running pod uses is never handed out again.
    #[must_use]
    pub fn restore(
        cidr: Ipv4Net,
        cidr6: Option<Ipv6Net>,
        saved: Vec<Lease>,
    ) -> (Self, Vec<Dropped>) {
        let mut pool = Self::new(cidr, cidr6);
        let (first, last) = usable(pool.cidr);
        let mut dropped = Vec::new();
        for mut lease in saved {
            let n = u32::from(lease.ip);
            if n < first
                || n > last
                || pool.leases.contains_key(&lease.ip)
                || pool.lookup(&lease.attachment).is_some()
            {
                dropped.push(Dropped {
                    lease,
                    only_ip6: false,
                });
                continue;
            }
            if let Some(ip6) = lease.ip6 {
                let valid = pool.cidr6.is_some_and(|c| {
                    let (first, last) = usable6(c);
                    (first..=last).contains(&u128::from(ip6))
                }) && !anycast6(ip6)
                    && !pool.held6.contains(&ip6);
                if valid {
                    pool.cursor6 = u128::from(ip6);
                    pool.held6.insert(ip6);
                } else {
                    dropped.push(Dropped {
                        lease: lease.clone(),
                        only_ip6: true,
                    });
                    lease.ip6 = None;
                }
            }
            pool.cursor = n;
            pool.leases.insert(lease.ip, lease);
        }
        (pool, dropped)
    }

    /// The pod CIDR this pool allocates from.
    #[must_use]
    pub fn cidr(&self) -> Ipv4Net {
        self.cidr
    }

    /// The IPv6 pod CIDR this pool allocates from, in a dual-stack cluster.
    #[must_use]
    pub fn cidr6(&self) -> Option<Ipv6Net> {
        self.cidr6
    }

    /// How many IPv4 addresses the pool can hand out in total; every pod takes one.
    #[must_use]
    pub fn capacity(&self) -> u32 {
        let (first, last) = usable(self.cidr);
        if first > last { 0 } else { last - first + 1 }
    }

    /// How many leases are held.
    #[must_use]
    pub fn allocated(&self) -> usize {
        self.leases.len()
    }

    /// Reserves an address of each family for `attachment`, or returns the lease it already
    /// holds. An attachment leased before the node had an IPv6 pod CIDR keeps its IPv4
    /// address alone.
    ///
    /// # Errors
    ///
    /// Returns [`Exhausted`] when every usable address of a family is taken; then nothing is
    /// reserved.
    pub fn allocate(&mut self, attachment: &Attachment, pod: &PodRef) -> Result<Lease, Exhausted> {
        if let Some(lease) = self.lookup(attachment) {
            return Ok(lease.clone());
        }
        let (ip, cursor) = self.free4().ok_or(Exhausted(IpNet::V4(self.cidr)))?;
        let ip6 = match self.cidr6 {
            None => None,
            Some(cidr6) => Some(self.free6(cidr6).ok_or(Exhausted(IpNet::V6(cidr6)))?),
        };
        self.cursor = cursor;
        if let Some(ip6) = ip6 {
            self.cursor6 = u128::from(ip6);
            self.held6.insert(ip6);
        }
        let lease = Lease {
            ip,
            ip6,
            attachment: attachment.clone(),
            pod: pod.clone(),
        };
        self.leases.insert(ip, lease.clone());
        Ok(lease)
    }

    /// The next free IPv4 address after the cursor, as an address and an integer.
    fn free4(&self) -> Option<(Ipv4Addr, u32)> {
        let (first, last) = usable(self.cidr);
        if first > last {
            return None;
        }
        let size = last - first + 1;
        let offset = self.cursor.saturating_sub(first);
        (1..=size)
            .map(|step| first + (offset + step) % size)
            .map(|n| (Ipv4Addr::from(n), n))
            .find(|(ip, _)| !self.leases.contains_key(ip))
    }

    /// The next free IPv6 address of `cidr6` after the cursor that is not a subnet anycast
    /// address. A range has at most as many held addresses as the IPv4 range has, far fewer
    /// than a /64, so the search crosses at most one /64 boundary and meets at most the
    /// anycast addresses of two /64s on its way: it ends within that many steps more.
    fn free6(&self, cidr6: Ipv6Net) -> Option<Ipv6Addr> {
        let (first, last) = usable6(cidr6);
        if first > last {
            return None;
        }
        let size = last - first + 1;
        let offset = self.cursor6.saturating_sub(first);
        let steps = size.min(self.held6.len() as u128 + 1 + 2 * ANYCAST_PER_64);
        (1..=steps)
            .map(|step| Ipv6Addr::from(first + (offset + step) % size))
            .find(|ip| !anycast6(*ip) && !self.held6.contains(ip))
    }

    /// Frees the attachment's addresses and returns its lease, or `None` if it held none.
    pub fn release(&mut self, attachment: &Attachment) -> Option<Lease> {
        let ip = self.lookup(attachment)?.ip;
        let lease = self.leases.remove(&ip)?;
        if let Some(ip6) = lease.ip6 {
            self.held6.remove(&ip6);
        }
        Some(lease)
    }

    /// The attachment's lease, if it holds one.
    #[must_use]
    pub fn lookup(&self, attachment: &Attachment) -> Option<&Lease> {
        self.leases
            .values()
            .find(|lease| &lease.attachment == attachment)
    }

    /// Frees every lease whose attachment is not in `valid`; returns the freed attachments.
    pub fn retain(&mut self, valid: &BTreeSet<Attachment>) -> Vec<Attachment> {
        let mut released = Vec::new();
        let held6 = &mut self.held6;
        self.leases.retain(|_, lease| {
            let keep = valid.contains(&lease.attachment);
            if !keep {
                released.push(lease.attachment.clone());
                if let Some(ip6) = lease.ip6 {
                    held6.remove(&ip6);
                }
            }
            keep
        });
        released
    }

    /// All leases, in address order.
    #[must_use]
    pub fn leases(&self) -> Vec<Lease> {
        self.leases.values().cloned().collect()
    }
}

/// The first and last address that may be handed out, as integers. `first > last` when the
/// CIDR is too small to hold any pod.
fn usable(cidr: Ipv4Net) -> (u32, u32) {
    let network = u32::from(cidr.network());
    let broadcast = u32::from(cidr.broadcast());
    (network.saturating_add(2), broadcast.saturating_sub(1))
}

/// The same for an IPv6 range, which has no broadcast address: from the second host to the
/// last address.
fn usable6(cidr: Ipv6Net) -> (u128, u128) {
    let network = u128::from(cidr.network());
    let last = u128::from(cidr.broadcast());
    (network.saturating_add(2), last)
}

/// How many subnet anycast addresses [`anycast6`] finds in each /64.
const ANYCAST_PER_64: u128 = 1 + 128 + 128;

/// Whether an IPv6 address is a subnet anycast address of its /64: the subnet-router anycast
/// address (interface identifier 0, RFC 4291), or one of RFC 2526's reserved subnet anycast
/// addresses, `fdff:ffff:ffff:ff80` to `fdff:ffff:ffff:ffff` for interface identifiers in
/// modified EUI-64 format and the 128 highest identifiers otherwise.
fn anycast6(ip: Ipv6Addr) -> bool {
    // The interface identifier: the last 64 bits, which the cast keeps.
    #[allow(clippy::cast_possible_truncation)]
    let iid = u128::from(ip) as u64;
    iid == 0
        || iid >= 0xffff_ffff_ffff_ff80
        || (0xfdff_ffff_ffff_ff80..=0xfdff_ffff_ffff_ffff).contains(&iid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn att(id: &str) -> Attachment {
        Attachment {
            container_id: id.into(),
            ifname: "eth0".into(),
        }
    }

    fn pool(cidr: &str) -> Pool {
        Pool::new(cidr.parse().unwrap(), None)
    }

    fn dual(cidr: &str, cidr6: &str) -> Pool {
        Pool::new(cidr.parse().unwrap(), Some(cidr6.parse().unwrap()))
    }

    fn ip(pool: &mut Pool, id: &str) -> Ipv4Addr {
        pool.allocate(&att(id), &PodRef::default()).unwrap().ip
    }

    #[test]
    fn allocates_from_the_cidr_skipping_reserved_addresses() {
        let mut p = pool("10.244.1.0/24");
        assert_eq!(ip(&mut p, "a"), Ipv4Addr::new(10, 244, 1, 2));
        assert_eq!(ip(&mut p, "b"), Ipv4Addr::new(10, 244, 1, 3));
        assert_eq!(p.lookup(&att("a")).unwrap().ip6, None);
    }

    #[test]
    fn allocation_is_idempotent_per_attachment() {
        let mut p = pool("10.244.1.0/24");
        let first = ip(&mut p, "a");
        assert_eq!(ip(&mut p, "a"), first);
        assert_eq!(p.leases().len(), 1);
    }

    #[test]
    fn exhausted_pool_refuses_and_release_frees() {
        // A /29 has 8 addresses: network, .1 (reserved), 5 usable, broadcast.
        let mut p = pool("10.0.0.0/29");
        for i in 0..5 {
            ip(&mut p, &i.to_string());
        }
        assert_eq!(
            p.allocate(&att("x"), &PodRef::default()),
            Err(Exhausted("10.0.0.0/29".parse().unwrap()))
        );
        let freed = p.release(&att("2")).unwrap().ip;
        assert_eq!(ip(&mut p, "x"), freed);
    }

    #[test]
    fn freed_addresses_are_not_reused_immediately() {
        let mut p = pool("10.244.1.0/24");
        let a = ip(&mut p, "a");
        p.release(&att("a"));
        assert_ne!(ip(&mut p, "b"), a);
    }

    #[test]
    fn capacity_excludes_reserved_addresses() {
        assert_eq!(pool("10.244.1.0/24").capacity(), 253);
        assert_eq!(pool("10.0.0.0/31").capacity(), 0);
    }

    #[test]
    fn release_of_unknown_attachment_is_none() {
        assert_eq!(pool("10.244.1.0/24").release(&att("nope")), None);
    }

    fn lease(ip: [u8; 4], ip6: Option<&str>, id: &str) -> Lease {
        Lease {
            ip: Ipv4Addr::from(ip),
            ip6: ip6.map(|a| a.parse().unwrap()),
            attachment: att(id),
            pod: PodRef::default(),
        }
    }

    #[test]
    fn restore_drops_invalid_and_duplicate_leases() {
        let (p, dropped) = Pool::restore(
            "10.244.1.0/24".parse().unwrap(),
            None,
            vec![
                lease([10, 244, 1, 7], None, "a"),
                lease([10, 244, 2, 7], None, "outside"),
                lease([10, 244, 1, 1], None, "reserved"),
                lease([10, 244, 1, 7], None, "same-ip"),
                lease([10, 244, 1, 9], None, "a"),
            ],
        );
        assert_eq!(p.leases(), vec![lease([10, 244, 1, 7], None, "a")]);
        assert_eq!(dropped.len(), 4);
        assert!(dropped.iter().all(|d| !d.only_ip6));
    }

    #[test]
    fn restored_pool_continues_after_the_last_lease() {
        let saved = vec![lease([10, 244, 1, 40], None, "a")];
        let (mut p, _) = Pool::restore("10.244.1.0/24".parse().unwrap(), None, saved);
        assert_eq!(ip(&mut p, "b"), Ipv4Addr::new(10, 244, 1, 41));
    }

    #[test]
    fn retain_frees_attachments_no_longer_in_use() {
        let mut p = pool("10.244.1.0/24");
        ip(&mut p, "a");
        ip(&mut p, "b");
        let released = p.retain(&BTreeSet::from([att("b")]));
        assert_eq!(released, vec![att("a")]);
        assert!(p.lookup(&att("b")).is_some());
    }

    #[test]
    fn both_families_are_allocated_together() {
        let mut p = dual("10.244.1.0/24", "fd00:10:244:1::/64");
        assert_eq!(p.cidr6(), Some("fd00:10:244:1::/64".parse().unwrap()));
        let a = p.allocate(&att("a"), &PodRef::default()).unwrap();
        let b = p.allocate(&att("b"), &PodRef::default()).unwrap();
        // The network address and the first host (the devices' address) are never handed out.
        assert_eq!(
            (a.ip, a.ip6),
            (
                Ipv4Addr::new(10, 244, 1, 2),
                Some("fd00:10:244:1::2".parse().unwrap())
            )
        );
        assert_eq!(
            (b.ip, b.ip6),
            (
                Ipv4Addr::new(10, 244, 1, 3),
                Some("fd00:10:244:1::3".parse().unwrap())
            )
        );
        assert_eq!(p.allocate(&att("a"), &PodRef::default()).unwrap(), a);
        assert_eq!(p.allocated(), 2);
        // A freed address is not reused straight away, and released leases free both.
        assert_eq!(p.release(&att("a")).unwrap(), a);
        let c = p.allocate(&att("c"), &PodRef::default()).unwrap();
        assert_eq!(c.ip6, Some("fd00:10:244:1::4".parse().unwrap()));
        p.retain(&BTreeSet::from([att("c")]));
        assert_eq!(p.leases(), vec![c]);
    }

    #[test]
    fn an_exhausted_ipv6_range_refuses_and_keeps_no_ipv4_address() {
        // A /126 holds 4 addresses: the network address, the first host (reserved), 2 usable.
        let mut p = dual("10.244.1.0/24", "fd00::/126");
        let a = p.allocate(&att("a"), &PodRef::default()).unwrap();
        let b = p.allocate(&att("b"), &PodRef::default()).unwrap();
        assert_eq!(a.ip6, Some("fd00::2".parse().unwrap()));
        assert_eq!(b.ip6, Some("fd00::3".parse().unwrap()));
        assert_eq!(
            p.allocate(&att("x"), &PodRef::default()),
            Err(Exhausted("fd00::/126".parse().unwrap()))
        );
        assert!(p.lookup(&att("x")).is_none());
        assert_eq!(p.allocated(), 2);
        // The next IPv4 address is still free: it was not taken by the refused attachment.
        p.release(&att("a"));
        let x = p.allocate(&att("x"), &PodRef::default()).unwrap();
        assert_eq!(
            (x.ip, x.ip6),
            (
                Ipv4Addr::new(10, 244, 1, 4),
                Some("fd00::2".parse().unwrap())
            )
        );
        assert_eq!(
            dual("10.244.1.0/24", "fd00::/127").allocate(&att("y"), &PodRef::default()),
            Err(Exhausted("fd00::/127".parse().unwrap()))
        );
    }

    #[test]
    fn restore_checks_ipv6_addresses_and_keeps_their_ipv4_addresses() {
        let (mut p, dropped) = Pool::restore(
            "10.244.1.0/24".parse().unwrap(),
            Some("fd00:10:244:1::/64".parse().unwrap()),
            vec![
                lease([10, 244, 1, 7], Some("fd00:10:244:1::7"), "a"),
                lease([10, 244, 1, 8], Some("fd00:10:244:2::8"), "outside"),
                lease([10, 244, 1, 9], Some("fd00:10:244:1::1"), "reserved"),
                lease([10, 244, 1, 10], Some("fd00:10:244:1::7"), "same-ip"),
                lease([10, 244, 1, 11], None, "single"),
                lease([10, 244, 2, 12], Some("fd00:10:244:1::12"), "outside4"),
            ],
        );
        let only: Vec<(&str, bool)> = dropped
            .iter()
            .map(|d| (d.lease.attachment.container_id.as_str(), d.only_ip6))
            .collect();
        assert_eq!(
            only,
            [
                ("outside", true),
                ("reserved", true),
                ("same-ip", true),
                ("outside4", false)
            ]
        );
        let held: Vec<(Ipv4Addr, Option<Ipv6Addr>)> =
            p.leases().iter().map(|l| (l.ip, l.ip6)).collect();
        assert_eq!(
            held,
            [
                (
                    Ipv4Addr::new(10, 244, 1, 7),
                    Some("fd00:10:244:1::7".parse().unwrap())
                ),
                (Ipv4Addr::new(10, 244, 1, 8), None),
                (Ipv4Addr::new(10, 244, 1, 9), None),
                (Ipv4Addr::new(10, 244, 1, 10), None),
                (Ipv4Addr::new(10, 244, 1, 11), None),
            ]
        );
        // The search continues after the last IPv6 address restored.
        let next = p.allocate(&att("b"), &PodRef::default()).unwrap();
        assert_eq!(next.ip6, Some("fd00:10:244:1::8".parse().unwrap()));
        // A pool without an IPv6 range drops every IPv6 address.
        let (single, dropped) = Pool::restore(
            "10.244.1.0/24".parse().unwrap(),
            None,
            vec![lease([10, 244, 1, 7], Some("fd00:10:244:1::7"), "a")],
        );
        assert_eq!(single.leases()[0].ip6, None);
        assert!(dropped[0].only_ip6);
    }

    #[test]
    fn subnet_anycast_addresses_are_never_handed_out() {
        let handed = |p: &mut Pool, n: usize| -> Vec<String> {
            (0..n)
                .map(|i| {
                    p.allocate(&att(&format!("p{i}")), &PodRef::default())
                        .map_or_else(|e| e.to_string(), |l| l.ip6.unwrap().to_string())
                })
                .collect()
        };
        // The top 256 addresses of a /64: 128 ordinary ones, then RFC 2526's 128.
        let mut top = dual("10.244.0.0/16", "fd00:10:244:1:ffff:ffff:ffff:ff00/120");
        let got = handed(&mut top, 127);
        assert_eq!(got[0], "fd00:10:244:1:ffff:ffff:ffff:ff02");
        assert_eq!(got[125], "fd00:10:244:1:ffff:ffff:ffff:ff7f");
        assert_eq!(
            got[126], "no free address left in fd00:10:244:1:ffff:ffff:ffff:ff00/120",
            "only the reserved addresses are left"
        );
        // A range ending with the modified EUI-64 block.
        let mut eui = dual("10.244.0.0/16", "fd00:10:244:1:fdff:ffff:ffff:ff00/120");
        let got = handed(&mut eui, 200);
        assert!(
            got.iter().all(|a| {
                a.parse::<Ipv6Addr>().map_or(true, |ip| {
                    let iid = u128::from(ip) & u128::from(u64::MAX);
                    !(0xfdff_ffff_ffff_ff80..=0xfdff_ffff_ffff_ffff).contains(&iid)
                })
            }),
            "{got:?}"
        );
        assert_eq!(got[125], "fd00:10:244:1:fdff:ffff:ffff:ff7f");
        assert!(got[126].starts_with("no free address left"), "{}", got[126]);
        // Inside a larger range, the anycast addresses of every /64 are skipped, and the
        // search crosses into the next /64 past its subnet-router anycast address.
        let mut wide = dual("10.244.0.0/16", "fd00:10:244::/63");
        wide.cursor6 = u128::from(
            "fd00:10:244:0:ffff:ffff:ffff:ff7e"
                .parse::<Ipv6Addr>()
                .unwrap(),
        );
        assert_eq!(
            handed(&mut wide, 2),
            ["fd00:10:244:0:ffff:ffff:ffff:ff7f", "fd00:10:244:1::1"]
        );
        // Saved reserved addresses are dropped, their IPv4 addresses kept.
        let (p, dropped) = Pool::restore(
            "10.244.1.0/24".parse().unwrap(),
            Some("fd00:10:244:1::/64".parse().unwrap()),
            vec![
                lease(
                    [10, 244, 1, 7],
                    Some("fd00:10:244:1:fdff:ffff:ffff:ff90"),
                    "eui",
                ),
                lease(
                    [10, 244, 1, 8],
                    Some("fd00:10:244:1:ffff:ffff:ffff:ffff"),
                    "top",
                ),
                lease(
                    [10, 244, 1, 9],
                    Some("fd00:10:244:1:ffff:ffff:ffff:ff7f"),
                    "below",
                ),
            ],
        );
        assert_eq!(dropped.len(), 2);
        assert!(dropped.iter().all(|d| d.only_ip6));
        let held: Vec<Option<Ipv6Addr>> = p.leases().iter().map(|l| l.ip6).collect();
        assert_eq!(
            held,
            [
                None,
                None,
                Some("fd00:10:244:1:ffff:ffff:ffff:ff7f".parse().unwrap())
            ]
        );
    }
}
