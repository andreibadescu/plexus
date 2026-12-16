//! What the CLI shows, built from what it gathered. Pure, so it is tested without a cluster.

use std::fmt::Write as _;

use plexus_api::{Inventory, Names};
use serde::Serialize;

/// The state of a node's agent as the CLI sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Agent {
    /// Running, ready, and it answered.
    Ready(Box<Inventory>),
    /// Its pod exists but is not ready (the reason).
    NotReady(String),
    /// Ready, but asking it failed (the error).
    Unreachable(String),
    /// No agent pod on the node.
    Missing,
}

/// One node and its agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeAgent {
    /// The node's name.
    pub(crate) node: String,
    /// The pod CIDRs Kubernetes assigned to the node, comma-separated, if any.
    pub(crate) pod_cidr: Option<String>,
    /// Its agent.
    pub(crate) agent: Agent,
    /// The agent's pod, when it is ready.
    pub(crate) agent_pod: Option<String>,
}

impl NodeAgent {
    pub(crate) fn inventory(&self) -> Option<&Inventory> {
        match &self.agent {
            Agent::Ready(inventory) => Some(inventory),
            _ => None,
        }
    }

    /// Whether the node is fully served: agent ready and its routes synced successfully.
    #[must_use]
    pub(crate) fn healthy(&self) -> bool {
        self.inventory()
            .and_then(|i| i.last_sync)
            .is_some_and(|s| s.ok)
    }
}

/// A row of `plexus status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct StatusRow {
    /// The node.
    pub(crate) node: String,
    /// `ready`, `not ready: …`, `unreachable: …` or `missing`.
    pub(crate) agent: String,
    /// The agent's version.
    pub(crate) version: Option<String>,
    /// The node's pod CIDR, and its IPv6 pod CIDR in a dual-stack cluster, comma-separated.
    pub(crate) pod_cidr: Option<String>,
    /// Addresses held by pods.
    pub(crate) allocated: Option<usize>,
    /// Addresses the pod CIDR can hand out.
    pub(crate) capacity: Option<u32>,
    /// Routes to other nodes.
    pub(crate) routes: Option<usize>,
    /// Whether the last route sync succeeded.
    pub(crate) routes_synced: Option<bool>,
    /// Seconds since the last route sync.
    pub(crate) synced_seconds_ago: Option<u64>,
}

/// A row of `plexus endpoints`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct EndpointRow {
    /// Pod namespace.
    pub(crate) namespace: String,
    /// Pod name.
    pub(crate) pod: String,
    /// Pod address.
    pub(crate) ip: String,
    /// Pod IPv6 address, in a dual-stack cluster.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ip6: Option<String>,
    /// The node it runs on.
    pub(crate) node: String,
    /// The host side of its veth pair.
    pub(crate) interface: String,
}

/// A row of `plexus routes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct RouteRow {
    /// The node holding the route.
    pub(crate) node: String,
    /// Another node's pod CIDR.
    pub(crate) destination: String,
    /// That node's address.
    pub(crate) via: String,
    /// How the route reaches it: `native`, `geneve` or `wireguard`.
    pub(crate) routing: String,
}

/// The `plexus status` rows, one per node.
#[must_use]
pub(crate) fn status(nodes: &[NodeAgent], now: u64) -> Vec<StatusRow> {
    nodes
        .iter()
        .map(|n| {
            let inventory = n.inventory();
            StatusRow {
                node: n.node.clone(),
                agent: match &n.agent {
                    Agent::Ready(_) => "ready".into(),
                    Agent::NotReady(why) => format!("not ready: {why}"),
                    Agent::Unreachable(why) => format!("unreachable: {why}"),
                    Agent::Missing => "missing".into(),
                },
                version: inventory.map(|i| i.version.clone()),
                pod_cidr: inventory
                    .map(|i| match i.pod_cidr6 {
                        Some(cidr6) => format!("{},{cidr6}", i.pod_cidr),
                        None => i.pod_cidr.to_string(),
                    })
                    .or_else(|| n.pod_cidr.clone()),
                allocated: inventory.map(|i| i.leases.len()),
                capacity: inventory.map(|i| i.capacity),
                routes: inventory.map(|i| i.routes.len()),
                routes_synced: inventory.and_then(|i| i.last_sync).map(|s| s.ok),
                synced_seconds_ago: inventory
                    .and_then(|i| i.last_sync)
                    .map(|s| now.saturating_sub(s.at)),
            }
        })
        .collect()
}

