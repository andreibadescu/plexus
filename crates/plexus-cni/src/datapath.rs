//! Wires a pod into the node with netlink.
//!
//! Each pod gets a veth pair. The pod side becomes `eth0` with the pod's address as a /32
//! and a default route via [`plexus_api::GATEWAY`], a link-local address whose permanent
//! neighbour entry points at the host side's MAC. The host side has no address; a /32 route
//! sends the pod's address into it. No bridge: the node routes every packet, which is
//! where later eBPF programs attach.
//!
//! In a dual-stack cluster the pod also holds its IPv6 address as a /128, with a default route
//! via [`plexus_api::GATEWAY6`] and a permanent neighbour entry for it, and the host routes the
//! /128 into the veth with a permanent neighbour entry for the pod's address, so neither side
//! waits for neighbour discovery.

use std::fs::File;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::AsRawFd;
use std::path::Path;

use futures::TryStreamExt;
use nix::errno::Errno;
use nix::sched::{CloneFlags, setns};
use plexus_api::ROUTE_PROTO_POD;
use rtnetlink::packet_route::address::{AddressAttribute, AddressFlags};
use rtnetlink::packet_route::link::{LinkAttribute, LinkFlags, LinkMessage};
use rtnetlink::packet_route::neighbour::NeighbourState;
use rtnetlink::packet_route::route::{RouteProtocol, RouteScope};
use rtnetlink::{Handle, LinkUnspec, LinkVeth, RouteMessageBuilder};

use crate::conf::Names;

/// A datapath failure, with what was being done.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A netlink request failed.
    #[error("{0}: {1}")]
    Netlink(&'static str, rtnetlink::Error),
    /// A system call failed.
    #[error("{0}: {1}")]
    Io(&'static str, io::Error),
    /// The kernel state was not what was expected.
    #[error("{0}")]
    State(String),
}

/// What to wire.
#[derive(Debug, Clone, Copy)]
pub struct Setup<'a> {
    /// Path of the pod's network namespace.
    pub netns: &'a Path,
    /// Interface name inside the pod.
    pub ifname: &'a str,
    /// Interface names derived from the attachment.
    pub names: &'a Names,
    /// The pod's address.
    pub ip: Ipv4Addr,
    /// The pod's gateway.
    pub gateway: Ipv4Addr,
    /// The pod's IPv6 address and gateway, in a dual-stack cluster.
    pub ip6: Option<(Ipv6Addr, Ipv6Addr)>,
    /// MTU of both veth ends, if set.
    pub mtu: Option<u32>,
}

/// The MAC addresses of the wired interfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wired {
    /// Host side.
    pub host_mac: String,
    /// Pod side.
    pub pod_mac: String,
}

/// Creates and configures the pod's interfaces. Leftovers of an earlier attempt for the same
/// attachment are removed first.
///
/// # Errors
///
/// Returns the first failure; the caller cleans up with [`teardown`].
pub fn setup(s: &Setup<'_>) -> Result<Wired, Error> {
    let netns =
        File::open(s.netns).map_err(|e| Error::Io("opening the pod network namespace", e))?;
    let rt = runtime()?;
    let (host_index, host_mac) = rt.block_on(async {
        let handle = connect()?;
        for name in [&s.names.host, &s.names.temp] {
            if let Some(link) = find_link(&handle, name).await? {
                delete_link(&handle, link.header.index).await?;
            }
        }
        let mut veth = LinkVeth::new(&s.names.host, &s.names.temp);
        if let Some(mtu) = s.mtu {
            veth = veth.mtu(mtu);
        }
        handle
            .link()
            .add(veth.build())
            .execute()
            .await
            .map_err(|e| Error::Netlink("creating the veth pair", e))?;
        let peer = need_link(&handle, &s.names.temp).await?;
        handle
            .link()
            .set(
                LinkUnspec::new_with_index(peer.header.index)
                    .setns_by_fd(netns.as_raw_fd())
                    .build(),
            )
            .execute()
            .await
            .map_err(|e| Error::Netlink("moving the veth peer into the pod", e))?;
        let host = need_link(&handle, &s.names.host).await?;
        Ok::<_, Error>((host.header.index, mac(&host)))
    })?;

    let host_mac_bytes = parse_mac(&host_mac)?;
    let pod_mac = in_netns(&netns, |handle| pod_side(handle, s, host_mac_bytes))?;
    let pod_mac_bytes = parse_mac(&pod_mac)?;

    rt.block_on(async {
        let handle = connect()?;
        handle
            .link()
            .set(LinkUnspec::new_with_index(host_index).up().build())
            .execute()
            .await
            .map_err(|e| Error::Netlink("bringing the host side up", e))?;
        let route = RouteMessageBuilder::<Ipv4Addr>::new()
            .destination_prefix(s.ip, 32)
            .output_interface(host_index)
            .scope(RouteScope::Link)
            .protocol(RouteProtocol::Other(ROUTE_PROTO_POD))
            .build();
        handle
            .route()
            .add(route)
            .replace()
            .execute()
            .await
            .map_err(|e| Error::Netlink("adding the host route to the pod", e))?;
        if let Some((ip6, _)) = s.ip6 {
            host_side6(&handle, host_index, ip6, pod_mac_bytes).await?;
        }
        Ok(())
    })?;
    Ok(Wired { host_mac, pod_mac })
}

