//! What `plexus observe` shows: flows labelled with pods, filtered and rendered. Pure, so it
//! is tested without a cluster.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::IpAddr;

use clap::ValueEnum;
use plexus_api::{Direction, Endpoint, Flow, FlowEvent, PodName, Protocol, Verdict};

use crate::view::NodeAgent;

/// A protocol to filter by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ProtocolFilter {
    Tcp,
    Udp,
    Icmp,
    Icmpv6,
}

/// A verdict to filter by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum VerdictFilter {
    Forwarded,
    Dropped,
}

/// Which flows to show.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Filter {
    /// A namespace, and optionally a pod in it, at either end.
    pub(crate) namespace: Option<String>,
    /// The pod's name, with `namespace`.
    pub(crate) pod: Option<String>,
    /// The protocol.
    pub(crate) protocol: Option<ProtocolFilter>,
    /// A port at either end.
    pub(crate) port: Option<u16>,
    /// The verdict.
    pub(crate) verdict: Option<VerdictFilter>,
}

impl Filter {
    /// A filter from the command line: `NAMESPACE` or `NAMESPACE/POD`, a protocol, a port
    /// and a verdict.
    pub(crate) fn new(
        selector: Option<&str>,
        protocol: Option<ProtocolFilter>,
        port: Option<u16>,
        verdict: Option<VerdictFilter>,
    ) -> Self {
        let (namespace, pod) = match selector.map(|s| s.split_once('/').unwrap_or((s, ""))) {
            Some((namespace, pod)) => (
                Some(namespace.to_string()),
                (!pod.is_empty()).then(|| pod.to_string()),
            ),
            None => (None, None),
        };
        Self {
            namespace,
            pod,
            protocol,
            port,
            verdict,
        }
    }

    /// Whether the flow passes every part of the filter.
    pub(crate) fn matches(&self, flow: &Flow) -> bool {
        let selected = |end: &Endpoint| {
            end.pod.as_ref().is_some_and(|p| {
                self.namespace.as_ref().is_none_or(|ns| &p.namespace == ns)
                    && self.pod.as_ref().is_none_or(|name| &p.name == name)
            })
        };
        let pods =
            self.namespace.is_none() || selected(&flow.source) || selected(&flow.destination);
        let protocol = self.protocol.is_none_or(|p| {
            flow.protocol
                == match p {
                    ProtocolFilter::Tcp => Protocol::Tcp,
                    ProtocolFilter::Udp => Protocol::Udp,
                    ProtocolFilter::Icmp => Protocol::Icmp,
                    ProtocolFilter::Icmpv6 => Protocol::Icmpv6,
                }
        });
        let port = self
            .port
            .is_none_or(|port| flow.source.port == port || flow.destination.port == port);
        let verdict = self.verdict.is_none_or(|v| {
            flow.verdict
                == match v {
                    VerdictFilter::Forwarded => Verdict::Forwarded,
                    VerdictFilter::Dropped => Verdict::Dropped,
                }
        });
        pods && protocol && port && verdict
    }
}

/// Every pod address the agents reported, of both families, with its pod.
pub(crate) fn pods(nodes: &[NodeAgent]) -> HashMap<IpAddr, PodName> {
    nodes
        .iter()
        .filter_map(NodeAgent::inventory)
        .flat_map(|i| &i.leases)
        .filter(|lease| !lease.pod.name.is_empty())
        .flat_map(|lease| {
            let name = PodName {
                namespace: lease.pod.namespace.clone(),
                name: lease.pod.name.clone(),
            };
            let ip6 = lease.ip6.map(|ip6| (IpAddr::V6(ip6), name.clone()));
            std::iter::once((IpAddr::V4(lease.ip), name)).chain(ip6)
        })
        .collect()
}

/// Names the ends of `flow` that its agent left unnamed, from `pods`.
pub(crate) fn label(flow: &mut Flow, pods: &HashMap<IpAddr, PodName>) {
    for end in [&mut flow.source, &mut flow.destination] {
        if end.pod.is_none() {
            end.pod = pods.get(&end.ip).cloned();
        }
    }
}

/// `ns/pod:port`, or `ip:port` for addresses without a pod, an IPv6 address in brackets
/// (`[fd00::5]:8080`); no port for protocols without.
pub(crate) fn endpoint(end: &Endpoint) -> String {
    let name = match (&end.pod, end.ip) {
        (Some(pod), _) => pod.to_string(),
        (None, IpAddr::V6(ip)) if end.port != 0 => format!("[{ip}]"),
        (None, ip) => ip.to_string(),
    };
    if end.port == 0 {
        name
    } else {
        format!("{name}:{}", end.port)
    }
}