/// The `plexus endpoints` rows, sorted by namespace and pod, optionally for one namespace.
#[must_use]
pub(crate) fn endpoints(nodes: &[NodeAgent], namespace: Option<&str>) -> Vec<EndpointRow> {
    let mut rows: Vec<EndpointRow> = nodes
        .iter()
        .filter_map(|n| n.inventory().map(|i| (n, i)))
        .flat_map(|(n, i)| {
            i.leases.iter().map(move |lease| EndpointRow {
                namespace: lease.pod.namespace.clone(),
                pod: lease.pod.name.clone(),
                ip: lease.ip.to_string(),
                ip6: lease.ip6.map(|a| a.to_string()),
                node: n.node.clone(),
                interface: Names::new(&lease.attachment).host,
            })
        })
        .filter(|row| namespace.is_none_or(|ns| row.namespace == ns))
        .collect();
    rows.sort_by(|a, b| (&a.namespace, &a.pod).cmp(&(&b.namespace, &b.pod)));
    rows
}

/// The `plexus routes` rows, sorted by node and destination.
#[must_use]
pub(crate) fn routes(nodes: &[NodeAgent]) -> Vec<RouteRow> {
    let mut rows: Vec<RouteRow> = nodes
        .iter()
        .filter_map(|n| n.inventory().map(|i| (n, i)))
        .flat_map(|(n, i)| {
            i.routes.iter().map(move |r| RouteRow {
                node: n.node.clone(),
                destination: r.dst.to_string(),
                via: r.via.to_string(),
                routing: i.routing.to_string(),
            })
        })
        .collect();
    rows.sort_by(|a, b| (&a.node, &a.destination).cmp(&(&b.node, &b.destination)));
    rows
}

/// Renders rows as an aligned text table with a header.
#[must_use]
pub(crate) fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|h| h.len()).collect();
    for row in rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    let mut out = String::new();
    let mut line = |cells: Vec<String>| {
        let mut text = String::new();
        for (i, (cell, width)) in cells.iter().zip(&widths).enumerate() {
            if i + 1 == cells.len() {
                text.push_str(cell);
            } else {
                let _ = write!(text, "{cell:<width$}  ");
            }
        }
        out.push_str(text.trim_end());
        out.push('\n');
    };
    line(header.iter().map(|h| (*h).to_string()).collect());
    for row in rows {
        line(row.clone());
    }
    out
}

/// `12s`, `5m`, `3h`: a short age.
#[must_use]
pub(crate) fn age(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        _ => format!("{}h", seconds / 3600),
    }
}

/// The status table.
#[must_use]
pub(crate) fn status_table(rows: &[StatusRow]) -> String {
    let dash = || "-".to_string();
    table(
        &[
            "NODE",
            "AGENT",
            "VERSION",
            "POD CIDR",
            "ADDRESSES",
            "ROUTES",
            "LAST SYNC",
        ],
        &rows
            .iter()
            .map(|r| {
                vec![
                    r.node.clone(),
                    r.agent.clone(),
                    r.version.clone().unwrap_or_else(dash),
                    r.pod_cidr.clone().unwrap_or_else(dash),
                    match (r.allocated, r.capacity) {
                        (Some(a), Some(c)) => format!("{a}/{c}"),
                        _ => dash(),
                    },
                    r.routes.map_or_else(dash, |n| n.to_string()),
                    match (r.routes_synced, r.synced_seconds_ago) {
                        (Some(true), Some(ago)) => format!("ok, {} ago", age(ago)),
                        (Some(false), Some(ago)) => format!("FAILED, {} ago", age(ago)),
                        _ => dash(),
                    },
                ]
            })
            .collect::<Vec<_>>(),
    )
}

