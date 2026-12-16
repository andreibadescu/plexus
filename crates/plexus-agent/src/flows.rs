//! Flows, from the kernel's events to what followers receive: decoding the events the eBPF
//! programs write (`bpf/datapath.bpf.c`), labelling addresses with pods, and the recent flows
//! with their followers. Pure, so it is tested without a kernel.

use std::collections::{HashMap, VecDeque};
use std::hash::BuildHasher;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};

use plexus_api::{Direction, Endpoint, Flow, FlowEvent, PodName, Protocol, Verdict};
use tokio::sync::broadcast;

/// The size of `struct flow_event` in `bpf/datapath.bpf.c`.
pub const EVENT_SIZE: usize = 64;

/// How many recent flows each agent keeps for `plexus observe`.
pub const RECENT: usize = 1024;

/// How many flows a follower may fall behind before it loses some.
const FOLLOW_BUFFER: usize = 4096;

/// One event as the kernel wrote it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawEvent {
    /// The interface it crossed.
    pub ifindex: u32,
    /// Source address.
    pub saddr: IpAddr,
    /// Destination address.
    pub daddr: IpAddr,
    /// Source port, 0 without ports.
    pub sport: u16,
    /// Destination port, 0 without ports.
    pub dport: u16,
    /// Packets so far.
    pub packets: u64,
    /// Bytes so far.
    pub bytes: u64,
    /// IP protocol number.
    pub protocol: u8,
    /// 0: the pod sent it; 1: the pod received it.
    pub direction: u8,
    /// 1: a new flow; 2: a TCP SYN, FIN or RST not reported before.
    pub kind: u8,
    /// The packet's TCP flags.
    pub tcp_flags: u8,
    /// The packet's ICMP type.
    pub icmp_type: u8,
    /// The packet's ICMP code.
    pub icmp_code: u8,
    /// 0: forwarded; 1: dropped by a network policy.
    pub verdict: u8,
}

/// Decodes one event, laid out as `struct flow_event` in native byte order with addresses in
/// network order: 16 bytes each, of which an IPv4 address takes the first 4, and the family
/// (4 or 6) in the last byte. Returns `None` for a record of the wrong size or with unknown
/// values.
#[must_use]
pub fn decode(bytes: &[u8]) -> Option<RawEvent> {
    let bytes: &[u8; EVENT_SIZE] = bytes.try_into().ok()?;
    let u16_at = |at: usize| u16::from_ne_bytes([bytes[at], bytes[at + 1]]);
    let u32_at =
        |at: usize| u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let u64_at = |at: usize| {
        let mut word = [0; 8];
        word.copy_from_slice(&bytes[at..at + 8]);
        u64::from_ne_bytes(word)
    };
    let family = bytes[63];
    let ip_at = |at: usize| -> Option<IpAddr> {
        let mut octets = [0; 16];
        octets.copy_from_slice(&bytes[at..at + 16]);
        match family {
            4 => Some(Ipv4Addr::new(octets[0], octets[1], octets[2], octets[3]).into()),
            6 => Some(Ipv6Addr::from(octets).into()),
            _ => None,
        }
    };
    let event = RawEvent {
        ifindex: u32_at(0),
        saddr: ip_at(4)?,
        daddr: ip_at(20)?,
        sport: u16_at(36),
        dport: u16_at(38),
        packets: u64_at(40),
        bytes: u64_at(48),
        protocol: bytes[56],
        direction: bytes[57],
        kind: bytes[58],
        tcp_flags: bytes[59],
        icmp_type: bytes[60],
        icmp_code: bytes[61],
        verdict: bytes[62],
    };
    (event.direction <= 1 && (1..=2).contains(&event.kind) && event.verdict <= 1).then_some(event)
}

