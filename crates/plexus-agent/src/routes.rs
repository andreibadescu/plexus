//! Routes to the other nodes' pod CIDRs, of both families in a dual-stack cluster. With
//! native routing every node reaches a remote pod by sending the packet to the node that owns
//! the pod's CIDR, without encapsulation; with the overlay the route sends it into the Geneve
//! device with that node as tunnel destination (`overlay.rs`); with WireGuard it sends it into
//! the WireGuard device, which picks the peer by destination (`wireguard.rs`). The overlay and
//! WireGuard run between the nodes' IPv4 addresses and carry both families.

use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use futures::TryStreamExt;
use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use k8s_openapi::api::core::v1::Node;
use plexus_api::ROUTE_PROTO_NODE;
use rtnetlink::packet_route::AddressFamily;
use rtnetlink::packet_route::route::{
    RouteAddress, RouteAttribute, RouteIpTunnel, RouteLwTunnelEncap, RouteMessage, RouteProtocol,
    RouteScope, RouteType,
};
use rtnetlink::{Handle, RouteMessageBuilder};

use crate::overlay::{self, Tunnel};

/// The kernel's main routing table.
const MAIN_TABLE: u8 = 254;

/// The node's IPv4 pod CIDR, if the controller manager assigned one.
#[must_use]
pub fn pod_cidr(node: &Node) -> Option<Ipv4Net> {
    let spec = node.spec.as_ref()?;
    spec.pod_cidrs
        .iter()
        .flatten()
        .chain(spec.pod_cidr.iter())
        .find_map(|c| c.parse::<Ipv4Net>().ok())
        .map(|c| c.trunc())
}

/// The node's IPv6 pod CIDR inside the IPv6 cluster CIDR `cluster6`, if the controller
/// manager assigned one.
#[must_use]
pub fn pod_cidr6(node: &Node, cluster6: Ipv6Net) -> Option<Ipv6Net> {
    let spec = node.spec.as_ref()?;
    spec.pod_cidrs
        .iter()
        .flatten()
        .chain(spec.pod_cidr.iter())
        .filter_map(|c| c.parse::<Ipv6Net>().ok())
        .map(|c| c.trunc())
        .find(|c| cluster6.contains(c))
}

/// The node's pod CIDRs: the IPv4 one and, with an IPv6 cluster CIDR, the IPv6 one inside
/// it. Until the node has every one it needs, what it waits for.
///
/// # Errors
///
/// Names the pod CIDR the node lacks.
pub fn pod_cidrs(
    node: &Node,
    cluster6: Option<Ipv6Net>,
) -> Result<(Ipv4Net, Option<Ipv6Net>), String> {
    let cidr = pod_cidr(node).ok_or("waiting for the node's pod CIDR")?;
    match cluster6 {
        None => Ok((cidr, None)),
        Some(cluster6) => pod_cidr6(node, cluster6)
            .map(|c| (cidr, Some(c)))
            .ok_or_else(|| {
                format!("waiting for the node's IPv6 pod CIDR inside the cluster CIDR {cluster6}")
            }),
    }
}

/// The node's `InternalIP`s that parse as `T`.
fn internal_ips<T: std::str::FromStr>(node: &Node) -> impl Iterator<Item = T> + '_ {
    node.status
        .iter()
        .flat_map(|s| s.addresses.iter().flatten())
        .filter(|a| a.type_ == "InternalIP")
        .filter_map(|a| a.address.parse().ok())
}

/// The node's IPv4 `InternalIP`, if it reports one.
#[must_use]
pub fn internal_ip(node: &Node) -> Option<Ipv4Addr> {
    internal_ips(node).next()
}

/// The node's IPv6 `InternalIP`, if it reports one.
#[must_use]
pub fn internal_ip6(node: &Node) -> Option<Ipv6Addr> {
    internal_ips(node).next()
}

/// Where a route to another node's pod CIDR leads: the node's IPv4 `InternalIP` and, if it
/// reports one, its IPv6 `InternalIP`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Next {
    /// The IPv4 address: the gateway of IPv4 routes and the tunnel destination of all.
    pub v4: Ipv4Addr,
    /// The IPv6 address: the gateway of native IPv6 routes.
    pub v6: Option<Ipv6Addr>,
}

