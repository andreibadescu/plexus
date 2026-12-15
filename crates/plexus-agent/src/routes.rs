//! Routes to the other nodes' pod CIDRs. With native routing every node reaches a remote pod
//! by sending the packet to the node that owns the pod's CIDR, without encapsulation; with
//! the overlay the route sends it into the Geneve device with that node as tunnel
//! destination (`overlay.rs`).

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use futures::TryStreamExt;
use ipnet::Ipv4Net;
use k8s_openapi::api::core::v1::Node;
use plexus_api::ROUTE_PROTO_NODE;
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

/// The node's IPv4 `InternalIP`, if it reports one.
#[must_use]
pub fn internal_ip(node: &Node) -> Option<Ipv4Addr> {
    node.status
        .as_ref()?
        .addresses
        .iter()
        .flatten()
        .filter(|a| a.type_ == "InternalIP")
        .find_map(|a| a.address.parse().ok())
}

/// One route per other node: its pod CIDR via its `InternalIP`. Nodes without either are
/// skipped until they have both.
#[must_use]
pub fn desired<'a>(
    own_name: &str,
    nodes: impl IntoIterator<Item = &'a Node>,
) -> BTreeMap<Ipv4Net, Ipv4Addr> {
    nodes
        .into_iter()
        .filter(|n| n.metadata.name.as_deref() != Some(own_name))
        .filter_map(|n| Some((pod_cidr(n)?, internal_ip(n)?)))
        .collect()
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
    pub dst: Ipv4Net,
    /// Gateway, for native routes.
    pub via: Option<Ipv4Addr>,
    /// Tunnel destination, for routes into the overlay.
    pub tunnel: Option<Ipv4Addr>,
    /// Whether it is the `unreachable` route for the node's own CIDR.
    pub unreachable: bool,
}

