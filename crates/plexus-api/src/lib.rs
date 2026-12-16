//! The protocol between the plexus CNI plugin and the plexus agent.
//!
//! The plugin opens the agent's unix socket, writes one JSON [`Request`], closes its write
//! side and reads one JSON [`Response`]. The agent owns all state; the plugin only wires
//! interfaces.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddrV4};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use ipnet::{IpNet, Ipv4Net, Ipv6Net};
use serde::{Deserialize, Serialize};

/// Where the agent listens unless the CNI configuration says otherwise.
pub const DEFAULT_SOCKET: &str = "/var/run/plexus/plexus.sock";

/// The largest request or response either side accepts, in bytes.
pub const MAX_MESSAGE: u64 = 1024 * 1024;

/// The link-local address every pod uses as its default gateway. The host side of the pod's
/// veth answers for it through a permanent neighbour entry, so no bridge or address is needed
/// on the host.
pub const GATEWAY: Ipv4Addr = Ipv4Addr::new(169, 254, 1, 1);

/// The link-local address every pod uses as its IPv6 default gateway, answered the same way.
pub const GATEWAY6: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);

/// Route protocol number the agent tags routes to other nodes' pod CIDRs with
/// (`ip route show proto 112`).
pub const ROUTE_PROTO_NODE: u8 = 112;

/// Route protocol number the plugin tags each pod's host route with (`ip route show proto 113`).
pub const ROUTE_PROTO_POD: u8 = 113;

/// One pod network attachment: a sandbox container and the interface name inside it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Attachment {
    /// The sandbox container ID from `CNI_CONTAINERID`.
    pub container_id: String,
    /// The interface name inside the sandbox from `CNI_IFNAME`.
    pub ifname: String,
}

/// The Kubernetes pod an attachment belongs to, from `CNI_ARGS`. Kept for operators.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PodRef {
    /// Pod namespace.
    pub namespace: String,
    /// Pod name.
    pub name: String,
    /// Pod UID.
    pub uid: String,
}

/// One reserved address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    /// The pod's address.
    pub ip: Ipv4Addr,
    /// The pod's IPv6 address, in a dual-stack cluster.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip6: Option<Ipv6Addr>,
    /// The attachment holding it.
    pub attachment: Attachment,
    /// The pod it belongs to.
    pub pod: PodRef,
}

/// A route the agent keeps to another node's pod CIDR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRoute {
    /// The other node's pod CIDR, of either family.
    pub dst: IpNet,
    /// The other node's address: of the same family natively, its IPv4 address through an
    /// overlay.
    pub via: IpAddr,
}

/// The outcome of the agent's last route sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteSync {
    /// Whether the kernel's routes matched afterwards.
    pub ok: bool,
    /// When it ran, in seconds since the Unix epoch.
    pub at: u64,
}

/// Everything an agent knows about its node, for the `plexus` CLI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Inventory {
    /// The node's name.
    pub node: String,
    /// The agent's version.
    pub version: String,
    /// The node's pod CIDR.
    pub pod_cidr: Ipv4Net,
    /// The node's IPv6 pod CIDR, in a dual-stack cluster; older agents leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod_cidr6: Option<Ipv6Net>,
    /// Addresses the pod CIDR can hand out.
    pub capacity: u32,
    /// Addresses held by pods.
    pub leases: Vec<Lease>,
    /// Routes to the other nodes.
    pub routes: Vec<NodeRoute>,
    /// The last route sync, if one ran.
    pub last_sync: Option<RouteSync>,
    /// Whether traffic leaving the cluster is masqueraded.
    pub masquerade: bool,
    /// The pod MTU, if set.
    pub mtu: Option<u32>,
    /// How the routes reach other nodes; older agents, which leave it out, route natively.
    #[serde(default)]
    pub routing: Routing,
    /// The node's BGP speaker, when BGP is on; older agents leave it out.
    #[serde(default)]
    pub bgp: Option<Bgp>,
}

/// A node's BGP speaker: the AS it speaks as and its sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bgp {
    /// The AS the node speaks as.
    pub asn: u32,
    /// Its router ID, the node's `InternalIP`.
    pub router_id: Ipv4Addr,
    /// One session per configured peer.
    pub sessions: Vec<BgpSession>,
}