/// The routes the other nodes call for: each one's pod CIDR, and with `cluster6` its IPv6 pod
/// CIDR, towards its addresses. Nodes without an IPv4 `InternalIP` or the pod CIDR are skipped
/// until they have them.
#[must_use]
pub fn desired<'a>(
    own_name: &str,
    nodes: impl IntoIterator<Item = &'a Node>,
    cluster6: Option<Ipv6Net>,
) -> BTreeMap<IpNet, Next> {
    let mut routes = BTreeMap::new();
    for node in nodes
        .into_iter()
        .filter(|n| n.metadata.name.as_deref() != Some(own_name))
    {
        let Some(v4) = internal_ip(node) else {
            continue;
        };
        let next = Next {
            v4,
            v6: internal_ip6(node),
        };
        if let Some(cidr) = pod_cidr(node) {
            routes.insert(IpNet::V4(cidr), next);
        }
        if let Some(cidr6) = cluster6.and_then(|c| pod_cidr6(node, c)) {
            routes.insert(IpNet::V6(cidr6), next);
        }
    }
    routes
}

/// The other nodes' `InternalIP`s, sorted: the only sources the overlay accepts.
#[must_use]
pub fn peers<'a>(own_name: &str, nodes: impl IntoIterator<Item = &'a Node>) -> Vec<Ipv4Addr> {
    let mut peers: Vec<Ipv4Addr> = nodes
        .into_iter()
        .filter(|n| n.metadata.name.as_deref() != Some(own_name))
        .filter_map(internal_ip)
        .collect();
    peers.sort_unstable();
    peers.dedup();
    peers
}

/// A route the agent owns, as found in the kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    /// Destination.
    pub dst: IpNet,
    /// Gateway, for native routes: of the destination's family.
    pub via: Option<IpAddr>,
    /// Tunnel destination, for routes into the overlay: always IPv4.
    pub tunnel: Option<Ipv4Addr>,
    /// Output interface, for routes into a device without gateway or tunnel: WireGuard.
    pub device: Option<u32>,
    /// Whether it is the `unreachable` route for one of the node's own CIDRs.
    pub unreachable: bool,
}

/// How packets for other nodes' pods leave this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    /// Via each node's address.
    Native,
    /// Into the Geneve overlay, with each node's address as tunnel destination.
    Geneve(Tunnel),
    /// Into the WireGuard device, which picks the peer by destination.
    WireGuard {
        /// The device's interface index.
        index: u32,
        /// The device's address: the source of the node's own packets.
        address: Ipv4Addr,
        /// The device's IPv6 address, in a dual-stack cluster.
        address6: Option<Ipv6Addr>,
    },
}

/// The routes the kernel should hold along `path` for `desired`, plus an `unreachable` route
/// for each of the node's own CIDRs: packets for an address no local pod holds are dropped
/// instead of leaving through the default route. A native IPv6 route needs the node's IPv6
/// address; without it the node gets none.
fn wanted(
    own: Ipv4Net,
    own6: Option<Ipv6Net>,
    desired: &BTreeMap<IpNet, Next>,
    path: &Path,
) -> Vec<Owned> {
    let mut wanted: Vec<Owned> = desired
        .iter()
        .filter_map(|(&dst, next)| {
            let via = match (path, dst) {
                (Path::Native, IpNet::V4(_)) => Some(IpAddr::V4(next.v4)),
                (Path::Native, IpNet::V6(_)) => Some(IpAddr::V6(next.v6?)),
                _ => None,
            };
            Some(Owned {
                dst,
                via,
                tunnel: matches!(path, Path::Geneve(_)).then_some(next.v4),
                device: match path {
                    Path::WireGuard { index, .. } => Some(*index),
                    _ => None,
                },
                unreachable: false,
            })
        })
        .collect();
    for dst in std::iter::once(IpNet::V4(own)).chain(own6.map(IpNet::V6)) {
        wanted.push(Owned {
            dst,
            via: None,
            tunnel: None,
            device: None,
            unreachable: true,
        });
    }
    wanted
}

