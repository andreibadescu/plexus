//! The Geneve overlay: pod traffic to other nodes travels in UDP between the nodes' addresses,
//! for networks that do not carry pod addresses.
//!
//! One device in collect-metadata mode carries IPv4 and IPv6 directly (no inner Ethernet header, so no
//! MACs and no neighbour entries). Each route to another node's pod CIDR names that node's
//! address as tunnel destination (`routes.rs`), and the kernel hands it to the device with
//! every packet; the outer header is always IPv4, between the nodes' IPv4 addresses. The
//! device holds the first host of the node's pod CIDR, and of its IPv6 pod CIDR in a
//! dual-stack cluster, so replies to the node's own traffic come back through the overlay.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use anyhow::{Context, bail};
use futures::TryStreamExt;
use ipnet::{Ipv4Net, Ipv6Net};
use rtnetlink::packet_route::address::{AddressAttribute, AddressFlags};
use rtnetlink::packet_route::link::{
    InfoData, InfoGeneve, InfoKind, LinkAttribute, LinkFlags, LinkInfo, LinkMessage,
};
use rtnetlink::{Handle, LinkGeneve, LinkMessageBuilder, LinkUnspec};
use tracing::info;

/// The overlay device. Pod interfaces start with `plx`, so this name never looks like one.
pub const DEVICE: &str = "plexus-geneve";

/// The Geneve network identifier every route sends with. A device in collect-metadata mode
/// accepts every identifier.
pub const VNI: u64 = 1;

/// What the overlay adds to each packet: outer IPv4 (20), UDP (8) and Geneve (8) headers.
pub const OVERHEAD: u32 = 36;

/// The TTL of the outer packets. Collect-metadata devices take it from the route as given,
/// and 0 would be sent as 0.
pub const TTL: u8 = 64;

/// What the routes into the overlay need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tunnel {
    /// The device's interface index.
    pub index: u32,
    /// The node's `InternalIP`: the outer source.
    pub local: Ipv4Addr,
    /// The device's address: the source of the node's own packets into the overlay.
    pub address: Ipv4Addr,
    /// The device's IPv6 address, in a dual-stack cluster.
    pub address6: Option<Ipv6Addr>,
}

/// The node-side address: the first host of the pod CIDR, which IPAM never hands out.
#[must_use]
pub fn address(pod_cidr: Ipv4Net) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(pod_cidr.network()).saturating_add(1))
}

/// The node-side IPv6 address: the first host of the IPv6 pod CIDR, which IPAM never hands out.
#[must_use]
pub fn address6(pod_cidr6: Ipv6Net) -> Ipv6Addr {
    Ipv6Addr::from(u128::from(pod_cidr6.network()).saturating_add(1))
}

/// The pod MTU that leaves room for the overlay on an interface with `underlay` MTU.
#[must_use]
pub const fn inner_mtu(underlay: u32) -> u32 {
    underlay.saturating_sub(OVERHEAD)
}

/// The smallest MTU IPv6 works with; Linux turns IPv6 off on a device below it.
pub const IPV6_MIN_MTU: u32 = 1280;

/// Refuses, in a dual-stack cluster (`ipv6`), an overlay or WireGuard `device` whose MTU,
/// `underlay` less the encapsulation, is below [`IPV6_MIN_MTU`]: the device would carry IPv4
/// alone between the nodes.
///
/// # Errors
///
/// Names both MTUs and the underlay MTU that would do.
pub fn check_ipv6_mtu(ipv6: bool, device: &str, mtu: u32, underlay: u32) -> anyhow::Result<()> {
    if ipv6 && mtu < IPV6_MIN_MTU {
        bail!(
            "{device} would get MTU {mtu}, the node interface's {underlay} less the encapsulation, below the {IPV6_MIN_MTU} IPv6 needs in a dual-stack cluster; the node interface needs an MTU of at least {}",
            underlay + (IPV6_MIN_MTU - mtu)
        );
    }
    Ok(())
}