/// What happened: TCP flags, an ICMP or ICMPv6 message or `new`, with the counts for TCP state
/// changes.
pub(crate) fn event(flow: &Flow) -> String {
    let mut text = match (&flow.tcp_flags, flow.icmp) {
        (Some(flags), _) => flags.clone(),
        (None, Some((kind, code))) if flow.protocol == Protocol::Icmpv6 => match (kind, code) {
            (129, _) => "echo reply".into(),
            (128, _) => "echo request".into(),
            (1, code) => format!("unreachable (code {code})"),
            (2, _) => "packet too big".into(),
            (3, _) => "time exceeded".into(),
            (kind, code) => format!("type {kind} code {code}"),
        },
        (None, Some((kind, code))) => match (kind, code) {
            (0, _) => "echo reply".into(),
            (8, _) => "echo request".into(),
            (3, code) => format!("unreachable (code {code})"),
            (11, _) => "time exceeded".into(),
            (kind, code) => format!("type {kind} code {code}"),
        },
        (None, None) => "new".into(),
    };
    if flow.event == FlowEvent::Flags {
        let _ = write!(text, " ({} packets, {} bytes)", flow.packets, flow.bytes);
    }
    text
}

/// `HH:MM:SS.mmm` in UTC.
pub(crate) fn time(time_ms: u64) -> String {
    let seconds = time_ms / 1000 % 86_400;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        time_ms % 1000
    )
}

/// The table's header.
pub(crate) const HEADER: [&str; 8] = [
    "TIME (UTC)",
    "NODE",
    "DIRECTION",
    "SOURCE",
    "DESTINATION",
    "PROTO",
    "VERDICT",
    "EVENT",
];

/// One flow as table cells, in [`HEADER`]'s order.
pub(crate) fn cells(flow: &Flow) -> Vec<String> {
    vec![
        time(flow.time_ms),
        flow.node.clone(),
        match flow.direction {
            Direction::Egress => "egress".into(),
            Direction::Ingress => "ingress".into(),
        },
        endpoint(&flow.source),
        endpoint(&flow.destination),
        flow.protocol.to_string(),
        match flow.verdict {
            Verdict::Forwarded => "forwarded".into(),
            Verdict::Dropped => "dropped".into(),
        },
        event(flow),
    ]
}

/// One line with each cell padded to its width, for flows printed as they arrive.
pub(crate) fn line(cells: &[String], widths: &[usize]) -> String {
    let mut text = String::new();
    for (i, cell) in cells.iter().enumerate() {
        match widths.get(i) {
            Some(width) if i + 1 < cells.len() => {
                let _ = write!(text, "{cell:<width$}  ");
            }
            _ => text.push_str(cell),
        }
    }
    text.trim_end().to_string()
}