/// The host's side of the pod's IPv6 address: its /128 route into the veth and a permanent
/// neighbour entry for it.
async fn host_side6(
    handle: &Handle,
    host_index: u32,
    ip6: Ipv6Addr,
    pod_mac: [u8; 6],
) -> Result<(), Error> {
    let route = RouteMessageBuilder::<Ipv6Addr>::new()
        .destination_prefix(ip6, 128)
        .output_interface(host_index)
        .protocol(RouteProtocol::Other(ROUTE_PROTO_POD))
        .build();
    handle
        .route()
        .add(route)
        .replace()
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the host IPv6 route to the pod", e))?;
    handle
        .neighbours()
        .add(host_index, IpAddr::V6(ip6))
        .link_layer_address(&pod_mac)
        .state(NeighbourState::Permanent)
        .replace()
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the pod's IPv6 neighbour", e))
}

async fn pod_side(handle: Handle, s: &Setup<'_>, host_mac: [u8; 6]) -> Result<String, Error> {
    let link = need_link(&handle, &s.names.temp).await?;
    let index = link.header.index;
    // The veth's MTU attribute set at creation covers the host end only.
    let mut rename = LinkUnspec::new_with_index(index).name(s.ifname.to_string());
    if let Some(mtu) = s.mtu {
        rename = rename.mtu(mtu);
    }
    handle
        .link()
        .set(rename.build())
        .execute()
        .await
        .map_err(|e| Error::Netlink("renaming the pod interface", e))?;
    handle
        .link()
        .set(LinkUnspec::new_with_index(index).up().build())
        .execute()
        .await
        .map_err(|e| Error::Netlink("bringing the pod interface up", e))?;
    handle
        .address()
        .add(index, IpAddr::V4(s.ip), 32)
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the pod address", e))?;
    let gateway_route = RouteMessageBuilder::<Ipv4Addr>::new()
        .destination_prefix(s.gateway, 32)
        .output_interface(index)
        .scope(RouteScope::Link)
        .build();
    handle
        .route()
        .add(gateway_route)
        .replace()
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the route to the gateway", e))?;
    let default_route = RouteMessageBuilder::<Ipv4Addr>::new()
        .gateway(s.gateway)
        .output_interface(index)
        .build();
    handle
        .route()
        .add(default_route)
        .replace()
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the default route", e))?;
    handle
        .neighbours()
        .add(index, IpAddr::V4(s.gateway))
        .link_layer_address(&host_mac)
        .state(NeighbourState::Permanent)
        .replace()
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the gateway neighbour", e))?;
    if let Some((ip6, gateway6)) = s.ip6 {
        pod_side6(&handle, index, ip6, gateway6, host_mac).await?;
    }
    Ok(mac(&need_link(&handle, s.ifname).await?))
}

/// The pod's IPv6 address as a /128 without duplicate address detection (the agent alone hands
/// it out), a permanent neighbour entry for the link-local gateway with the host side's MAC,
/// and the default route via it.
async fn pod_side6(
    handle: &Handle,
    index: u32,
    ip6: Ipv6Addr,
    gateway6: Ipv6Addr,
    host_mac: [u8; 6],
) -> Result<(), Error> {
    let mut address = handle.address().add(index, IpAddr::V6(ip6), 128);
    address
        .message_mut()
        .attributes
        .push(AddressAttribute::Flags(AddressFlags::Nodad));
    address
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the pod IPv6 address", e))?;
    handle
        .neighbours()
        .add(index, IpAddr::V6(gateway6))
        .link_layer_address(&host_mac)
        .state(NeighbourState::Permanent)
        .replace()
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the IPv6 gateway neighbour", e))?;
    // A link-local gateway needs no route of its own, only the interface.
    let default_route = RouteMessageBuilder::<Ipv6Addr>::new()
        .gateway(gateway6)
        .output_interface(index)
        .build();
    handle
        .route()
        .add(default_route)
        .replace()
        .execute()
        .await
        .map_err(|e| Error::Netlink("adding the IPv6 default route", e))?;
    Ok(())
}

/// Deletes the attachment's host interface, which also deletes the pod side and the host
/// route. A missing interface is not an error.
///
/// # Errors
///
/// Returns netlink failures other than "no such device".
pub fn teardown(names: &Names) -> Result<(), Error> {
    runtime()?.block_on(async {
        let handle = connect()?;
        for name in [&names.host, &names.temp] {
            if let Some(link) = find_link(&handle, name).await? {
                delete_link(&handle, link.header.index).await?;
            }
        }
        Ok(())
    })
}