/// The endpoints table, with an IPV6 column when a pod has an IPv6 address.
#[must_use]
pub(crate) fn endpoints_table(rows: &[EndpointRow]) -> String {
    let dual = rows.iter().any(|r| r.ip6.is_some());
    let mut header = vec!["NAMESPACE", "POD", "IP"];
    if dual {
        header.push("IPV6");
    }
    header.extend(["NODE", "INTERFACE"]);
    table(
        &header,
        &rows
            .iter()
            .map(|r| {
                let mut row = vec![r.namespace.clone(), r.pod.clone(), r.ip.clone()];
                if dual {
                    row.push(r.ip6.clone().unwrap_or_else(|| "-".into()));
                }
                row.extend([r.node.clone(), r.interface.clone()]);
                row
            })
            .collect::<Vec<_>>(),
    )
}

/// The routes table.
#[must_use]
pub(crate) fn routes_table(rows: &[RouteRow]) -> String {
    table(
        &["NODE", "DESTINATION", "VIA", "ROUTING"],
        &rows
            .iter()
            .map(|r| {
                vec![
                    r.node.clone(),
                    r.destination.clone(),
                    r.via.clone(),
                    r.routing.clone(),
                ]
            })
            .collect::<Vec<_>>(),
    )
}

/// A row of `plexus bgp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct BgpRow {
    /// The node speaking.
    pub(crate) node: String,
    /// The peer's address and port.
    pub(crate) peer: String,
    /// The peer's AS.
    pub(crate) asn: u32,
    /// The session's state.
    pub(crate) state: String,
    /// Seconds in that state.
    pub(crate) seconds: u64,
    /// The prefixes announced to the peer.
    pub(crate) announced: Vec<String>,
    /// Why the last session or attempt ended.
    pub(crate) last_error: Option<String>,
}

impl BgpRow {
    /// Whether the session is established.
    #[must_use]
    pub(crate) fn established(&self) -> bool {
        self.state == plexus_api::BgpState::Established.to_string()
    }
}

/// The `plexus bgp` rows, sorted by node and peer: every session of every agent that speaks
/// BGP.
#[must_use]
pub(crate) fn bgp(nodes: &[NodeAgent], now: u64) -> Vec<BgpRow> {
    let mut rows: Vec<BgpRow> = nodes
        .iter()
        .filter_map(|n| n.inventory().and_then(|i| i.bgp.as_ref()).map(|b| (n, b)))
        .flat_map(|(n, b)| {
            b.sessions.iter().map(move |s| BgpRow {
                node: n.node.clone(),
                peer: s.peer.to_string(),
                asn: s.asn,
                state: s.state.to_string(),
                seconds: now.saturating_sub(s.since),
                announced: s.announced.iter().map(ToString::to_string).collect(),
                last_error: s.last_error.clone(),
            })
        })
        .collect();
    rows.sort_by(|a, b| (&a.node, &a.peer).cmp(&(&b.node, &b.peer)));
    rows
}

/// Whether any agent speaks BGP.
#[must_use]
pub(crate) fn speaks_bgp(nodes: &[NodeAgent]) -> bool {
    nodes
        .iter()
        .any(|n| n.inventory().is_some_and(|i| i.bgp.is_some()))
}

/// How many prefixes a row of the BGP table shows; JSON shows all of them.
const SHOWN_PREFIXES: usize = 3;

/// The prefixes of a row as the table shows them: the first few and how many more.
fn shown_prefixes(announced: &[String]) -> String {
    if announced.is_empty() {
        return "-".into();
    }
    let shown = announced
        .iter()
        .take(SHOWN_PREFIXES)
        .cloned()
        .collect::<Vec<_>>()
        .join(",");
    match announced.len().saturating_sub(SHOWN_PREFIXES) {
        0 => shown,
        more => format!("{shown} +{more} more"),
    }
}