/// What changed since the overlay was set up from the node's address `local` and the MTU
/// `underlay` of the interface holding it, given the address and MTU found now (`None`:
/// not known now). The agent then exits, and the next one sets the overlay up again.
#[must_use]
pub fn drift(
    local: Ipv4Addr,
    underlay: u32,
    ip: Option<Ipv4Addr>,
    mtu: Option<u32>,
) -> Option<String> {
    if let Some(ip) = ip.filter(|ip| *ip != local) {
        return Some(format!(
            "the node's InternalIP changed from {local} to {ip}"
        ));
    }
    mtu.filter(|m| *m != underlay).map(|m| {
        format!(
            "the MTU of the interface holding the node's address changed from {underlay} to {m}"
        )
    })
}

/// Whether `link` is the overlay device as the agent creates it for `port`.
#[must_use]
pub fn is_overlay(link: &LinkMessage, port: u16) -> bool {
    let mut geneve = false;
    let (mut external, mut ip_inside, mut port_matches) = (false, false, false);
    for attribute in &link.attributes {
        let LinkAttribute::LinkInfo(infos) = attribute else {
            continue;
        };
        for info in infos {
            match info {
                LinkInfo::Kind(InfoKind::Geneve) => geneve = true,
                LinkInfo::Data(InfoData::Geneve(data)) => {
                    for item in data {
                        match item {
                            InfoGeneve::CollectMetadata => external = true,
                            InfoGeneve::InnerProtoInherit => ip_inside = true,
                            InfoGeneve::Port(p) => port_matches = *p == port,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    geneve && external && ip_inside && port_matches
}

fn name(link: &LinkMessage) -> Option<&str> {
    link.attributes.iter().find_map(|a| match a {
        LinkAttribute::IfName(name) => Some(name.as_str()),
        _ => None,
    })
}

fn mtu(link: &LinkMessage) -> Option<u32> {
    link.attributes.iter().find_map(|a| match a {
        LinkAttribute::Mtu(mtu) => Some(*mtu),
        _ => None,
    })
}

async fn links(handle: &Handle) -> anyhow::Result<Vec<LinkMessage>> {
    handle
        .link()
        .get()
        .execute()
        .try_collect()
        .await
        .context("listing interfaces")
}

/// The interface called `device`, if there is one.
pub(crate) async fn find(handle: &Handle, device: &str) -> anyhow::Result<Option<LinkMessage>> {
    Ok(links(handle)
        .await?
        .into_iter()
        .find(|link| name(link) == Some(device)))
}

/// The MTU of the interface that holds `ip`, the node's `InternalIP`.
///
/// # Errors
///
/// Fails when no interface holds `ip` or netlink fails.
pub async fn underlay_mtu(handle: &Handle, ip: Ipv4Addr) -> anyhow::Result<u32> {
    let mut addresses = handle.address().get().execute();
    let mut index = None;
    while let Some(message) = addresses.try_next().await.context("listing addresses")? {
        let holds = message.attributes.iter().any(|a| {
            matches!(a, AddressAttribute::Address(IpAddr::V4(a))
                | AddressAttribute::Local(IpAddr::V4(a)) if *a == ip)
        });
        if holds {
            index = Some(message.header.index);
            break;
        }
    }
    let Some(index) = index else {
        bail!("no interface holds the node's address {ip}");
    };
    links(handle)
        .await?
        .iter()
        .find(|link| link.header.index == index)
        .and_then(mtu)
        .with_context(|| format!("the interface holding {ip} reports no MTU"))
}

/// Makes the overlay device exist for `port`, up, with MTU `mtu` and `address` (and
/// `address6`) as its only addresses, and returns its index. A device of that name that differs is replaced.
///
/// # Errors
///
/// Returns the first netlink failure, naming what was being done.
pub async fn ensure(
    handle: &Handle,
    port: u16,
    mtu: u32,
    address: Ipv4Addr,
    address6: Option<Ipv6Addr>,
) -> anyhow::Result<u32> {
    let mut link = find(handle, DEVICE).await?;
    if let Some(existing) = link.as_ref().filter(|l| !is_overlay(l, port)) {
        info!(
            device = DEVICE,
            port, "replacing an overlay device made for other settings"
        );
        handle
            .link()
            .del(existing.header.index)
            .execute()
            .await
            .with_context(|| format!("deleting the old {DEVICE}"))?;
        link = None;
    }
    let link = if let Some(link) = link {
        link
    } else {
        handle
            .link()
            .add(
                LinkMessageBuilder::<LinkGeneve>::new(DEVICE)
                    .collect_metadata()
                    .inner_proto_inherit()
                    .port(port)
                    .mtu(mtu)
                    .build(),
            )
            .execute()
            .await
            .with_context(|| format!("creating {DEVICE} (Geneve on UDP port {port})"))?;
        info!(device = DEVICE, port, mtu, "created the overlay device");
        find(handle, DEVICE)
            .await?
            .with_context(|| format!("{DEVICE} is missing after it was created"))?
    };
    settle(handle, &link, mtu, address, address6).await
}

/// Brings `link`, a device the agent made, up with MTU `mtu` and `address`, and in a
/// dual-stack cluster `address6`, as its only addresses, and returns its index.
///
/// # Errors
///
/// Returns the first netlink failure, naming what was being done.
pub(crate) async fn settle(
    handle: &Handle,
    link: &LinkMessage,
    mtu: u32,
    address: Ipv4Addr,
    address6: Option<Ipv6Addr>,
) -> anyhow::Result<u32> {
    let device = name(link).unwrap_or("the overlay device").to_string();
    let index = link.header.index;
    if crate::overlay::mtu(link) != Some(mtu) || !link.header.flags.contains(LinkFlags::Up) {
        handle
            .link()
            .set(LinkUnspec::new_with_index(index).mtu(mtu).up().build())
            .execute()
            .await
            .with_context(|| format!("setting the MTU of {device} and bringing it up"))?;
    }
    let wanted: Vec<(IpAddr, u8)> = std::iter::once((IpAddr::V4(address), 32))
        .chain(address6.map(|a| (IpAddr::V6(a), 128)))
        .collect();
    let mut present = Vec::new();
    let mut others = Vec::new();
    let mut addresses = handle
        .address()
        .get()
        .set_link_index_filter(index)
        .execute();
    while let Some(message) = addresses.try_next().await.context("listing addresses")? {
        let mine = message.attributes.iter().find_map(|a| match a {
            AddressAttribute::Address(ip) if wanted.contains(&(*ip, message.header.prefix_len)) => {
                Some(*ip)
            }
            _ => None,
        });
        match mine {
            Some(ip) => present.push(ip),
            None => others.push(message),
        }
    }
    for other in others {
        handle
            .address()
            .del(other)
            .execute()
            .await
            .with_context(|| format!("removing another address from {device}"))?;
    }
    for (ip, prefix) in wanted.into_iter().filter(|(ip, _)| !present.contains(ip)) {
        let mut add = handle.address().add(index, ip, prefix);
        if ip.is_ipv6() {
            // The agent alone hands out the address: nothing to detect, and no wait for it.
            add.message_mut()
                .attributes
                .push(AddressAttribute::Flags(AddressFlags::Nodad));
        }
        add.execute()
            .await
            .with_context(|| format!("adding {ip}/{prefix} to {device}"))?;
    }
    Ok(index)
}

/// Deletes the overlay device, and with it its routes. Returns whether there was one.
///
/// # Errors
///
/// Returns netlink failures.
pub async fn remove(handle: &Handle) -> anyhow::Result<bool> {
    delete(handle, DEVICE).await
}

/// Deletes the interface called `device`, and with it its routes. Returns whether there was
/// one.
///
/// # Errors
///
/// Returns netlink failures.
pub(crate) async fn delete(handle: &Handle, device: &str) -> anyhow::Result<bool> {
    let Some(link) = find(handle, device).await? else {
        return Ok(false);
    };
    handle
        .link()
        .del(link.header.index)
        .execute()
        .await
        .with_context(|| format!("deleting {device}"))?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(kind: InfoKind, data: Vec<InfoGeneve>) -> LinkMessage {
        let mut link = LinkMessage::default();
        link.attributes.push(LinkAttribute::IfName(DEVICE.into()));
        link.attributes.push(LinkAttribute::LinkInfo(vec![
            LinkInfo::Kind(kind),
            LinkInfo::Data(InfoData::Geneve(data)),
        ]));
        link
    }

    #[test]
    fn an_overlay_mtu_below_1280_stops_a_dual_stack_agent() {
        // Geneve on a 1300-byte interface leaves 1264; WireGuard on 1330 leaves 1270.
        let geneve = check_ipv6_mtu(true, DEVICE, inner_mtu(1300), 1300).unwrap_err();
        let text = geneve.to_string();
        assert!(
            text.contains("plexus-geneve would get MTU 1264")
                && text.contains("interface's 1300")
                && text.contains("at least 1316"),
            "{text}"
        );
        let text = check_ipv6_mtu(true, "plexus-wg", 1270, 1330)
            .unwrap_err()
            .to_string();
        assert!(
            text.contains("MTU 1270") && text.contains("at least 1340"),
            "{text}"
        );
        assert!(check_ipv6_mtu(true, DEVICE, IPV6_MIN_MTU, 1316).is_ok());
        assert!(
            check_ipv6_mtu(false, DEVICE, inner_mtu(1300), 1300).is_ok(),
            "an IPv4 cluster sets the device up"
        );
    }

    #[test]
    fn the_node_side_address_is_the_first_host() {
        assert_eq!(
            address("10.244.1.0/24".parse().unwrap()),
            Ipv4Addr::new(10, 244, 1, 1)
        );
        assert_eq!(
            address("10.244.4.0/23".parse().unwrap()),
            Ipv4Addr::new(10, 244, 4, 1)
        );
        assert_eq!(
            address6("fd00:10:244:1::/64".parse().unwrap()),
            "fd00:10:244:1::1".parse::<Ipv6Addr>().unwrap()
        );
        assert_eq!(inner_mtu(1500), 1464);
        assert_eq!(inner_mtu(9001), 8965);
    }

    #[test]
    fn only_the_device_as_created_counts() {
        let made = vec![
            InfoGeneve::CollectMetadata,
            InfoGeneve::Port(6081),
            InfoGeneve::InnerProtoInherit,
        ];
        assert!(is_overlay(&link(InfoKind::Geneve, made.clone()), 6081));
        assert!(!is_overlay(&link(InfoKind::Geneve, made.clone()), 7081));
        assert!(!is_overlay(&link(InfoKind::Vxlan, made), 6081));
        let ethernet = vec![InfoGeneve::CollectMetadata, InfoGeneve::Port(6081)];
        assert!(!is_overlay(&link(InfoKind::Geneve, ethernet), 6081));
        let one_peer = vec![
            InfoGeneve::Id(1),
            InfoGeneve::Port(6081),
            InfoGeneve::InnerProtoInherit,
        ];
        assert!(!is_overlay(&link(InfoKind::Geneve, one_peer), 6081));
    }

    #[test]
    fn a_changed_address_or_mtu_sets_the_overlay_up_again() {
        let local = Ipv4Addr::new(172, 18, 0, 3);
        assert_eq!(drift(local, 1500, Some(local), Some(1500)), None);
        assert_eq!(drift(local, 1500, None, None), None);
        assert_eq!(
            drift(local, 1500, Some(Ipv4Addr::new(172, 18, 0, 9)), Some(1500)).as_deref(),
            Some("the node's InternalIP changed from 172.18.0.3 to 172.18.0.9")
        );
        assert_eq!(
            drift(local, 1500, Some(local), Some(1400)).as_deref(),
            Some("the MTU of the interface holding the node's address changed from 1500 to 1400")
        );
    }
}