/// TCP flags as text, such as `SYN,ACK`.
#[must_use]
pub fn tcp_flags(flags: u8) -> String {
    const NAMES: [(u8, &str); 8] = [
        (0x02, "SYN"),
        (0x01, "FIN"),
        (0x04, "RST"),
        (0x08, "PSH"),
        (0x10, "ACK"),
        (0x20, "URG"),
        (0x40, "ECE"),
        (0x80, "CWR"),
    ];
    let names: Vec<&str> = NAMES
        .iter()
        .filter(|(bit, _)| flags & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if names.is_empty() {
        "none".into()
    } else {
        names.join(",")
    }
}

/// Turns a kernel event into a flow observed on `node` through `interface` at `time_ms`,
/// naming the addresses `pods` knows.
#[must_use]
pub fn flow<S: BuildHasher>(
    event: &RawEvent,
    node: &str,
    interface: &str,
    time_ms: u64,
    pods: &HashMap<IpAddr, PodName, S>,
) -> Flow {
    let protocol = Protocol::from_number(event.protocol);
    let endpoint = |ip: IpAddr, port: u16| Endpoint {
        ip,
        port,
        pod: pods.get(&ip).cloned(),
    };
    Flow {
        time_ms,
        node: node.into(),
        interface: interface.into(),
        direction: if event.direction == 0 {
            Direction::Egress
        } else {
            Direction::Ingress
        },
        event: if event.kind == 1 {
            FlowEvent::New
        } else {
            FlowEvent::Flags
        },
        protocol,
        source: endpoint(event.saddr, event.sport),
        destination: endpoint(event.daddr, event.dport),
        tcp_flags: (protocol == Protocol::Tcp).then(|| tcp_flags(event.tcp_flags)),
        icmp: matches!(protocol, Protocol::Icmp | Protocol::Icmpv6)
            .then_some((event.icmp_type, event.icmp_code)),
        packets: event.packets,
        bytes: event.bytes,
        verdict: if event.verdict == 0 {
            Verdict::Forwarded
        } else {
            Verdict::Dropped
        },
    }
}

/// The node's recent flows and the channel that hands new ones to followers.
#[derive(Debug)]
pub struct FlowLog {
    recent: Mutex<VecDeque<Arc<Flow>>>,
    live: broadcast::Sender<Arc<Flow>>,
}

impl Default for FlowLog {
    fn default() -> Self {
        Self {
            recent: Mutex::new(VecDeque::with_capacity(RECENT)),
            live: broadcast::channel(FOLLOW_BUFFER).0,
        }
    }
}

impl FlowLog {
    /// Records a flow, dropping the oldest beyond [`RECENT`], and hands it to followers.
    pub fn push(&self, flow: Flow) {
        let flow = Arc::new(flow);
        if let Ok(mut recent) = self.recent.lock() {
            if recent.len() == RECENT {
                recent.pop_front();
            }
            recent.push_back(Arc::clone(&flow));
        }
        // No followers is fine.
        let _ = self.live.send(flow);
    }

    /// The recent flows, oldest first.
    #[must_use]
    pub fn recent(&self) -> Vec<Arc<Flow>> {
        self.recent
            .lock()
            .map_or_default(|r| r.iter().cloned().collect())
    }

    /// A receiver for the flows recorded from now on.
    #[must_use]
    pub fn follow(&self) -> broadcast::Receiver<Arc<Flow>> {
        self.live.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(octets: &[u8]) -> [u8; 16] {
        let mut padded = [0; 16];
        padded[..octets.len()].copy_from_slice(octets);
        padded
    }

    fn event_bytes() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&7u32.to_ne_bytes());
        b.extend_from_slice(&address(&[10, 244, 1, 5]));
        b.extend_from_slice(&address(&[10, 244, 2, 3]));
        b.extend_from_slice(&40312u16.to_ne_bytes());
        b.extend_from_slice(&8080u16.to_ne_bytes());
        b.extend_from_slice(&6u64.to_ne_bytes());
        b.extend_from_slice(&518u64.to_ne_bytes());
        b.extend_from_slice(&[6, 0, 2, 0x11, 0, 0, 0, 4]);
        b
    }

    fn event6_bytes() -> Vec<u8> {
        let source: Ipv6Addr = "fd00:10:244::3".parse().unwrap();
        let destination: Ipv6Addr = "fd00:10:244:1::5".parse().unwrap();
        let mut b = Vec::new();
        b.extend_from_slice(&9u32.to_ne_bytes());
        b.extend_from_slice(&source.octets());
        b.extend_from_slice(&destination.octets());
        b.extend_from_slice(&0u16.to_ne_bytes());
        b.extend_from_slice(&0u16.to_ne_bytes());
        b.extend_from_slice(&1u64.to_ne_bytes());
        b.extend_from_slice(&118u64.to_ne_bytes());
        b.extend_from_slice(&[58, 0, 1, 0, 128, 0, 1, 6]);
        b
    }

    #[test]
    fn kernel_events_decode_field_by_field() {
        let bytes = event_bytes();
        assert_eq!(bytes.len(), EVENT_SIZE);
        let event = decode(&bytes).unwrap();
        assert_eq!(event.ifindex, 7);
        assert_eq!(event.saddr, IpAddr::from([10, 244, 1, 5]));
        assert_eq!(event.daddr, IpAddr::from([10, 244, 2, 3]));
        assert_eq!((event.sport, event.dport), (40312, 8080));
        assert_eq!((event.packets, event.bytes), (6, 518));
        assert_eq!((event.protocol, event.direction, event.kind), (6, 0, 2));
        assert_eq!(tcp_flags(event.tcp_flags), "FIN,ACK");
        assert_eq!(event.verdict, 0);
        let mut dropped = event_bytes();
        dropped[62] = 1;
        let event = decode(&dropped).unwrap();
        assert_eq!(
            flow(&event, "n1", "plx0", 0, &HashMap::new()).verdict,
            Verdict::Dropped
        );
        // An IPv6 event: a dropped ICMPv6 echo request.
        let bytes = event6_bytes();
        assert_eq!(bytes.len(), EVENT_SIZE);
        let event = decode(&bytes).unwrap();
        assert_eq!(event.ifindex, 9);
        assert_eq!(event.saddr, "fd00:10:244::3".parse::<IpAddr>().unwrap());
        assert_eq!(event.daddr, "fd00:10:244:1::5".parse::<IpAddr>().unwrap());
        assert_eq!((event.packets, event.bytes, event.protocol), (1, 118, 58));
        let ping = flow(&event, "n1", "plx1", 0, &HashMap::new());
        assert_eq!(ping.protocol, Protocol::Icmpv6);
        assert_eq!(ping.icmp, Some((128, 0)));
        assert_eq!(ping.verdict, Verdict::Dropped);
        assert_eq!(ping.event, FlowEvent::New);
    }

    #[test]
    fn malformed_events_are_ignored() {
        let bytes = event_bytes();
        assert_eq!(decode(&bytes[..63]), None);
        assert_eq!(
            decode(&bytes[..40]),
            None,
            "the IPv4-only layout of earlier versions"
        );
        let mut bad = bytes.clone();
        bad[57] = 2; // direction
        assert_eq!(decode(&bad), None);
        let mut bad = bytes.clone();
        bad[58] = 0; // kind
        assert_eq!(decode(&bad), None);
        let mut bad = bytes.clone();
        bad[62] = 2; // verdict
        assert_eq!(decode(&bad), None);
        let mut bad = bytes;
        bad[63] = 5; // family
        assert_eq!(decode(&bad), None);
    }

    #[test]
    fn flows_name_known_pods_and_protocol_details() {
        let event = decode(&event_bytes()).unwrap();
        let pods = HashMap::from([(
            IpAddr::from([10, 244, 1, 5]),
            PodName {
                namespace: "ns".into(),
                name: "client".into(),
            },
        )]);
        let flow = flow(&event, "n1", "plx0", 42, &pods);
        assert_eq!(flow.direction, Direction::Egress);
        assert_eq!(flow.event, FlowEvent::Flags);
        assert_eq!(flow.protocol, Protocol::Tcp);
        assert_eq!(flow.source.pod.as_ref().unwrap().name, "client");
        assert_eq!(flow.destination.pod, None);
        assert_eq!(flow.tcp_flags.as_deref(), Some("FIN,ACK"));
        assert_eq!(flow.icmp, None);
        let ping = RawEvent {
            protocol: 1,
            direction: 1,
            kind: 1,
            icmp_type: 8,
            sport: 0,
            dport: 0,
            ..event
        };
        let flow = super::flow(&ping, "n1", "plx0", 42, &HashMap::new());
        assert_eq!(flow.direction, Direction::Ingress);
        assert_eq!(flow.event, FlowEvent::New);
        assert_eq!(flow.icmp, Some((8, 0)));
        assert_eq!(flow.tcp_flags, None);
        assert_eq!(tcp_flags(0), "none");
    }

    #[tokio::test]
    async fn the_log_keeps_recent_flows_and_feeds_followers() {
        let log = FlowLog::default();
        let event = decode(&event_bytes()).unwrap();
        let mut follower = log.follow();
        for time in 0..(RECENT as u64 + 5) {
            log.push(flow(&event, "n1", "plx0", time, &HashMap::new()));
        }
        let recent = log.recent();
        assert_eq!(recent.len(), RECENT);
        assert_eq!(recent.first().unwrap().time_ms, 5);
        assert_eq!(recent.last().unwrap().time_ms, RECENT as u64 + 4);
        assert_eq!(follower.recv().await.unwrap().time_ms, 0);
    }
}
