//! Per-node address management: hands out /32 addresses from the node's pod CIDR.
//!
//! The network address, the broadcast address and the first host are never handed out; the
//! first host is kept for a future node-side gateway address.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv4Addr;

use ipnet::Ipv4Net;
use plexus_api::{Attachment, PodRef};
use serde::{Deserialize, Serialize};

/// One reserved address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    /// The pod's address.
    pub ip: Ipv4Addr,
    /// The attachment holding it.
    pub attachment: Attachment,
    /// The pod it belongs to.
    pub pod: PodRef,
}

/// No address is left.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("no free address left in {0}")]
pub struct Exhausted(pub Ipv4Net);

/// The addresses of one node's pod CIDR and who holds them.
#[derive(Debug, Clone)]
pub struct Pool {
    cidr: Ipv4Net,
    leases: BTreeMap<Ipv4Addr, Lease>,
    /// The last address handed out; the search continues after it, so a freed address is
    /// not reused straight away.
    cursor: u32,
}

impl Pool {
    /// An empty pool for `cidr`.
    #[must_use]
    pub fn new(cidr: Ipv4Net) -> Self {
        let cidr = cidr.trunc();
        let (_, last) = usable(cidr);
        Self {
            cidr,
            leases: BTreeMap::new(),
            cursor: last,
        }
    }

    /// A pool holding saved leases. Returns the leases it dropped because they are outside
    /// the CIDR, reserved, or duplicate an address or attachment.
    #[must_use]
    pub fn restore(cidr: Ipv4Net, saved: Vec<Lease>) -> (Self, Vec<Lease>) {
        let mut pool = Self::new(cidr);
        let (first, last) = usable(pool.cidr);
        let mut dropped = Vec::new();
        for lease in saved {
            let n = u32::from(lease.ip);
            if n < first
                || n > last
                || pool.leases.contains_key(&lease.ip)
                || pool.lookup(&lease.attachment).is_some()
            {
                dropped.push(lease);
            } else {
                pool.cursor = n;
                pool.leases.insert(lease.ip, lease);
            }
        }
        (pool, dropped)
    }

    /// The pod CIDR this pool allocates from.
    #[must_use]
    pub fn cidr(&self) -> Ipv4Net {
        self.cidr
    }

    /// How many addresses the pool can hand out in total.
    #[must_use]
    pub fn capacity(&self) -> u32 {
        let (first, last) = usable(self.cidr);
        if first > last { 0 } else { last - first + 1 }
    }

    /// How many addresses are held.
    #[must_use]
    pub fn allocated(&self) -> usize {
        self.leases.len()
    }

    /// Reserves an address for `attachment`, or returns the one it already holds.
    ///
    /// # Errors
    ///
    /// Returns [`Exhausted`] when every usable address is taken.
    pub fn allocate(
        &mut self,
        attachment: &Attachment,
        pod: &PodRef,
    ) -> Result<Ipv4Addr, Exhausted> {
        if let Some(ip) = self.lookup(attachment) {
            return Ok(ip);
        }
        let (first, last) = usable(self.cidr);
        if first > last {
            return Err(Exhausted(self.cidr));
        }
        let size = last - first + 1;
        let offset = self.cursor.saturating_sub(first);
        for step in 1..=size {
            let n = first + (offset + step) % size;
            let ip = Ipv4Addr::from(n);
            if !self.leases.contains_key(&ip) {
                self.cursor = n;
                self.leases.insert(
                    ip,
                    Lease {
                        ip,
                        attachment: attachment.clone(),
                        pod: pod.clone(),
                    },
                );
                return Ok(ip);
            }
        }
        Err(Exhausted(self.cidr))
    }

    /// Frees the attachment's address and returns it, or `None` if it held none.
    pub fn release(&mut self, attachment: &Attachment) -> Option<Ipv4Addr> {
        let ip = self.lookup(attachment)?;
        self.leases.remove(&ip);
        Some(ip)
    }

    /// The attachment's address, if it holds one.
    #[must_use]
    pub fn lookup(&self, attachment: &Attachment) -> Option<Ipv4Addr> {
        self.leases
            .values()
            .find(|lease| &lease.attachment == attachment)
            .map(|lease| lease.ip)
    }