/// What to change so the kernel matches `desired`, natively or into the overlay, plus an
/// `unreachable` route for the node's own CIDR: packets for an address no local pod holds are
/// dropped instead of leaving through the default route.
#[must_use]
pub fn plan(
    current: &[Owned],
    own: Ipv4Net,
    desired: &BTreeMap<Ipv4Net, Ipv4Addr>,
    overlay: bool,
) -> (Vec<Owned>, Vec<Owned>) {
    let mut wanted: Vec<Owned> = desired
        .iter()
        .map(|(&dst, &node)| Owned {
            dst,
            via: (!overlay).then_some(node),
            tunnel: overlay.then_some(node),
            unreachable: false,
        })
        .collect();
    wanted.push(Owned {
        dst: own,
        via: None,
        tunnel: None,
        unreachable: true,
    });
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

/// Makes the kernel's routes with protocol [`ROUTE_PROTO_NODE`] match the plan: into the
/// overlay with `tunnel`, natively without.
///
/// # Errors
///
/// Returns the first netlink error.
pub async fn reconcile(
    handle: &Handle,
    own: Ipv4Net,
    desired: &BTreeMap<Ipv4Net, Ipv4Addr>,
    tunnel: Option<&Tunnel>,
) -> Result<(usize, usize), rtnetlink::Error> {
    let current: Vec<RouteMessage> = owned_routes(handle).await?;
    let parsed: Vec<Owned> = current.iter().filter_map(owned).collect();
    let (add, remove) = plan(&parsed, own, desired, tunnel.is_some());
    for route in &remove {
        // Delete what the kernel holds, which may lack attributes `message` would add.
        let held = current
            .iter()
            .find(|r| owned(r).as_ref() == Some(route))
            .cloned()
            .unwrap_or_else(|| message(route, tunnel));
        handle.route().del(held).execute().await?;
    }
    for route in &add {
        handle
            .route()
            .add(message(route, tunnel))
            .replace()
            .execute()
            .await?;
    }
    Ok((add.len(), remove.len()))
}

async fn owned_routes(handle: &Handle) -> Result<Vec<RouteMessage>, rtnetlink::Error> {
    let all: Vec<RouteMessage> = handle
        .route()
        .get(RouteMessageBuilder::<Ipv4Addr>::new().build())
        .execute()
        .try_collect()
        .await?;
    Ok(all
        .into_iter()
        .filter(|r| {
            r.header.table == MAIN_TABLE
                && r.header.protocol == RouteProtocol::Other(ROUTE_PROTO_NODE)
        })
        .collect())
}

fn owned(route: &RouteMessage) -> Option<Owned> {
    let mut dst = Ipv4Addr::UNSPECIFIED;
    let mut via = None;
    let mut tunnel = None;
    for attr in &route.attributes {
        match attr {
            RouteAttribute::Destination(RouteAddress::Inet(a)) => dst = *a,
            RouteAttribute::Gateway(RouteAddress::Inet(a)) => via = Some(*a),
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
    Some(Owned {
        dst: Ipv4Net::new(dst, route.header.destination_prefix_length).ok()?,
        via,
        tunnel,
        unreachable: route.header.kind == RouteType::Unreachable,
    })
}

/// The route as the kernel wants it. A route into the overlay names the device, the node's
/// address as outer source, the peer as tunnel destination and the device's address as
/// preferred source for the node's own packets.
fn message(route: &Owned, overlay: Option<&Tunnel>) -> RouteMessage {
    let mut builder = RouteMessageBuilder::<Ipv4Addr>::new()
        .destination_prefix(route.dst.addr(), route.dst.prefix_len())
        .protocol(RouteProtocol::Other(ROUTE_PROTO_NODE));
    if route.unreachable {
        builder = builder.kind(RouteType::Unreachable);
    }
    if let Some(via) = route.via {
        builder = builder.gateway(via);
    }
    if let (Some(peer), Some(tunnel)) = (route.tunnel, overlay) {
        builder = builder
            .output_interface(tunnel.index)
            .scope(RouteScope::Link)
            .pref_source(tunnel.address)
            .encap_ip(vec![
                RouteIpTunnel::Id(overlay::VNI),
                RouteIpTunnel::Destination(peer),
                RouteIpTunnel::Source(tunnel.local),
                RouteIpTunnel::Ttl(overlay::TTL),
            ]);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{NodeAddress, NodeSpec, NodeStatus};
    use kube::api::ObjectMeta;

    fn node(name: &str, cidr: Option<&str>, ip: Option<&str>) -> Node {
        Node {
            metadata: ObjectMeta {
                name: Some(name.into()),
                ..ObjectMeta::default()
            },
            spec: Some(NodeSpec {
                pod_cidr: cidr.map(Into::into),
                pod_cidrs: cidr.map(|c| vec![c.into()]),
                ..NodeSpec::default()
            }),
            status: Some(NodeStatus {
                addresses: ip.map(|ip| {
                    vec![
                        NodeAddress {
                            type_: "Hostname".into(),
                            address: name.into(),
                        },
                        NodeAddress {
                            type_: "InternalIP".into(),
                            address: ip.into(),
                        },
                    ]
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
        let routes = desired("self", &nodes);
        assert_eq!(
            routes,
            BTreeMap::from([(
                "10.244.1.0/24".parse().unwrap(),
                "172.18.0.3".parse().unwrap()
            )])
        );
        // A node without a pod CIDR yet may already send into the overlay.
        assert_eq!(
            peers("self", &nodes),
            [Ipv4Addr::new(172, 18, 0, 3), Ipv4Addr::new(172, 18, 0, 4)]
        );
    }

    #[test]
    fn plan_adds_missing_and_removes_stale_routes() {
        let own: Ipv4Net = "10.244.0.0/24".parse().unwrap();
        let keep = native("10.244.1.0/24", "172.18.0.3");
        let stale = native("10.244.9.0/24", "172.18.0.9");
        let moved = native("10.244.2.0/24", "172.18.0.99");
        let desired = BTreeMap::from([
            (keep.dst, keep.via.unwrap()),
            (
                "10.244.2.0/24".parse().unwrap(),
                "172.18.0.4".parse().unwrap(),
            ),
        ]);
        let (add, remove) = plan(
            &[keep.clone(), stale.clone(), moved.clone()],
            own,
            &desired,
            false,
        );
        assert_eq!(remove, vec![stale, moved]);
        assert_eq!(add.len(), 2);
        assert!(add.iter().any(|r| r.unreachable && r.dst == own));
        assert!(
            add.iter()
                .any(|r| r.via == Some("172.18.0.4".parse().unwrap()))
        );
    }

    #[test]
    fn plan_is_empty_when_in_sync() {
        let own: Ipv4Net = "10.244.0.0/24".parse().unwrap();
        let current = [unreachable(own)];
        let (add, remove) = plan(&current, own, &BTreeMap::new(), false);
        assert!(add.is_empty() && remove.is_empty());
        let (add, remove) = plan(&current, own, &BTreeMap::new(), true);
        assert!(add.is_empty() && remove.is_empty());
    }

    fn native(dst: &str, via: &str) -> Owned {
        Owned {
            dst: dst.parse().unwrap(),
            via: Some(via.parse().unwrap()),
            tunnel: None,
            unreachable: false,
        }
    }

    fn overlay_route(dst: &str, peer: &str) -> Owned {
        Owned {
            dst: dst.parse().unwrap(),
            via: None,
            tunnel: Some(peer.parse().unwrap()),
            unreachable: false,
        }
    }

    fn unreachable(own: Ipv4Net) -> Owned {
        Owned {
            dst: own,
            via: None,
            tunnel: None,
            unreachable: true,
        }
    }

    #[test]
    fn overlay_routes_are_planned_per_node() {
        let own: Ipv4Net = "10.244.0.0/24".parse().unwrap();
        let desired = BTreeMap::from([
            (
                "10.244.1.0/24".parse().unwrap(),
                "172.18.0.3".parse().unwrap(),
            ),
            (
                "10.244.2.0/24".parse().unwrap(),
                "192.168.7.4".parse().unwrap(),
            ),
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
            unreachable(own),
        ];
        let (add, remove) = plan(&current, own, &desired, true);
        assert_eq!(add, vec![overlay_route("10.244.1.0/24", "172.18.0.3")]);
        assert_eq!(remove, vec![was_native, moved, gone]);
        // Back to native: every overlay route goes.
        let (add, remove) = plan(&[kept.clone(), unreachable(own)], own, &desired, false);
        assert_eq!(
            add,
            vec![
                native("10.244.1.0/24", "172.18.0.3"),
                native("10.244.2.0/24", "192.168.7.4")
            ]
        );
        assert_eq!(remove, vec![kept]);
    }

    #[test]
    fn overlay_routes_carry_the_tunnel_and_read_back() {
        use rtnetlink::packet_core::{Emitable, Parseable};

        let tunnel = Tunnel {
            index: 7,
            local: "172.18.0.2".parse().unwrap(),
            address: "10.244.0.1".parse().unwrap(),
        };
        let route = overlay_route("10.244.1.0/24", "172.18.0.3");
        let built = message(&route, Some(&tunnel));
        assert!(built.attributes.contains(&RouteAttribute::Oif(7)));
        assert!(
            built
                .attributes
                .contains(&RouteAttribute::PrefSource(RouteAddress::Inet(
                    "10.244.0.1".parse().unwrap()
                )))
        );
        assert!(built.attributes.contains(&RouteAttribute::Encap(vec![
            RouteLwTunnelEncap::Ip(RouteIpTunnel::Id(1)),
            RouteLwTunnelEncap::Ip(RouteIpTunnel::Destination("172.18.0.3".parse().unwrap())),
            RouteLwTunnelEncap::Ip(RouteIpTunnel::Source("172.18.0.2".parse().unwrap())),
            RouteLwTunnelEncap::Ip(RouteIpTunnel::Ttl(64)),
        ])));
        assert_eq!(built.header.scope, RouteScope::Link);
        // As the kernel would send it back.
        let mut bytes = vec![0; built.buffer_len()];
        built.emit(&mut bytes);
        let parsed = RouteMessage::parse(bytes.as_slice()).unwrap();
        assert_eq!(owned(&parsed), Some(route));
        // A native route has neither device nor tunnel.
        let plain = native("10.244.1.0/24", "172.18.0.3");
        let built = message(&plain, Some(&tunnel));
        assert!(
            !built
                .attributes
                .iter()
                .any(|a| matches!(a, RouteAttribute::Encap(_) | RouteAttribute::Oif(_)))
        );
        assert_eq!(owned(&built), Some(plain));
    }
}
