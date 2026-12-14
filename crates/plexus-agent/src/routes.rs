//! Routes to the other nodes' pod CIDRs ("native routing"): every node reaches a remote pod
//! by sending the packet to the node that owns the pod's CIDR, without encapsulation.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use futures::TryStreamExt;
use ipnet::Ipv4Net;
use k8s_openapi::api::core::v1::Node;
use plexus_api::ROUTE_PROTO_NODE;
use rtnetlink::packet_route::route::{
    RouteAddress, RouteAttribute, RouteMessage, RouteProtocol, RouteType,
};
use rtnetlink::{Handle, RouteMessageBuilder};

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

/// A route the agent owns, as found in the kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    /// Destination.
    pub dst: Ipv4Net,
    /// Gateway, for unicast routes.
    pub via: Option<Ipv4Addr>,
    /// Whether it is the `unreachable` route for the node's own CIDR.
    pub unreachable: bool,
}

/// What to change so the kernel matches `desired`, plus an `unreachable` route for the
/// node's own CIDR: packets for an address no local pod holds are dropped instead of leaving
/// through the default route.
#[must_use]
pub fn plan(
    current: &[Owned],
    own: Ipv4Net,
    desired: &BTreeMap<Ipv4Net, Ipv4Addr>,
) -> (Vec<Owned>, Vec<Owned>) {
    let mut wanted: Vec<Owned> = desired
        .iter()
        .map(|(&dst, &via)| Owned {
            dst,
            via: Some(via),
            unreachable: false,
        })
        .collect();
    wanted.push(Owned {
        dst: own,
        via: None,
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

/// Makes the kernel's routes with protocol [`ROUTE_PROTO_NODE`] match the plan.
///
/// # Errors
///
/// Returns the first netlink error.
pub async fn reconcile(
    handle: &Handle,
    own: Ipv4Net,
    desired: &BTreeMap<Ipv4Net, Ipv4Addr>,
) -> Result<(usize, usize), rtnetlink::Error> {
    let current: Vec<Owned> = owned_routes(handle)
        .await?
        .iter()
        .filter_map(owned)
        .collect();
    let (add, remove) = plan(&current, own, desired);
    for route in &remove {
        handle.route().del(message(route)).execute().await?;
    }
    for route in &add {
        handle
            .route()
            .add(message(route))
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
    for attr in &route.attributes {
        match attr {
            RouteAttribute::Destination(RouteAddress::Inet(a)) => dst = *a,
            RouteAttribute::Gateway(RouteAddress::Inet(a)) => via = Some(*a),
            _ => {}
        }
    }
    Some(Owned {
        dst: Ipv4Net::new(dst, route.header.destination_prefix_length).ok()?,
        via,
        unreachable: route.header.kind == RouteType::Unreachable,
    })
}

fn message(route: &Owned) -> RouteMessage {
    let mut builder = RouteMessageBuilder::<Ipv4Addr>::new()
        .destination_prefix(route.dst.addr(), route.dst.prefix_len())
        .protocol(RouteProtocol::Other(ROUTE_PROTO_NODE));
    if route.unreachable {
        builder = builder.kind(RouteType::Unreachable);
    }
    if let Some(via) = route.via {
        builder = builder.gateway(via);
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
    }

    #[test]
    fn plan_adds_missing_and_removes_stale_routes() {
        let own: Ipv4Net = "10.244.0.0/24".parse().unwrap();
        let keep = Owned {
            dst: "10.244.1.0/24".parse().unwrap(),
            via: Some("172.18.0.3".parse().unwrap()),
            unreachable: false,
        };
        let stale = Owned {
            dst: "10.244.9.0/24".parse().unwrap(),
            via: Some("172.18.0.9".parse().unwrap()),
            unreachable: false,
        };
        let moved = Owned {
            dst: "10.244.2.0/24".parse().unwrap(),
            via: Some("172.18.0.99".parse().unwrap()),
            unreachable: false,
        };
        let desired = BTreeMap::from([
            (keep.dst, keep.via.unwrap()),
            (
                "10.244.2.0/24".parse().unwrap(),
                "172.18.0.4".parse().unwrap(),
            ),
        ]);
        let (add, remove) = plan(&[keep.clone(), stale.clone(), moved.clone()], own, &desired);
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
        let current = [Owned {
            dst: own,
            via: None,
            unreachable: true,
        }];
        let (add, remove) = plan(&current, own, &BTreeMap::new());
        assert!(add.is_empty() && remove.is_empty());
    }
}