/// A BGP session with one peer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BgpSession {
    /// The peer's address and port.
    pub peer: SocketAddrV4,
    /// The peer's AS.
    pub asn: u32,
    /// Where the session is.
    pub state: BgpState,
    /// When it entered that state, in seconds since the Unix epoch.
    pub since: u64,
    /// The prefixes announced to the peer while established.
    pub announced: Vec<Ipv4Net>,
    /// Why the last session or attempt ended, if one did.
    pub last_error: Option<String>,
}

/// The state of a BGP session, as RFC 4271 names them (Active is not used: the agent only
/// connects).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BgpState {
    /// Waiting to connect again.
    Idle,
    /// Connecting.
    Connect,
    /// Connected, OPEN sent, waiting for the peer's.
    OpenSent,
    /// OPENs exchanged, waiting for the peer's KEEPALIVE.
    OpenConfirm,
    /// Up: the prefixes are announced.
    Established,
}

impl std::fmt::Display for BgpState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Idle => "idle",
            Self::Connect => "connect",
            Self::OpenSent => "open_sent",
            Self::OpenConfirm => "open_confirm",
            Self::Established => "established",
        })
    }
}

/// How pod traffic reaches other nodes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Routing {
    /// Via each node's address, unencapsulated.
    #[default]
    Native,
    /// In Geneve between the nodes' addresses.
    Geneve,
    /// Encrypted in WireGuard between the nodes' addresses.
    #[serde(rename = "wireguard")]
    WireGuard,
}

impl std::fmt::Display for Routing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Native => "native",
            Self::Geneve => "geneve",
            Self::WireGuard => "wireguard",
        })
    }
}

/// Which way a packet went, seen from the pod whose interface it crossed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// The pod sent it.
    Egress,
    /// The pod received it.
    Ingress,
}

/// A flow's transport protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Protocol {
    /// TCP.
    Tcp,
    /// UDP.
    Udp,
    /// ICMP.
    Icmp,
    /// ICMPv6.
    Icmpv6,
    /// Another IP protocol, by number.
    Other(u8),
}

impl Protocol {
    /// The protocol for an IP protocol number.
    #[must_use]
    pub const fn from_number(number: u8) -> Self {
        match number {
            6 => Self::Tcp,
            17 => Self::Udp,
            1 => Self::Icmp,
            58 => Self::Icmpv6,
            other => Self::Other(other),
        }
    }
}

impl std::fmt::Display for Protocol {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tcp => f.write_str("TCP"),
            Self::Udp => f.write_str("UDP"),
            Self::Icmp => f.write_str("ICMP"),
            Self::Icmpv6 => f.write_str("ICMPv6"),
            Self::Other(number) => write!(f, "IP/{number}"),
        }
    }
}

/// Why a flow event was reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowEvent {
    /// The flow's first packet in this direction, or the first after 30 seconds of silence.
    New,
    /// A TCP SYN, FIN or RST the flow had not reported yet.
    Flags,
}

/// What happened to the flow's packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Passed on unchanged.
    Forwarded,
    /// Dropped by a network policy.
    Dropped,
}

/// A pod, by namespace and name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PodName {
    /// Namespace.
    pub namespace: String,
    /// Name.
    pub name: String,
}

impl std::fmt::Display for PodName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}/{}", self.namespace, self.name)
    }
}

/// One end of a flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    /// Its address, of either family.
    pub ip: IpAddr,
    /// Its port, 0 for protocols without ports.
    pub port: u16,
    /// The pod holding the address, when plexus assigned it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pod: Option<PodName>,
}

/// One flow event, as an agent observed it on a pod's interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Flow {
    /// When the agent read the event, in milliseconds since the Unix epoch.
    pub time_ms: u64,
    /// The node it was observed on.
    pub node: String,
    /// The host side of the pod's veth.
    pub interface: String,
    /// Which way the packet went, seen from that pod.
    pub direction: Direction,
    /// Why it was reported.
    pub event: FlowEvent,
    /// Transport protocol.
    pub protocol: Protocol,
    /// The sender.
    pub source: Endpoint,
    /// The receiver.
    pub destination: Endpoint,
    /// The packet's TCP flags, such as `SYN,ACK`, for TCP.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_flags: Option<String>,
    /// The packet's ICMP or ICMPv6 type and code, for ICMP and ICMPv6.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icmp: Option<(u8, u8)>,
    /// Packets of the flow in this direction so far.
    pub packets: u64,
    /// Bytes of the flow in this direction so far, with link-layer headers.
    pub bytes: u64,
    /// What happened to it.
    pub verdict: Verdict,
}