/// Column widths for following: wide enough for the header, the nodes and typical endpoints.
pub(crate) fn widths(nodes: &[NodeAgent]) -> Vec<usize> {
    let node = nodes.iter().map(|n| n.node.len()).max().unwrap_or(0);
    vec![12, node.max(4), 9, 36, 36, 5, 9, 5]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow<A: Into<IpAddr>>(
        source: (&str, A, u16),
        destination: (&str, A, u16),
        protocol: Protocol,
    ) -> Flow {
        let end = |(pod, ip, port): (&str, A, u16)| Endpoint {
            ip: ip.into(),
            port,
            pod: pod.split_once('/').map(|(namespace, name)| PodName {
                namespace: namespace.into(),
                name: name.into(),
            }),
        };
        Flow {
            time_ms: 1_765_807_331_084,
            node: "a".into(),
            interface: "plx0".into(),
            direction: Direction::Egress,
            event: FlowEvent::New,
            protocol,
            source: end(source),
            destination: end(destination),
            tcp_flags: (protocol == Protocol::Tcp).then(|| "SYN".into()),
            icmp: match protocol {
                Protocol::Icmp => Some((8, 0)),
                Protocol::Icmpv6 => Some((128, 0)),
                _ => None,
            },
            packets: 1,
            bytes: 74,
            verdict: Verdict::Forwarded,
        }
    }

    #[test]
    fn filters_select_flows_by_pod_protocol_port_and_verdict() {
        let web = flow(
            ("web/client", [10, 244, 1, 2], 40000),
            ("db/server", [10, 244, 2, 2], 5432),
            Protocol::Tcp,
        );
        let dns = flow(
            ("web/client", [10, 244, 1, 2], 50000),
            ("", [10, 96, 0, 10], 53),
            Protocol::Udp,
        );
        let ping = flow(
            ("other/x", [10, 244, 3, 2], 0),
            ("", [8, 8, 8, 8], 0),
            Protocol::Icmp,
        );
        let all = [&web, &dns, &ping];
        let shown = |filter: &Filter| all.iter().filter(|f| filter.matches(f)).count();
        assert_eq!(shown(&Filter::default()), 3);
        assert_eq!(shown(&Filter::new(Some("web"), None, None, None)), 2);
        assert_eq!(
            shown(&Filter::new(Some("db"), None, None, None)),
            1,
            "the destination's namespace counts"
        );
        assert_eq!(shown(&Filter::new(Some("web/client"), None, None, None)), 2);
        assert_eq!(shown(&Filter::new(Some("web/server"), None, None, None)), 0);
        assert_eq!(
            shown(&Filter::new(
                Some("web/client"),
                Some(ProtocolFilter::Tcp),
                None,
                None
            )),
            1
        );
        assert_eq!(
            shown(&Filter::new(
                Some("web/client"),
                Some(ProtocolFilter::Tcp),
                Some(5432),
                None
            )),
            1
        );
        assert_eq!(
            shown(&Filter::new(
                Some("web/client"),
                Some(ProtocolFilter::Tcp),
                Some(53),
                None
            )),
            0
        );
        assert_eq!(shown(&Filter::new(None, None, Some(53), None)), 1);
        assert_eq!(
            shown(&Filter::new(None, Some(ProtocolFilter::Icmp), None, None)),
            1
        );
        assert_eq!(
            Filter::new(Some("web/client"), None, None, None)
                .pod
                .as_deref(),
            Some("client")
        );
        let mut refused = web.clone();
        refused.verdict = Verdict::Dropped;
        let all = [&web, &dns, &refused];
        let shown = |filter: &Filter| all.iter().filter(|f| filter.matches(f)).count();
        let verdict = |v| Filter::new(None, None, None, Some(v));
        assert_eq!(shown(&verdict(VerdictFilter::Dropped)), 1);
        assert_eq!(shown(&verdict(VerdictFilter::Forwarded)), 2);
        assert_eq!(
            shown(&Filter::new(
                Some("web/client"),
                Some(ProtocolFilter::Tcp),
                Some(5432),
                Some(VerdictFilter::Dropped)
            )),
            1
        );
    }

    #[test]
    fn flows_are_labelled_and_rendered() {
        let nodes = crate::view::tests::cluster();
        let pods = pods(&nodes);
        let mut f = flow(
            ("", [10, 244, 1, 2], 40000),
            ("", [10, 244, 2, 2], 8080),
            Protocol::Tcp,
        );
        label(&mut f, &pods);
        assert_eq!(endpoint(&f.source), "web/a-pod:40000");
        assert_eq!(endpoint(&f.destination), "db/c-pod:8080");
        let cells = cells(&f);
        assert_eq!(cells[0], "14:02:11.084");
        assert_eq!(cells[2], "egress");
        assert_eq!(cells[5], "TCP");
        assert_eq!(cells[6], "forwarded");
        assert_eq!(cells[7], "SYN");
        f.event = FlowEvent::Flags;
        f.tcp_flags = Some("FIN,ACK".into());
        f.packets = 6;
        f.bytes = 518;
        assert_eq!(event(&f), "FIN,ACK (6 packets, 518 bytes)");
        let ping = flow(
            ("", [10, 244, 3, 2], 0),
            ("", [8, 8, 8, 8], 0),
            Protocol::Icmp,
        );
        assert_eq!(endpoint(&ping.destination), "8.8.8.8");
        assert_eq!(event(&ping), "echo request");
        assert_eq!(super::cells(&ping)[5], "ICMP");
        let six = |text: &str| text.parse::<std::net::Ipv6Addr>().unwrap();
        let mut f6 = flow(
            ("", six("fd00:10:244::3"), 40000),
            ("", six("fd00:10:244:1::5"), 8080),
            Protocol::Tcp,
        );
        assert_eq!(endpoint(&f6.destination), "[fd00:10:244:1::5]:8080");
        let mut nodes6 = crate::view::tests::cluster();
        if let crate::view::Agent::Ready(inventory) = &mut nodes6[0].agent {
            for lease in &mut inventory.leases {
                if lease.pod.name == "a-pod" {
                    lease.ip6 = Some(six("fd00:10:244::3"));
                }
            }
        }
        label(&mut f6, &super::pods(&nodes6));
        assert_eq!(
            endpoint(&f6.source),
            "web/a-pod:40000",
            "a pod is named by its IPv6 address too"
        );
        let ping6 = flow(
            ("", six("fd00:10:244::3"), 0),
            ("", six("fd00:10:244:1::5"), 0),
            Protocol::Icmpv6,
        );
        assert_eq!(endpoint(&ping6.destination), "fd00:10:244:1::5");
        assert_eq!(event(&ping6), "echo request");
        assert_eq!(super::cells(&ping6)[5], "ICMPv6");
        let all = [&f6, &ping6, &ping];
        let selected: Vec<Protocol> = all
            .iter()
            .filter(|f| Filter::new(None, Some(ProtocolFilter::Icmpv6), None, None).matches(f))
            .map(|f| f.protocol)
            .collect();
        assert_eq!(selected, vec![Protocol::Icmpv6]);
        assert_eq!(
            line(&["a".into(), "b".into(), "c".into()], &[3, 1, 1]),
            "a    b  c"
        );
    }
}
