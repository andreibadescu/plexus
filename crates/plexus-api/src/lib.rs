//! The protocol between the plexus CNI plugin and the plexus agent.
//!
//! The plugin opens the agent's unix socket, writes one JSON [`Request`], closes its write
//! side and reads one JSON [`Response`]. The agent owns all state; the plugin only wires
//! interfaces.

use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use ipnet::Ipv4Net;
use serde::{Deserialize, Serialize};

/// Where the agent listens unless the CNI configuration says otherwise.
pub const DEFAULT_SOCKET: &str = "/var/run/plexus/plexus.sock";

/// The largest request or response either side accepts, in bytes.
pub const MAX_MESSAGE: u64 = 1024 * 1024;

/// The link-local address every pod uses as its default gateway. The host side of the pod's
/// veth answers for it through a permanent neighbour entry, so no bridge or address is needed
/// on the host.
pub const GATEWAY: Ipv4Addr = Ipv4Addr::new(169, 254, 1, 1);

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
    /// The attachment holding it.
    pub attachment: Attachment,
    /// The pod it belongs to.
    pub pod: PodRef,
}

/// A route the agent keeps to another node's pod CIDR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRoute {
    /// The other node's pod CIDR.
    pub dst: Ipv4Net,
    /// The other node's address.
    pub via: Ipv4Addr,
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
    },
    /// The attachment's address is free.
    Released,
    /// The attachment's address, or none.
    Found {
        /// The address, if the attachment has one.
        ip: Option<Ipv4Addr>,
    },
    /// The agent is ready and allocates from this CIDR.
    Ready {
        /// The node's pod CIDR.
        pod_cidr: Ipv4Net,
    },
    /// The attachments whose addresses were freed.
    Collected {
        /// Freed attachments.
        released: Vec<Attachment>,
    },
    /// The node's inventory.
    Inventory(Box<Inventory>),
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
    }

    #[test]
    fn responses_round_trip() {
        for resp in [
            Response::Allocated {
                ip: Ipv4Addr::new(10, 244, 1, 2),
                gateway: GATEWAY,
            },
            Response::Error {
                kind: ErrorKind::Exhausted,
                message: "full".into(),
            },
            Response::Found { ip: None },
        ] {
            let json = serde_json::to_string(&resp).unwrap();
            assert_eq!(serde_json::from_str::<Response>(&json).unwrap(), resp);
        }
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
            capacity: 253,
            leases: vec![Lease {
                ip: Ipv4Addr::new(10, 244, 1, 2),
                attachment: Attachment {
                    container_id: "c".into(),
                    ifname: "eth0".into(),
                },
                pod: PodRef::default(),
            }],
            routes: vec![NodeRoute {
                dst: "10.244.2.0/24".parse().unwrap(),
                via: Ipv4Addr::new(172, 18, 0, 3),
            }],
            last_sync: Some(RouteSync { ok: true, at: 1 }),
            masquerade: true,
            mtu: None,
        };
        let resp = Response::Inventory(Box::new(inventory));
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.starts_with(r#"{"result":"inventory","#), "{json}");
        assert_eq!(serde_json::from_str::<Response>(&json).unwrap(), resp);
        assert_eq!(
            serde_json::to_string(&Request::Inventory).unwrap(),
            r#"{"op":"inventory"}"#
        );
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
            };
            serde_json::to_writer(&mut conn, &resp).unwrap();
        });
        let resp = call(&path, &Request::Status, Duration::from_secs(5)).unwrap();
        server.join().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            resp,
            Response::Ready {
                pod_cidr: "10.244.1.0/24".parse().unwrap()
            }
        );
    }
}