/// The routes to other nodes as the inventory shows them: each destination with its
/// gateway natively, or the node's IPv4 address the overlay sends to.
#[must_use]
pub fn shown(desired: &BTreeMap<IpNet, Next>, native: bool) -> Vec<plexus_api::NodeRoute> {
    desired
        .iter()
        .filter_map(|(&dst, next)| {
            let via = match dst {
                IpNet::V6(_) if native => IpAddr::V6(next.v6?),
                _ => IpAddr::V4(next.v4),
            };
            Some(plexus_api::NodeRoute { dst, via })
        })
        .collect()
}

/// What to change so the kernel matches `desired` along `path`, with the node's own CIDRs
/// unreachable.
#[must_use]
pub fn plan(
    current: &[Owned],
    own: Ipv4Net,
    own6: Option<Ipv6Net>,
    desired: &BTreeMap<IpNet, Next>,
    path: &Path,
) -> (Vec<Owned>, Vec<Owned>) {
    let wanted = wanted(own, own6, desired, path);
    let add = wanted
        .iter()
        .filter(|w| !current.contains(w))
        .cloned()
        .collect();
    let remove = current
        .iter()
        .filter(|c| !wanted.contains(c))
        .cloned()
        .collect();
    (add, remove)
}

/// Makes the kernel's routes with protocol [`ROUTE_PROTO_NODE`], of both families, match the
/// plan along `path`. Returns how many routes it added and removed.
///
/// # Errors
///
/// Returns the first netlink error.
pub async fn reconcile(
    handle: &Handle,
    own: Ipv4Net,
    own6: Option<Ipv6Net>,
    desired: &BTreeMap<IpNet, Next>,
    path: &Path,
) -> Result<(usize, usize), rtnetlink::Error> {
    let current: Vec<RouteMessage> = owned_routes(handle).await?;
    let parsed: Vec<Owned> = current.iter().filter_map(owned).collect();
    let (add, remove) = plan(&parsed, own, own6, desired, path);
    for route in &remove {
        // Delete what the kernel holds, which may lack attributes `message` would add.
        let held = current
            .iter()
            .find(|r| owned(r).as_ref() == Some(route))
            .cloned()
            .unwrap_or_else(|| message(route, path));
        handle.route().del(held).execute().await?;
    }
    for route in &add {
        handle
            .route()
            .add(message(route, path))
            .replace()
            .execute()
            .await?;
    }
    Ok((add.len(), remove.len()))
}

async fn owned_routes(handle: &Handle) -> Result<Vec<RouteMessage>, rtnetlink::Error> {
    let mut all: Vec<RouteMessage> = handle
        .route()
        .get(RouteMessageBuilder::<Ipv4Addr>::new().build())
        .execute()
        .try_collect()
        .await?;
    let v6: Vec<RouteMessage> = handle
        .route()
        .get(RouteMessageBuilder::<Ipv6Addr>::new().build())
        .execute()
        .try_collect()
        .await?;
    all.extend(v6);
    Ok(all
        .into_iter()
        .filter(|r| {
            r.header.table == MAIN_TABLE
                && r.header.protocol == RouteProtocol::Other(ROUTE_PROTO_NODE)
        })
        .collect())
}

fn owned(route: &RouteMessage) -> Option<Owned> {
    let mut dst = match route.header.address_family {
        AddressFamily::Inet => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        AddressFamily::Inet6 => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        _ => return None,
    };
    let mut via = None;
    let mut tunnel = None;
    let mut oif = None;
    for attr in &route.attributes {
        match attr {
            RouteAttribute::Destination(RouteAddress::Inet(a)) => dst = IpAddr::V4(*a),
            RouteAttribute::Destination(RouteAddress::Inet6(a)) => dst = IpAddr::V6(*a),
            RouteAttribute::Gateway(RouteAddress::Inet(a)) => via = Some(IpAddr::V4(*a)),
            RouteAttribute::Gateway(RouteAddress::Inet6(a)) => via = Some(IpAddr::V6(*a)),
            RouteAttribute::Oif(index) => oif = Some(*index),
            RouteAttribute::Encap(encaps) => {
                for encap in encaps {
                    if let RouteLwTunnelEncap::Ip(RouteIpTunnel::Destination(a)) = encap {
                        tunnel = Some(*a);
                    }
                }
            }
            _ => {}
        }
    }
    let unreachable = route.header.kind == RouteType::Unreachable;
    Some(Owned {
        dst: IpNet::new(dst, route.header.destination_prefix_length).ok()?,
        via,
        tunnel,
        // Native and overlay routes name an interface too, and the kernel gives IPv6
        // unreachable routes the loopback device; only a bare one is a device route.
        device: oif.filter(|_| via.is_none() && tunnel.is_none() && !unreachable),
        unreachable,
    })
}