/// One line of an agent's answer to [`Request::Observe`], as newline-delimited JSON. Empty
/// lines are keepalives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ObserveMessage {
    /// A flow event.
    Flow(Box<Flow>),
    /// The agent sends new flows from now on, as they happen.
    Following,
    /// This many flows were dropped because the reader fell behind.
    Lost {
        /// How many.
        count: u64,
    },
    /// Flows are not available on this node, and why.
    Error {
        /// The reason.
        message: String,
    },
}

/// Interface names for one attachment, derived from it so DEL (and people) find what ADD
/// created without stored state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Names {
    /// The host side of the veth pair.
    pub host: String,
    /// The pod side's name until it is moved into the pod and renamed.
    pub temp: String,
}

impl Names {
    /// Names for `attachment`: a fixed prefix and 48 bits of an FNV-1a hash, 15 characters,
    /// the kernel's limit.
    #[must_use]
    pub fn new(attachment: &Attachment) -> Self {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in attachment
            .container_id
            .bytes()
            .chain(*b"/")
            .chain(attachment.ifname.bytes())
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
        let hash = hash & 0xffff_ffff_ffff;
        Self {
            host: format!("plx{hash:012x}"),
            temp: format!("plt{hash:012x}"),
        }
    }
}

/// A request from the plugin (or the CLI, through the agent's container) to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Reserve an address for an attachment. Asking again returns the same address.
    Allocate {
        /// The attachment to reserve for.
        attachment: Attachment,
        /// The pod it belongs to.
        pod: PodRef,
    },
    /// Free the attachment's address. Releasing an unknown attachment succeeds.
    Release {
        /// The attachment to release.
        attachment: Attachment,
    },
    /// Report the attachment's address, if any.
    Lookup {
        /// The attachment to look up.
        attachment: Attachment,
    },
    /// Report whether the agent is ready to allocate.
    Status,
    /// Free every address whose attachment is not in `valid`.
    Gc {
        /// The attachments the runtime still uses.
        valid: Vec<Attachment>,
    },
    /// Report the node's addresses, routes and settings. Changes nothing.
    Inventory,
    /// Stream the node's flows as [`ObserveMessage`] lines: the recent ones, or with
    /// `follow` new ones as they happen. Changes nothing.
    Observe {
        /// Follow new flows instead of sending the recent ones.
        follow: bool,
    },
    /// Attach the datapath to the attachment's host interface, with the pod's network policy
    /// rules in place, and answer once it is done. The plugin sends it after wiring a pod.
    Attach {
        /// The attachment whose interface to attach to.
        attachment: Attachment,
    },
}

/// The agent's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    /// The address reserved for the attachment and the gateway to use.
    Allocated {
        /// The pod's address, used as a /32.
        ip: Ipv4Addr,
        /// The pod's default gateway.
        gateway: Ipv4Addr,
        /// The pod's IPv6 address, used as a /128, in a dual-stack cluster.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ip6: Option<Ipv6Addr>,
        /// The pod's IPv6 default gateway, with an IPv6 address.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gateway6: Option<Ipv6Addr>,
    },
    /// The attachment's address is free.
    Released,
    /// The attachment's address, or none.
    Found {
        /// The address, if the attachment has one.
        ip: Option<Ipv4Addr>,
        /// Its IPv6 address, if it has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ip6: Option<Ipv6Addr>,
    },
    /// The agent is ready and allocates from this CIDR.
    Ready {
        /// The node's pod CIDR.
        pod_cidr: Ipv4Net,
        /// The node's IPv6 pod CIDR, in a dual-stack cluster.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pod_cidr6: Option<Ipv6Net>,
    },
    /// The attachments whose addresses were freed.
    Collected {
        /// Freed attachments.
        released: Vec<Attachment>,
    },
    /// The node's inventory.
    Inventory(Box<Inventory>),
    /// The datapath is attached to the attachment's interface.
    Attached,
    /// The request failed.
    Error {
        /// What kind of failure.
        kind: ErrorKind,
        /// A human-readable explanation.
        message: String,
    },
}

/// Why the agent refused a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// No address is left in the node's pod CIDR.
    Exhausted,
    /// The request was malformed.
    Invalid,
    /// The agent failed internally, for example while saving its state.
    Internal,
    /// The agent cannot do it yet; the caller should retry later.
    Unavailable,
}