/// The BGP table, or a line saying that no agent speaks BGP or, when `speaking`, that no node
/// has a peer chosen.
#[must_use]
pub(crate) fn bgp_table(rows: &[BgpRow], speaking: bool) -> String {
    if rows.is_empty() {
        return if speaking {
            "No BGP peer is chosen for any node.\n".into()
        } else {
            "No agent speaks BGP.\n".into()
        };
    }
    let dash = || "-".to_string();
    table(
        &[
            "NODE",
            "PEER",
            "ASN",
            "STATE",
            "FOR",
            "ANNOUNCED",
            "LAST ERROR",
        ],
        &rows
            .iter()
            .map(|r| {
                vec![
                    r.node.clone(),
                    r.peer.clone(),
                    r.asn.to_string(),
                    r.state.clone(),
                    age(r.seconds),
                    shown_prefixes(&r.announced),
                    r.last_error.clone().unwrap_or_else(dash),
                ]
            })
            .collect::<Vec<_>>(),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use plexus_api::{Attachment, Lease, NodeRoute, PodRef, RouteSync};

    pub(crate) fn inventory(
        node: &str,
        cidr: &str,
        pods: &[(&str, &str, [u8; 4])],
        ok: bool,
    ) -> Inventory {
        Inventory {
            node: node.into(),
            version: "0.2.0".into(),
            pod_cidr: cidr.parse().unwrap(),
            pod_cidr6: None,
            capacity: 253,
            leases: pods
                .iter()
                .map(|(ns, name, ip)| Lease {
                    ip: (*ip).into(),
                    ip6: None,
                    attachment: Attachment {
                        container_id: format!("{ns}-{name}"),
                        ifname: "eth0".into(),
                    },
                    pod: PodRef {
                        namespace: (*ns).into(),
                        name: (*name).into(),
                        uid: String::new(),
                    },
                })
                .collect(),
            routes: vec![NodeRoute {
                dst: "10.244.9.0/24".parse().unwrap(),
                via: "172.18.0.9".parse().unwrap(),
            }],
            last_sync: Some(RouteSync { ok, at: 100 }),
            masquerade: true,
            mtu: None,
            routing: plexus_api::Routing::Native,
            bgp: None,
        }
    }

    pub(crate) fn cluster() -> Vec<NodeAgent> {
        vec![
            NodeAgent {
                node: "a".into(),
                pod_cidr: Some("10.244.1.0/24".into()),
                agent: Agent::Ready(Box::new(inventory(
                    "a",
                    "10.244.1.0/24",
                    &[
                        ("web", "b-pod", [10, 244, 1, 3]),
                        ("web", "a-pod", [10, 244, 1, 2]),
                    ],
                    true,
                ))),
                agent_pod: Some("plexus-agent-a".into()),
            },
            NodeAgent {
                node: "b".into(),
                pod_cidr: Some("10.244.2.0/24".into()),
                agent: Agent::Ready(Box::new(inventory(
                    "b",
                    "10.244.2.0/24",
                    &[("db", "c-pod", [10, 244, 2, 2])],
                    false,
                ))),
                agent_pod: Some("plexus-agent-b".into()),
            },
            NodeAgent {
                node: "c".into(),
                pod_cidr: Some("10.244.3.0/24".into()),
                agent: Agent::Missing,
                agent_pod: None,
            },
        ]
    }

    #[test]
    fn status_reports_every_node_and_its_health() {
        let nodes = cluster();
        let rows = status(&nodes, 130);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].agent, "ready");
        assert_eq!(rows[0].allocated, Some(2));
        assert_eq!(rows[0].synced_seconds_ago, Some(30));
        assert_eq!(rows[2].agent, "missing");
        assert_eq!(rows[2].pod_cidr.as_deref(), Some("10.244.3.0/24"));
        assert_eq!(
            nodes.iter().map(NodeAgent::healthy).collect::<Vec<_>>(),
            [true, false, false]
        );
        let mut unsynced = nodes[0].clone();
        if let Agent::Ready(inventory) = &mut unsynced.agent {
            inventory.last_sync = None;
        }
        assert!(
            !unsynced.healthy(),
            "an agent that never synced routes is not fully serving"
        );
        let text = status_table(&rows);
        assert!(text.starts_with("NODE  AGENT"), "{text}");
        assert!(text.contains("2/253"), "{text}");
        assert!(text.contains("FAILED, 30s ago"), "{text}");
    }

    #[test]
    fn endpoints_are_sorted_filtered_and_name_their_interface() {
        let nodes = cluster();
        let rows = endpoints(&nodes, None);
        let pods: Vec<&str> = rows.iter().map(|r| r.pod.as_str()).collect();
        assert_eq!(pods, ["c-pod", "a-pod", "b-pod"]);
        assert!(
            rows.iter()
                .all(|r| r.interface.starts_with("plx") && r.interface.len() == 15)
        );
        assert_eq!(endpoints(&nodes, Some("db")).len(), 1);
        assert_eq!(rows[1].node, "a");
    }

    #[test]
    fn routes_list_each_nodes_routes() {
        let mut nodes = cluster();
        if let Agent::Ready(inventory) = &mut nodes[1].agent {
            inventory.routing = plexus_api::Routing::Geneve;
        }
        let rows = routes(&nodes);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].node, "a");
        assert_eq!(rows[0].destination, "10.244.9.0/24");
        assert_eq!(
            rows.iter().map(|r| r.routing.as_str()).collect::<Vec<_>>(),
            ["native", "geneve"]
        );
        let text = routes_table(&rows);
        assert!(
            text.starts_with("NODE  DESTINATION    VIA         ROUTING\n"),
            "{text}"
        );
        assert!(text.contains("172.18.0.9  geneve"), "{text}");
    }

    #[test]
    fn dual_stack_nodes_show_both_families() {
        let mut nodes = cluster();
        if let Agent::Ready(inventory) = &mut nodes[0].agent {
            inventory.pod_cidr6 = Some("fd00:10:244:1::/64".parse().unwrap());
            inventory.leases[0].ip6 = Some("fd00:10:244:1::3".parse().unwrap());
            inventory.routes.push(NodeRoute {
                dst: "fd00:10:244:9::/64".parse().unwrap(),
                via: "fc00::9".parse().unwrap(),
            });
        }
        let rows = status(&nodes, 130);
        assert_eq!(
            rows[0].pod_cidr.as_deref(),
            Some("10.244.1.0/24,fd00:10:244:1::/64")
        );
        assert_eq!(rows[1].pod_cidr.as_deref(), Some("10.244.2.0/24"));
        assert!(status_table(&rows).contains("10.244.1.0/24,fd00:10:244:1::/64  2/253"));
        let rows = endpoints(&nodes, None);
        let b = rows.iter().find(|r| r.pod == "b-pod").unwrap();
        assert_eq!(b.ip6.as_deref(), Some("fd00:10:244:1::3"));
        let json = serde_json::to_value(&rows).unwrap();
        assert_eq!(json[2]["ip6"], "fd00:10:244:1::3");
        assert!(json[1].get("ip6").is_none(), "{json}");
        let text = endpoints_table(&rows);
        assert!(
            text.starts_with("NAMESPACE  POD    IP          IPV6"),
            "{text}"
        );
        assert!(text.contains("10.244.1.3  fd00:10:244:1::3  a"), "{text}");
        assert!(text.contains("10.244.1.2  -                 a"), "{text}");
        // Single stack, no IPV6 column.
        assert!(!endpoints_table(&endpoints(&cluster(), None)).contains("IPV6"));
        let rows = routes(&nodes);
        assert!(
            rows.iter().any(|r| r.node == "a"
                && r.destination == "fd00:10:244:9::/64"
                && r.via == "fc00::9")
        );
    }

    #[test]
    fn tables_align_columns() {
        let text = table(&["A", "LONG"], &[vec!["xxxx".into(), "y".into()]]);
        assert_eq!(text, "A     LONG\nxxxx  y\n");
        assert_eq!(age(5), "5s");
        assert_eq!(age(125), "2m");
        assert_eq!(age(7300), "2h");
    }

    #[test]
    fn bgp_lists_each_nodes_sessions() {
        let mut nodes = cluster();
        // No agent speaks BGP, or predates it.
        assert_eq!(bgp(&nodes, 100), Vec::new());
        assert!(!speaks_bgp(&nodes));
        assert_eq!(bgp_table(&[], false), "No agent speaks BGP.\n");
        let session = |state, announced: &[&str], error: Option<&str>| plexus_api::BgpSession {
            peer: "172.18.0.9:179".parse().unwrap(),
            asn: 64512,
            state,
            since: 40,
            announced: announced.iter().map(|a| a.parse().unwrap()).collect(),
            last_error: error.map(Into::into),
        };
        for (n, cidr) in nodes.iter_mut().zip(["10.244.1.0/24", "10.244.2.0/24"]) {
            if let Agent::Ready(inventory) = &mut n.agent {
                inventory.bgp = Some(plexus_api::Bgp {
                    asn: 64513,
                    router_id: "172.18.0.2".parse().unwrap(),
                    sessions: vec![session(plexus_api::BgpState::Established, &[cidr], None)],
                });
            }
        }
        let rows = bgp(&nodes, 100);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(BgpRow::established));
        assert_eq!(rows[0].announced, ["10.244.1.0/24"]);
        assert_eq!(rows[0].seconds, 60);
        let text = bgp_table(&rows, true);
        assert!(
            text.starts_with(
                "NODE  PEER            ASN    STATE        FOR  ANNOUNCED      LAST ERROR\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("a     172.18.0.9:179  64512  established  1m   10.244.1.0/24  -\n"),
            "{text}"
        );
        if let Agent::Ready(inventory) = &mut nodes[1].agent
            && let Some(b) = &mut inventory.bgp
        {
            b.sessions[0] = session(
                plexus_api::BgpState::Connect,
                &[],
                Some("received NOTIFICATION 2/2 OPEN message error: bad peer AS"),
            );
        }
        let rows = bgp(&nodes, 100);
        assert!(!rows[1].established());
        let text = bgp_table(&rows, true);
        assert!(
            text.contains("connect      1m   -              received NOTIFICATION 2/2"),
            "{text}"
        );
    }

    #[test]
    fn long_announcements_are_shortened_in_the_table() {
        let mut nodes = cluster();
        let announced = [
            "10.244.1.0/24",
            "198.51.100.80/32",
            "198.51.100.81/32",
            "198.51.100.82/32",
            "198.51.100.83/32",
            "198.51.100.84/32",
        ]
        .iter()
        .map(|a| a.parse().unwrap())
        .collect::<Vec<_>>();
        if let Agent::Ready(inventory) = &mut nodes[0].agent {
            inventory.bgp = Some(plexus_api::Bgp {
                asn: 64513,
                router_id: "172.18.0.2".parse().unwrap(),
                sessions: vec![plexus_api::BgpSession {
                    peer: "172.18.0.9:179".parse().unwrap(),
                    asn: 64512,
                    state: plexus_api::BgpState::Established,
                    since: 40,
                    announced,
                    last_error: None,
                }],
            });
        }
        let rows = bgp(&nodes, 100);
        assert_eq!(rows[0].announced.len(), 6, "JSON lists every prefix");
        let json = serde_json::to_value(&rows).unwrap();
        assert_eq!(json[0]["announced"].as_array().unwrap().len(), 6);
        let text = bgp_table(&rows, speaks_bgp(&nodes));
        assert!(
            text.contains(
                "established  1m   10.244.1.0/24,198.51.100.80/32,198.51.100.81/32 +3 more  -\n"
            ),
            "{text}"
        );
        // Agents speak BGP, but no node has a peer chosen.
        if let Agent::Ready(inventory) = &mut nodes[0].agent
            && let Some(b) = &mut inventory.bgp
        {
            b.sessions.clear();
        }
        let rows = bgp(&nodes, 100);
        assert!(rows.is_empty() && speaks_bgp(&nodes));
        assert_eq!(
            bgp_table(&rows, speaks_bgp(&nodes)),
            "No BGP peer is chosen for any node.\n"
        );
    }
}