/// The route as the kernel wants it. A route into the overlay names the device, the node's
/// address as outer source, the peer as tunnel destination and the device's address of the
/// route's family as preferred source for the node's own packets. A route into WireGuard
/// names the device and its address of the route's family as preferred source.
fn message(route: &Owned, path: &Path) -> RouteMessage {
    let source = preferred(route, path);
    match route.dst {
        IpNet::V4(dst) => {
            let mut builder = RouteMessageBuilder::<Ipv4Addr>::new()
                .destination_prefix(dst.addr(), dst.prefix_len());
            if let Some(IpAddr::V4(via)) = route.via {
                builder = builder.gateway(via);
            }
            if let Some(IpAddr::V4(source)) = source {
                builder = builder.pref_source(source);
            }
            finish(builder, route, path)
        }
        IpNet::V6(dst) => {
            let mut builder = RouteMessageBuilder::<Ipv6Addr>::new()
                .destination_prefix(dst.addr(), dst.prefix_len());
            if let Some(IpAddr::V6(via)) = route.via {
                builder = builder.gateway(via);
            }
            if let Some(IpAddr::V6(source)) = source {
                builder = builder.pref_source(source);
            }
            finish(builder, route, path)
        }
    }
}

/// The preferred source of a route into the overlay or WireGuard: the device's address of
/// the route's family.
fn preferred(route: &Owned, path: &Path) -> Option<IpAddr> {
    let (v4, v6) = match path {
        Path::Geneve(tunnel) if route.tunnel.is_some() => (tunnel.address, tunnel.address6),
        Path::WireGuard {
            address, address6, ..
        } if route.device.is_some() => (*address, *address6),
        _ => return None,
    };
    match route.dst {
        IpNet::V4(_) => Some(IpAddr::V4(v4)),
        IpNet::V6(_) => v6.map(IpAddr::V6),
    }
}