/// Why a call to the agent failed.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The agent's socket could not be reached.
    #[error("plexus agent unavailable at {socket}: {source}")]
    Unavailable {
        /// The socket path.
        socket: String,
        /// The connection error.
        source: std::io::Error,
    },
    /// The connection broke or timed out.
    #[error("talking to the plexus agent: {0}")]
    Io(#[from] std::io::Error),
    /// The agent's answer could not be decoded.
    #[error("decoding the plexus agent's answer: {0}")]
    Decode(#[from] serde_json::Error),
}

/// Sends one request to the agent and waits for its answer.
///
/// # Errors
///
/// Returns [`ClientError::Unavailable`] when nothing listens on `socket`, and other variants
/// when the exchange fails or exceeds `timeout`.
pub fn call(socket: &Path, request: &Request, timeout: Duration) -> Result<Response, ClientError> {
    let mut stream = UnixStream::connect(socket).map_err(|source| ClientError::Unavailable {
        socket: socket.display().to_string(),
        source,
    })?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    serde_json::to_writer(&mut stream, request)?;
    stream.flush()?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut buf = Vec::new();
    stream.take(MAX_MESSAGE).read_to_end(&mut buf)?;
    Ok(serde_json::from_slice(&buf)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_have_a_stable_wire_format() {
        let req = Request::Allocate {
            attachment: Attachment {
                container_id: "abc".into(),
                ifname: "eth0".into(),
            },
            pod: PodRef::default(),
        };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(
            json,
            r#"{"op":"allocate","attachment":{"container_id":"abc","ifname":"eth0"},"pod":{"namespace":"","name":"","uid":""}}"#
        );
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), req);
        assert_eq!(
            serde_json::to_string(&Request::Status).unwrap(),
            r#"{"op":"status"}"#
        );
        let attach = Request::Attach {
            attachment: Attachment {
                container_id: "abc".into(),
                ifname: "eth0".into(),
            },
        };
        let json = serde_json::to_string(&attach).unwrap();
        assert_eq!(
            json,
            r#"{"op":"attach","attachment":{"container_id":"abc","ifname":"eth0"}}"#
        );
        assert_eq!(serde_json::from_str::<Request>(&json).unwrap(), attach);
        assert_eq!(
            serde_json::to_string(&Response::Attached).unwrap(),
            r#"{"result":"attached"}"#
        );
    }

    #[test]
    fn responses_round_trip() {
        for resp in [
            Response::Allocated {
                ip: Ipv4Addr::new(10, 244, 1, 2),
                gateway: GATEWAY,
                ip6: None,
                gateway6: None,
            },
            Response::Allocated {
                ip: Ipv4Addr::new(10, 244, 1, 2),
                gateway: GATEWAY,
                ip6: Some("fd00:10:244:1::2".parse().unwrap()),
                gateway6: Some(GATEWAY6),
            },
            Response::Found {
                ip: Some(Ipv4Addr::new(10, 244, 1, 2)),
                ip6: Some("fd00:10:244:1::2".parse().unwrap()),
            },
            Response::Ready {
                pod_cidr: "10.244.1.0/24".parse().unwrap(),
                pod_cidr6: Some("fd00:10:244:1::/64".parse().unwrap()),
            },
            Response::Error {
                kind: ErrorKind::Exhausted,
                message: "full".into(),
            },
            Response::Found {
                ip: None,
                ip6: None,
            },
            Response::Attached,
            Response::Error {
                kind: ErrorKind::Unavailable,
                message: "not synced".into(),
            },
        ] {
            let json = serde_json::to_string(&resp).unwrap();
            assert_eq!(serde_json::from_str::<Response>(&json).unwrap(), resp);
        }
        // Single stack, the answers read as they did before IPv6.
        assert_eq!(
            serde_json::to_string(&Response::Allocated {
                ip: Ipv4Addr::new(10, 244, 1, 2),
                gateway: GATEWAY,
                ip6: None,
                gateway6: None,
            })
            .unwrap(),
            r#"{"result":"allocated","ip":"10.244.1.2","gateway":"169.254.1.1"}"#
        );
        assert_eq!(
            serde_json::from_str::<Response>(r#"{"result":"ready","pod_cidr":"10.244.1.0/24"}"#)
                .unwrap(),
            Response::Ready {
                pod_cidr: "10.244.1.0/24".parse().unwrap(),
                pod_cidr6: None,
            }
        );
        assert_eq!(GATEWAY6.to_string(), "fe80::1");
    }

    #[test]
    fn names_are_stable_short_and_distinct() {
        let a = Attachment {
            container_id: "0123456789abcdef".repeat(4),
            ifname: "eth0".into(),
        };
        let names = Names::new(&a);
        assert_eq!(names, Names::new(&a));
        assert_eq!(names.host.len(), 15);
        assert!(names.host.starts_with("plx") && names.temp.starts_with("plt"));
        let other = Attachment {
            ifname: "eth1".into(),
            ..a
        };
        assert_ne!(Names::new(&other).host, names.host);
    }

    #[test]
    fn inventory_round_trips() {
        let inventory = Inventory {
            node: "n1".into(),
            version: "0.2.0".into(),
            pod_cidr: "10.244.1.0/24".parse().unwrap(),
            pod_cidr6: Some("fd00:10:244:1::/64".parse().unwrap()),
            capacity: 253,
            leases: vec![Lease {
                ip: Ipv4Addr::new(10, 244, 1, 2),
                ip6: Some("fd00:10:244:1::2".parse().unwrap()),
                attachment: Attachment {
                    container_id: "c".into(),
                    ifname: "eth0".into(),
                },
                pod: PodRef::default(),
            }],
            routes: vec![
                NodeRoute {
                    dst: "10.244.2.0/24".parse().unwrap(),
                    via: IpAddr::V4(Ipv4Addr::new(172, 18, 0, 3)),
                },
                NodeRoute {
                    dst: "fd00:10:244:2::/64".parse().unwrap(),
                    via: "fc00::3".parse().unwrap(),
                },
            ],
            last_sync: Some(RouteSync { ok: true, at: 1 }),
            masquerade: true,
            mtu: None,
            routing: Routing::Geneve,
            bgp: Some(Bgp {
                asn: 64513,
                router_id: Ipv4Addr::new(172, 18, 0, 2),
                sessions: vec![BgpSession {
                    peer: "172.18.0.9:179".parse().unwrap(),
                    asn: 64512,
                    state: BgpState::OpenConfirm,
                    since: 5,
                    announced: Vec::new(),
                    last_error: Some("the peer closed the connection".into()),
                }],
            }),
        };
        let resp = Response::Inventory(Box::new(inventory));
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.starts_with(r#"{"result":"inventory","#), "{json}");
        assert!(json.contains(r#""routing":"geneve""#), "{json}");
        assert!(
            json.contains(r#""pod_cidr6":"fd00:10:244:1::/64""#)
                && json.contains(r#""ip6":"fd00:10:244:1::2""#)
                && json.contains(r#"{"dst":"10.244.2.0/24","via":"172.18.0.3"}"#)
                && json.contains(r#"{"dst":"fd00:10:244:2::/64","via":"fc00::3"}"#),
            "{json}"
        );
        assert!(json.contains(r#""peer":"172.18.0.9:179""#), "{json}");
        assert!(json.contains(r#""state":"open_confirm""#), "{json}");
        assert_eq!(BgpState::OpenConfirm.to_string(), "open_confirm");
        assert_eq!(serde_json::from_str::<Response>(&json).unwrap(), resp);
        // An older agent's inventory has no routing mode and no BGP: it routes natively.
        let older = json.replace(r#","routing":"geneve""#, "");
        let older = format!("{}}}", &older[..older.find(r#","bgp":"#).unwrap()]);
        let Response::Inventory(older) = serde_json::from_str::<Response>(&older).unwrap() else {
            panic!("not an inventory: {older}");
        };
        assert_eq!(older.routing, Routing::Native);
        assert_eq!(older.bgp, None);
        // Nor IPv6: its leases and pod CIDR are IPv4 alone.
        let single = json
            .replace(r#""pod_cidr6":"fd00:10:244:1::/64","#, "")
            .replace(r#""ip6":"fd00:10:244:1::2","#, "");
        let Response::Inventory(single) = serde_json::from_str::<Response>(&single).unwrap() else {
            panic!("not an inventory: {single}");
        };
        assert_eq!((single.pod_cidr6, single.leases[0].ip6), (None, None));
        let encrypted = json.replace(r#""routing":"geneve""#, r#""routing":"wireguard""#);
        let Response::Inventory(encrypted) = serde_json::from_str::<Response>(&encrypted).unwrap()
        else {
            panic!("not an inventory: {encrypted}");
        };
        assert_eq!(encrypted.routing, Routing::WireGuard);
        assert_eq!(encrypted.routing.to_string(), "wireguard");
        assert_eq!(
            serde_json::to_string(&Request::Inventory).unwrap(),
            r#"{"op":"inventory"}"#
        );
    }

    #[test]
    fn observe_messages_have_a_stable_wire_format() {
        let flow = Flow {
            time_ms: 1,
            node: "n1".into(),
            interface: "plx0".into(),
            direction: Direction::Egress,
            event: FlowEvent::New,
            protocol: Protocol::Tcp,
            source: Endpoint {
                ip: IpAddr::V4(Ipv4Addr::new(10, 244, 1, 2)),
                port: 40000,
                pod: Some(PodName {
                    namespace: "ns".into(),
                    name: "a".into(),
                }),
            },
            destination: Endpoint {
                ip: IpAddr::V4(Ipv4Addr::new(10, 244, 2, 2)),
                port: 8080,
                pod: None,
            },
            tcp_flags: Some("SYN".into()),
            icmp: None,
            packets: 1,
            bytes: 74,
            verdict: Verdict::Forwarded,
        };
        let json = serde_json::to_string(&ObserveMessage::Flow(Box::new(flow.clone()))).unwrap();
        assert_eq!(
            json,
            r#"{"type":"flow","time_ms":1,"node":"n1","interface":"plx0","direction":"egress","event":"new","protocol":"tcp","source":{"ip":"10.244.1.2","port":40000,"pod":{"namespace":"ns","name":"a"}},"destination":{"ip":"10.244.2.2","port":8080},"tcp_flags":"SYN","packets":1,"bytes":74,"verdict":"forwarded"}"#
        );
        assert_eq!(
            serde_json::from_str::<ObserveMessage>(&json).unwrap(),
            ObserveMessage::Flow(Box::new(flow.clone()))
        );
        // IPv6 ends are plain address strings too, and ICMPv6 is a protocol of its own.
        let ping6 = Flow {
            protocol: Protocol::from_number(58),
            source: Endpoint {
                ip: "fd00:10:244::3".parse().unwrap(),
                port: 0,
                pod: None,
            },
            destination: Endpoint {
                ip: "fd00:10:244:1::5".parse().unwrap(),
                port: 0,
                pod: None,
            },
            tcp_flags: None,
            icmp: Some((128, 0)),
            ..flow
        };
        let json = serde_json::to_string(&ping6).unwrap();
        assert!(
            json.contains(r#""protocol":"icmpv6","source":{"ip":"fd00:10:244::3","port":0},"destination":{"ip":"fd00:10:244:1::5","port":0},"icmp":[128,0]"#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<Flow>(&json).unwrap(), ping6);
        assert_eq!(Protocol::Icmpv6.to_string(), "ICMPv6");
        for message in [
            ObserveMessage::Following,
            ObserveMessage::Lost { count: 3 },
            ObserveMessage::Error {
                message: "off".into(),
            },
        ] {
            let json = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<ObserveMessage>(&json).unwrap(),
                message
            );
        }
        assert_eq!(
            serde_json::to_string(&Request::Observe { follow: true }).unwrap(),
            r#"{"op":"observe","follow":true}"#
        );
        assert_eq!(
            serde_json::to_string(&Verdict::Dropped).unwrap(),
            r#""dropped""#
        );
        assert_eq!(Protocol::from_number(17), Protocol::Udp);
        assert_eq!(Protocol::from_number(47).to_string(), "IP/47");
    }

    #[test]
    fn missing_socket_is_unavailable() {
        let err = call(
            Path::new("/nonexistent/plexus.sock"),
            &Request::Status,
            Duration::from_secs(1),
        )
        .unwrap_err();
        assert!(matches!(err, ClientError::Unavailable { .. }), "{err}");
    }

    #[test]
    fn call_exchanges_one_message() {
        let dir = std::env::temp_dir().join(format!("plexus-api-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("test.sock");
        let _ = std::fs::remove_file(&path);
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut buf = Vec::new();
            conn.read_to_end(&mut buf).unwrap();
            assert_eq!(
                serde_json::from_slice::<Request>(&buf).unwrap(),
                Request::Status
            );
            let resp = Response::Ready {
                pod_cidr: "10.244.1.0/24".parse().unwrap(),
                pod_cidr6: None,
            };
            serde_json::to_writer(&mut conn, &resp).unwrap();
        });
        let resp = call(&path, &Request::Status, Duration::from_secs(5)).unwrap();
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            resp,
            Response::Ready {
                pod_cidr: "10.244.1.0/24".parse().unwrap(),
                pod_cidr6: None,
            }
        );
    }
}