    /// Frees every address whose attachment is not in `valid`; returns the freed attachments.
    pub fn retain(&mut self, valid: &BTreeSet<Attachment>) -> Vec<Attachment> {
        let mut released = Vec::new();
        self.leases.retain(|_, lease| {
            let keep = valid.contains(&lease.attachment);
            if !keep {
                released.push(lease.attachment.clone());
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
        Pool::new(cidr.parse().unwrap())
    }

    #[test]
    fn allocates_from_the_cidr_skipping_reserved_addresses() {
        let mut p = pool("10.244.1.0/24");
        let pod = PodRef::default();
        assert_eq!(
            p.allocate(&att("a"), &pod).unwrap(),
            Ipv4Addr::new(10, 244, 1, 2)
        );
        assert_eq!(
            p.allocate(&att("b"), &pod).unwrap(),
            Ipv4Addr::new(10, 244, 1, 3)
        );
    }

    #[test]
    fn allocation_is_idempotent_per_attachment() {
        let mut p = pool("10.244.1.0/24");
        let first = p.allocate(&att("a"), &PodRef::default()).unwrap();
        assert_eq!(p.allocate(&att("a"), &PodRef::default()).unwrap(), first);
        assert_eq!(p.leases().len(), 1);
    }

    #[test]
    fn exhausted_pool_refuses_and_release_frees() {
        // A /29 has 8 addresses: network, .1 (reserved), 5 usable, broadcast.
        let mut p = pool("10.0.0.0/29");
        for i in 0..5 {
            p.allocate(&att(&i.to_string()), &PodRef::default())
                .unwrap();
        }
        assert_eq!(
            p.allocate(&att("x"), &PodRef::default()),
            Err(Exhausted("10.0.0.0/29".parse().unwrap()))
        );
        let freed = p.release(&att("2")).unwrap();
        assert_eq!(p.allocate(&att("x"), &PodRef::default()).unwrap(), freed);
    }

    #[test]
    fn freed_addresses_are_not_reused_immediately() {
        let mut p = pool("10.244.1.0/24");
        let a = p.allocate(&att("a"), &PodRef::default()).unwrap();
        p.release(&att("a"));
        assert_ne!(p.allocate(&att("b"), &PodRef::default()).unwrap(), a);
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

    #[test]
    fn restore_drops_invalid_and_duplicate_leases() {
        let lease = |ip: [u8; 4], id: &str| Lease {
            ip: Ipv4Addr::from(ip),
            attachment: att(id),
            pod: PodRef::default(),
        };
        let (p, dropped) = Pool::restore(
            "10.244.1.0/24".parse().unwrap(),
            vec![
                lease([10, 244, 1, 7], "a"),
                lease([10, 244, 2, 7], "outside"),
                lease([10, 244, 1, 1], "reserved"),
                lease([10, 244, 1, 7], "same-ip"),
                lease([10, 244, 1, 9], "a"),
            ],
        );
        assert_eq!(p.leases(), vec![lease([10, 244, 1, 7], "a")]);
        assert_eq!(dropped.len(), 4);
    }

    #[test]
    fn restored_pool_continues_after_the_last_lease() {
        let saved = vec![Lease {
            ip: Ipv4Addr::new(10, 244, 1, 40),
            attachment: att("a"),
            pod: PodRef::default(),
        }];
        let (mut p, _) = Pool::restore("10.244.1.0/24".parse().unwrap(), saved);
        assert_eq!(
            p.allocate(&att("b"), &PodRef::default()).unwrap(),
            Ipv4Addr::new(10, 244, 1, 41)
        );
    }

    #[test]
    fn retain_frees_attachments_no_longer_in_use() {
        let mut p = pool("10.244.1.0/24");
        p.allocate(&att("a"), &PodRef::default()).unwrap();
        p.allocate(&att("b"), &PodRef::default()).unwrap();
        let released = p.retain(&BTreeSet::from([att("b")]));
        assert_eq!(released, vec![att("a")]);
        assert!(p.lookup(&att("b")).is_some());
    }
}