/// The attributes routes of both families share.
fn finish<T>(mut builder: RouteMessageBuilder<T>, route: &Owned, path: &Path) -> RouteMessage {
    builder = builder.protocol(RouteProtocol::Other(ROUTE_PROTO_NODE));
    if route.unreachable {
        builder = builder.kind(RouteType::Unreachable);
    }
    if let (Some(peer), Path::Geneve(tunnel)) = (route.tunnel, path) {
        builder = builder
            .output_interface(tunnel.index)
            .scope(RouteScope::Link)
            .encap_ip(vec![
                RouteIpTunnel::Id(overlay::VNI),
                RouteIpTunnel::Destination(peer),
                RouteIpTunnel::Source(tunnel.local),
                RouteIpTunnel::Ttl(overlay::TTL),
            ]);
    }
    if let Some(index) = route.device {
        builder = builder.output_interface(index).scope(RouteScope::Link);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{NodeAddress, NodeSpec, NodeStatus};
    use kube::api::ObjectMeta;

    const GENEVE: Path = Path::Geneve(Tunnel {
        index: 7,
        local: Ipv4Addr::new(172, 18, 0, 2),
        address: Ipv4Addr::new(10, 244, 0, 1),
        address6: None,
    });
    const WIREGUARD: Path = Path::WireGuard {
        index: 9,
        address: Ipv4Addr::new(10, 244, 0, 1),
        address6: None,
    };

    fn node(name: &str, cidr: Option<&str>, ip: Option<&str>) -> Node {
        dual(
            name,
            &cidr.into_iter().collect::<Vec<_>>(),
            &ip.into_iter().collect::<Vec<_>>(),
        )
    }

    /// A node with pod CIDRs `cidrs` and `InternalIP`s `ips`, of either family.
    fn dual(name: &str, cidrs: &[&str], ips: &[&str]) -> Node {
        Node {
            metadata: ObjectMeta {
                name: Some(name.into()),
                ..ObjectMeta::default()
            },
            spec: Some(NodeSpec {
                pod_cidr: cidrs.first().map(|c| (*c).into()),
                pod_cidrs: (!cidrs.is_empty()).then(|| cidrs.iter().map(|c| (*c).into()).collect()),
                ..NodeSpec::default()
            }),
            status: Some(NodeStatus {
                addresses: (!ips.is_empty()).then(|| {
                    std::iter::once(NodeAddress {
                        type_: "Hostname".into(),
                        address: name.into(),
                    })
                    .chain(ips.iter().map(|ip| NodeAddress {
                        type_: "InternalIP".into(),
                        address: (*ip).into(),
                    }))
                    .collect()
                }),
                ..NodeStatus::default()
            }),
        }
    }

    #[test]
    fn desired_routes_cover_other_ready_nodes_only() {
        let nodes = [
            node("self", Some("10.244.0.0/24"), Some("172.18.0.2")),
            node("b", Some("10.244.1.0/24"), Some("172.18.0.3")),
            node("no-cidr", None, Some("172.18.0.4")),
            node("no-ip", Some("10.244.3.0/24"), None),
        ];
        let routes = desired("self", &nodes, None);
        assert_eq!(
            routes,
            BTreeMap::from([("10.244.1.0/24".parse().unwrap(), next("172.18.0.3", None))])
        );
        // A node without a pod CIDR yet may already send into the overlay.
        assert_eq!(
            peers("self", &nodes),
            [Ipv4Addr::new(172, 18, 0, 3), Ipv4Addr::new(172, 18, 0, 4)]
        );
    }

    fn next(v4: &str, v6: Option<&str>) -> Next {
        Next {
            v4: v4.parse().unwrap(),
            v6: v6.map(|a| a.parse().unwrap()),
        }
    }

    /// IPv4 routes towards nodes with an IPv4 address alone.
    fn routes4(pairs: &[(&str, &str)]) -> BTreeMap<IpNet, Next> {
        pairs
            .iter()
            .map(|(dst, via)| (dst.parse().unwrap(), next(via, None)))
            .collect()
    }

    fn own() -> Ipv4Net {
        "10.244.0.0/24".parse().unwrap()
    }

    #[test]
    fn plan_adds_missing_and_removes_stale_routes() {
        let keep = native("10.244.1.0/24", "172.18.0.3");
        let stale = native("10.244.9.0/24", "172.18.0.9");
        let moved = native("10.244.2.0/24", "172.18.0.99");
        let desired = routes4(&[
            ("10.244.1.0/24", "172.18.0.3"),
            ("10.244.2.0/24", "172.18.0.4"),
        ]);
        let (add, remove) = plan(
            &[keep.clone(), stale.clone(), moved.clone()],
            own(),
            None,
            &desired,
            &Path::Native,
        );
        assert_eq!(remove, vec![stale, moved]);
        assert_eq!(add.len(), 2);
        assert!(
            add.iter()
                .any(|r| r.unreachable && r.dst == IpNet::V4(own()))
        );
        assert!(
            add.iter()
                .any(|r| r.via == Some("172.18.0.4".parse().unwrap()))
        );
    }

    #[test]
    fn plan_is_empty_when_in_sync() {
        let current = [unreachable("10.244.0.0/24")];
        let (add, remove) = plan(&current, own(), None, &BTreeMap::new(), &Path::Native);
        assert!(add.is_empty() && remove.is_empty());
        let (add, remove) = plan(&current, own(), None, &BTreeMap::new(), &GENEVE);
        assert!(add.is_empty() && remove.is_empty());
    }

    fn native(dst: &str, via: &str) -> Owned {
        Owned {
            dst: dst.parse().unwrap(),
            via: Some(via.parse().unwrap()),
            tunnel: None,
            device: None,
            unreachable: false,
        }
    }

    fn overlay_route(dst: &str, peer: &str) -> Owned {
        Owned {
            dst: dst.parse().unwrap(),
            via: None,
            tunnel: Some(peer.parse().unwrap()),
            device: None,
            unreachable: false,
        }
    }

    fn unreachable(own: &str) -> Owned {
        Owned {
            dst: own.parse().unwrap(),
            via: None,
            tunnel: None,
            device: None,
            unreachable: true,
        }
    }

    #[test]
    fn overlay_routes_are_planned_per_node() {
        let desired = routes4(&[
            ("10.244.1.0/24", "172.18.0.3"),
            ("10.244.2.0/24", "192.168.7.4"),
        ]);
        let was_native = native("10.244.1.0/24", "172.18.0.3");
        let kept = overlay_route("10.244.2.0/24", "192.168.7.4");
        let moved = overlay_route("10.244.2.0/24", "192.168.7.99");
        let gone = overlay_route("10.244.9.0/24", "192.168.7.9");
        let current = [
            was_native.clone(),
            kept.clone(),
            moved.clone(),
            gone.clone(),
            unreachable("10.244.0.0/24"),
        ];
        let (add, remove) = plan(&current, own(), None, &desired, &GENEVE);
        assert_eq!(add, vec![overlay_route("10.244.1.0/24", "172.18.0.3")]);
        assert_eq!(remove, vec![was_native, moved, gone]);
        // Back to native: every overlay route goes.
        let (add, remove) = plan(
            &[kept.clone(), unreachable("10.244.0.0/24")],
            own(),
            None,
            &desired,
            &Path::Native,
        );
        assert_eq!(
            add,
            vec![
                native("10.244.1.0/24", "172.18.0.3"),
                native("10.244.2.0/24", "192.168.7.4")
            ]
        );
        assert_eq!(remove, vec![kept]);
    }

    /// A route as the kernel would send it back.
    fn read_back(built: &RouteMessage) -> Option<Owned> {
        use rtnetlink::packet_core::{Emitable, Parseable};
        let mut bytes = vec![0; built.buffer_len()];
        built.emit(&mut bytes);
        owned(&RouteMessage::parse(bytes.as_slice()).unwrap())
    }

    #[test]
    fn overlay_routes_carry_the_tunnel_and_read_back() {
        let tunnel = Tunnel {
            index: 7,
            local: "172.18.0.2".parse().unwrap(),
            address: "10.244.0.1".parse().unwrap(),
            address6: Some("fd00:10:244::1".parse().unwrap()),
        };
        let route = overlay_route("10.244.1.0/24", "172.18.0.3");
        let built = message(&route, &Path::Geneve(tunnel));
        assert!(built.attributes.contains(&RouteAttribute::Oif(7)));
        assert!(
            built
                .attributes
                .contains(&RouteAttribute::PrefSource(RouteAddress::Inet(
                    "10.244.0.1".parse().unwrap()
                )))
        );
        let encap = RouteAttribute::Encap(vec![
            RouteLwTunnelEncap::Ip(RouteIpTunnel::Id(1)),
            RouteLwTunnelEncap::Ip(RouteIpTunnel::Destination("172.18.0.3".parse().unwrap())),
            RouteLwTunnelEncap::Ip(RouteIpTunnel::Source("172.18.0.2".parse().unwrap())),
            RouteLwTunnelEncap::Ip(RouteIpTunnel::Ttl(64)),
        ]);
        assert!(built.attributes.contains(&encap));
        assert_eq!(built.header.scope, RouteScope::Link);
        assert_eq!(read_back(&built), Some(route));
        // An IPv6 route into the overlay: the same IPv4 tunnel, the device's IPv6 source.
        let route6 = overlay_route("fd00:10:244:1::/64", "172.18.0.3");
        let built = message(&route6, &Path::Geneve(tunnel));
        assert_eq!(built.header.address_family, AddressFamily::Inet6);
        assert!(built.attributes.contains(&encap));
        assert!(
            built
                .attributes
                .contains(&RouteAttribute::PrefSource(RouteAddress::Inet6(
                    "fd00:10:244::1".parse().unwrap()
                )))
        );
        assert_eq!(read_back(&built), Some(route6));
        // A native route has neither device nor tunnel.
        let plain = native("10.244.1.0/24", "172.18.0.3");
        let built = message(&plain, &Path::Geneve(tunnel));
        assert!(
            !built
                .attributes
                .iter()
                .any(|a| matches!(a, RouteAttribute::Encap(_) | RouteAttribute::Oif(_)))
        );
        assert_eq!(owned(&built), Some(plain));
    }

    fn device_route(dst: &str, index: u32) -> Owned {
        Owned {
            dst: dst.parse().unwrap(),
            via: None,
            tunnel: None,
            device: Some(index),
            unreachable: false,
        }
    }

    #[test]
    fn wireguard_routes_go_into_the_device_and_read_back() {
        let desired = routes4(&[
            ("10.244.1.0/24", "172.18.0.3"),
            ("10.244.2.0/24", "172.18.0.4"),
        ]);
        let was_geneve = overlay_route("10.244.1.0/24", "172.18.0.3");
        let kept = device_route("10.244.2.0/24", 9);
        // A route into an earlier device, gone with it or left behind.
        let stale = device_route("10.244.3.0/24", 4);
        let current = [
            was_geneve.clone(),
            kept.clone(),
            stale.clone(),
            unreachable("10.244.0.0/24"),
        ];
        let (add, remove) = plan(&current, own(), None, &desired, &WIREGUARD);
        assert_eq!(add, vec![device_route("10.244.1.0/24", 9)]);
        assert_eq!(remove, vec![was_geneve, stale]);
        // Back to native: every device route goes.
        let (add, remove) = plan(
            &[kept.clone(), unreachable("10.244.0.0/24")],
            own(),
            None,
            &desired,
            &Path::Native,
        );
        assert_eq!(add.len(), 2);
        assert_eq!(remove, vec![kept.clone()]);

        let built = message(&kept, &WIREGUARD);
        assert!(built.attributes.contains(&RouteAttribute::Oif(9)));
        assert!(
            built
                .attributes
                .contains(&RouteAttribute::PrefSource(RouteAddress::Inet(
                    "10.244.0.1".parse().unwrap()
                )))
        );
        assert!(
            !built
                .attributes
                .iter()
                .any(|a| matches!(a, RouteAttribute::Encap(_) | RouteAttribute::Gateway(_)))
        );
        assert_eq!(built.header.scope, RouteScope::Link);
        assert_eq!(read_back(&built), Some(kept));
        // With an IPv6 address on the device, IPv6 routes prefer it.
        let wireguard6 = Path::WireGuard {
            index: 9,
            address: "10.244.0.1".parse().unwrap(),
            address6: Some("fd00:10:244::1".parse().unwrap()),
        };
        let route6 = device_route("fd00:10:244:2::/64", 9);
        let built = message(&route6, &wireguard6);
        assert!(
            built
                .attributes
                .contains(&RouteAttribute::PrefSource(RouteAddress::Inet6(
                    "fd00:10:244::1".parse().unwrap()
                )))
        );
        assert_eq!(read_back(&built), Some(route6));
        // A native route that names its interface, as the kernel reports it, is no device route.
        let mut native_route = message(&native("10.244.1.0/24", "172.18.0.3"), &Path::Native);
        native_route.attributes.push(RouteAttribute::Oif(2));
        assert_eq!(owned(&native_route).unwrap().device, None);
        // Nor is an IPv6 unreachable route, which the kernel gives the loopback device.
        let mut unreachable6 = message(&unreachable("fd00:10:244::/64"), &Path::Native);
        unreachable6.attributes.push(RouteAttribute::Oif(1));
        assert_eq!(owned(&unreachable6), Some(unreachable("fd00:10:244::/64")));
    }

    #[test]
    fn pod_cidrs_are_chosen_per_family() {
        let cluster6: Ipv6Net = "fd00:10:244::/56".parse().unwrap();
        let both = dual(
            "a",
            &["10.244.1.0/24", "fd00:10:244:1::/64"],
            &["172.18.0.3"],
        );
        assert_eq!(
            pod_cidrs(&both, Some(cluster6)),
            Ok((
                "10.244.1.0/24".parse().unwrap(),
                Some("fd00:10:244:1::/64".parse().unwrap())
            ))
        );
        assert_eq!(
            pod_cidrs(&both, None),
            Ok(("10.244.1.0/24".parse().unwrap(), None))
        );
        // Listed first, the IPv6 CIDR is found all the same.
        let first6 = dual("a", &["fd00:10:244:1::/64", "10.244.1.0/24"], &[]);
        assert_eq!(
            pod_cidr6(&first6, cluster6),
            Some("fd00:10:244:1::/64".parse().unwrap())
        );
        assert_eq!(pod_cidr(&first6), Some("10.244.1.0/24".parse().unwrap()));
        let only4 = dual("a", &["10.244.1.0/24"], &[]);
        let outside = dual("a", &["10.244.1.0/24", "fd00:99::/64"], &[]);
        for node in [only4, outside] {
            let waits = pod_cidrs(&node, Some(cluster6)).unwrap_err();
            assert_eq!(
                waits,
                "waiting for the node's IPv6 pod CIDR inside the cluster CIDR fd00:10:244::/56"
            );
        }
        assert_eq!(
            pod_cidrs(&dual("a", &[], &[]), Some(cluster6)).unwrap_err(),
            "waiting for the node's pod CIDR"
        );
    }

    #[test]
    fn routes_are_planned_per_family() {
        let cluster6: Ipv6Net = "fd00:10:244::/56".parse().unwrap();
        let own6: Ipv6Net = "fd00:10:244::/64".parse().unwrap();
        let nodes = [
            dual(
                "self",
                &["10.244.0.0/24", "fd00:10:244::/64"],
                &["172.18.0.2", "fc00::2"],
            ),
            dual(
                "both",
                &["10.244.1.0/24", "fd00:10:244:1::/64"],
                &["172.18.0.3", "fc00::3"],
            ),
            dual("no-cidr6", &["10.244.2.0/24"], &["172.18.0.4", "fc00::4"]),
            dual(
                "no-ip6",
                &["10.244.3.0/24", "fd00:10:244:3::/64"],
                &["172.18.0.5"],
            ),
        ];
        let desired = desired("self", &nodes, Some(cluster6));
        assert_eq!(
            desired,
            BTreeMap::from([
                (
                    "10.244.1.0/24".parse().unwrap(),
                    next("172.18.0.3", Some("fc00::3"))
                ),
                (
                    "10.244.2.0/24".parse().unwrap(),
                    next("172.18.0.4", Some("fc00::4"))
                ),
                ("10.244.3.0/24".parse().unwrap(), next("172.18.0.5", None)),
                (
                    "fd00:10:244:1::/64".parse().unwrap(),
                    next("172.18.0.3", Some("fc00::3"))
                ),
                (
                    "fd00:10:244:3::/64".parse().unwrap(),
                    next("172.18.0.5", None)
                ),
            ])
        );
        let stale4 = native("10.244.9.0/24", "172.18.0.9");
        let stale6 = native("fd00:10:244:9::/64", "fc00::9");
        let current = [stale4.clone(), stale6.clone(), unreachable("10.244.0.0/24")];
        let (add, remove) = plan(&current, own(), Some(own6), &desired, &Path::Native);
        assert_eq!(
            add,
            vec![
                native("10.244.1.0/24", "172.18.0.3"),
                native("10.244.2.0/24", "172.18.0.4"),
                native("10.244.3.0/24", "172.18.0.5"),
                native("fd00:10:244:1::/64", "fc00::3"),
                unreachable("fd00:10:244::/64"),
            ]
        );
        assert_eq!(remove, vec![stale4, stale6]);
        // Through the overlay, the node without an IPv6 address gets its IPv6 route too.
        let (add, _) = plan(&[], own(), Some(own6), &desired, &GENEVE);
        assert!(add.contains(&overlay_route("fd00:10:244:3::/64", "172.18.0.5")));
        assert_eq!(add.len(), 7);
        // What the inventory shows: the gateways natively, the IPv4 address through overlays.
        let natively = shown(&desired, true);
        assert_eq!(natively.len(), 4);
        assert!(natively.contains(&plexus_api::NodeRoute {
            dst: "fd00:10:244:1::/64".parse().unwrap(),
            via: "fc00::3".parse().unwrap(),
        }));
        let overlaid = shown(&desired, false);
        assert_eq!(overlaid.len(), 5);
        assert!(overlaid.contains(&plexus_api::NodeRoute {
            dst: "fd00:10:244:3::/64".parse().unwrap(),
            via: "172.18.0.5".parse().unwrap(),
        }));
    }
}