/// Verifies the host interface is up and the pod interface holds `ip`, and `ip6` if given.
///
/// # Errors
///
/// Describes the first thing that is missing.
pub fn check(
    names: &Names,
    netns: &Path,
    ifname: &str,
    ip: Ipv4Addr,
    ip6: Option<Ipv6Addr>,
) -> Result<(), Error> {
    runtime()?.block_on(async {
        let handle = connect()?;
        let host = need_link(&handle, &names.host).await?;
        if !host.header.flags.contains(LinkFlags::Up) {
            return Err(Error::State(format!("{} is down", names.host)));
        }
        Ok(())
    })?;
    let netns = File::open(netns).map_err(|e| Error::Io("opening the pod network namespace", e))?;
    in_netns(&netns, |handle| async move {
        let link = need_link(&handle, ifname).await?;
        let addresses: Vec<_> = handle
            .address()
            .get()
            .set_link_index_filter(link.header.index)
            .execute()
            .try_collect()
            .await
            .map_err(|e| Error::Netlink("listing pod addresses", e))?;
        let held: Vec<IpAddr> = addresses
            .iter()
            .flat_map(|a| &a.attributes)
            .filter_map(|attr| match attr {
                AddressAttribute::Address(a) => Some(*a),
                _ => None,
            })
            .collect();
        let missing = std::iter::once(IpAddr::V4(ip))
            .chain(ip6.map(IpAddr::V6))
            .find(|a| !held.contains(a));
        match missing {
            None => Ok(()),
            Some(a) => Err(Error::State(format!("{ifname} does not hold {a}"))),
        }
    })
}

/// Runs `f` with a netlink handle inside the network namespace `netns`. Namespaces belong to
/// threads, so this uses a short-lived thread that never returns to the host namespace.
fn in_netns<T, F, Fut>(netns: &File, f: F) -> Result<T, Error>
where
    T: Send,
    F: FnOnce(Handle) -> Fut + Send,
    Fut: Future<Output = Result<T, Error>>,
{
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                setns(netns, CloneFlags::CLONE_NEWNET)
                    .map_err(|e| Error::Io("entering the pod network namespace", e.into()))?;
                runtime()?.block_on(async { f(connect()?).await })
            })
            .join()
            .unwrap_or_else(|_| Err(Error::State("the namespace thread panicked".into())))
    })
}

fn runtime() -> Result<tokio::runtime::Runtime, Error> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Error::Io("starting the async runtime", e))
}

fn connect() -> Result<Handle, Error> {
    let (connection, handle, _) =
        rtnetlink::new_connection().map_err(|e| Error::Io("opening netlink", e))?;
    tokio::spawn(connection);
    Ok(handle)
}

async fn find_link(handle: &Handle, name: &str) -> Result<Option<LinkMessage>, Error> {
    match handle
        .link()
        .get()
        .match_name(name.to_string())
        .execute()
        .try_next()
        .await
    {
        Ok(link) => Ok(link),
        Err(e) if is_errno(&e, Errno::ENODEV) => Ok(None),
        Err(e) => Err(Error::Netlink("looking up an interface", e)),
    }
}

async fn need_link(handle: &Handle, name: &str) -> Result<LinkMessage, Error> {
    find_link(handle, name)
        .await?
        .ok_or_else(|| Error::State(format!("interface {name} is missing")))
}

async fn delete_link(handle: &Handle, index: u32) -> Result<(), Error> {
    match handle.link().del(index).execute().await {
        Err(e) if !is_errno(&e, Errno::ENODEV) => Err(Error::Netlink("deleting an interface", e)),
        _ => Ok(()),
    }
}

fn is_errno(e: &rtnetlink::Error, errno: Errno) -> bool {
    matches!(e, rtnetlink::Error::NetlinkError(m) if m.to_io().raw_os_error() == Some(errno as i32))
}

fn mac(link: &LinkMessage) -> String {
    link.attributes
        .iter()
        .find_map(|a| match a {
            LinkAttribute::Address(bytes) => Some(format_mac(bytes)),
            _ => None,
        })
        .unwrap_or_default()
}

fn format_mac(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn parse_mac(text: &str) -> Result<[u8; 6], Error> {
    let bytes: Vec<u8> = text
        .split(':')
        .map(|part| u8::from_str_radix(part, 16))
        .collect::<Result<_, _>>()
        .map_err(|_| Error::State(format!("invalid MAC address {text:?}")))?;
    bytes
        .try_into()
        .map_err(|_| Error::State(format!("invalid MAC address {text:?}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mac_addresses_round_trip() {
        let text = format_mac(&[0x02, 0xab, 0, 0x10, 0xff, 0x01]);
        assert_eq!(text, "02:ab:00:10:ff:01");
        assert_eq!(parse_mac(&text).unwrap(), [0x02, 0xab, 0, 0x10, 0xff, 0x01]);
        assert!(parse_mac("02:ab").is_err());
        assert!(parse_mac("zz:00:00:00:00:00").is_err());
    }
}
