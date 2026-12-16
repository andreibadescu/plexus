//! WireGuard between nodes: pod traffic to other nodes travels encrypted in UDP between the
//! nodes' addresses.
//!
//! One device carries IPv4 and IPv6 directly, like the Geneve overlay. Each other node that
//! published a public key is a peer, with its IPv4 `InternalIP` as endpoint and its pod CIDRs
//! as allowed addresses; the routes to every other node's pod CIDR go into the device whether or not it
//! has a peer yet, so packets for a node without a key are dropped instead of sent in clear.
//! The private key is generated once and kept in the state directory; the kernel derives the
//! public key, which the agent publishes as a node annotation.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

use anyhow::{Context, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures::StreamExt;
use genetlink::GenetlinkHandle;
use ipnet::{IpNet, Ipv6Net};
use k8s_openapi::api::core::v1::Node;
use netlink_packet_generic::GenlMessage;
use netlink_packet_wireguard::{
    WireguardAddressFamily, WireguardAllowedIp, WireguardAllowedIpAttr, WireguardAttribute,
    WireguardCmd, WireguardMessage, WireguardPeer, WireguardPeerAttribute, WireguardPeerFlags,
};
use rtnetlink::packet_core::{
    NLM_F_ACK, NLM_F_DUMP, NLM_F_REQUEST, NetlinkMessage, NetlinkPayload,
};
use rtnetlink::packet_route::link::{InfoKind, LinkAttribute, LinkInfo, LinkMessage};
use rtnetlink::{Handle, LinkMessageBuilder, LinkWireguard};
use tracing::info;

use crate::{overlay, routes};

/// The WireGuard device. Pod interfaces start with `plx`, so this name never looks like one.
pub const DEVICE: &str = "plexus-wg";

/// What WireGuard adds to each packet: outer IPv4 (20), UDP (8), its header (16) and the
/// authentication tag (16).
pub const OVERHEAD: u32 = 60;

/// The node annotation holding the node's public key, in base64.
pub const ANNOTATION: &str = "plexus.andreibadescu.com/wireguard-public-key";

/// The file in the state directory holding the private key, in base64.
pub const KEY_FILE: &str = "wireguard.key";

/// Peers set in one message, so a large cluster never exceeds a netlink message.
const PEERS_PER_MESSAGE: usize = 64;

/// A WireGuard key, public or private.
pub type Key = [u8; 32];

/// The node's private key. It never appears in logs.
#[derive(Clone, PartialEq, Eq)]
pub struct PrivateKey(Key);

impl fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PrivateKey(..)")
    }
}

/// How [`load_key`] came by the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeySource {
    /// The key file held a valid key.
    Kept,
    /// The key file held a valid key but group or others could read or write it; its mode
    /// is now 0600.
    Restricted,
    /// There was no key file; a new key was written.
    Created,
    /// The key file did not hold a valid key; a new key replaced it.
    Replaced,
}

/// The base64 form of a key, as `wg` and the annotation write it.
#[must_use]
pub fn encode(key: &Key) -> String {
    STANDARD.encode(key)
}

/// A key from its base64 form: 32 bytes, not all zero.
#[must_use]
pub fn decode(text: &str) -> Option<Key> {
    let key: Key = STANDARD.decode(text.trim()).ok()?.try_into().ok()?;
    (key != [0; 32]).then_some(key)
}

/// Clamps 32 random bytes into an X25519 private key.
fn clamp(mut key: Key) -> Key {
    key[0] &= 0xf8;
    key[31] &= 0x7f;
    key[31] |= 0x40;
    key
}

/// Loads the private key from `path`, or generates one and writes it there with mode 0600,
/// atomically. A file that does not hold a valid key is replaced.
///
/// # Errors
///
/// Fails when the file cannot be read for another reason than its absence, when no random
/// bytes can be read, or when the new file cannot be written.
pub fn load_key(path: &Path) -> anyhow::Result<(PrivateKey, KeySource)> {
    let source = match std::fs::read_to_string(path) {
        Ok(text) => match decode(&text) {
            Some(key) => return Ok((PrivateKey(key), restrict(path)?)),
            None => KeySource::Replaced,
        },
        Err(e) if e.kind() == io::ErrorKind::InvalidData => KeySource::Replaced,
        Err(e) if e.kind() == io::ErrorKind::NotFound => KeySource::Created,
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let mut random = [0; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut random))
        .context("reading random bytes for the WireGuard key")?;
    let key = clamp(random);
    let tmp = path.with_extension("tmp");
    let write = || -> io::Result<()> {
        // A leftover temporary file would keep its mode: the mode below applies only to a
        // file that is created.
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(encode(&key).as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)?;
        if let Some(dir) = path.parent() {
            std::fs::File::open(dir)?.sync_all()?;
        }
        Ok(())
    };
    write().with_context(|| format!("writing {}", path.display()))?;
    Ok((PrivateKey(key), source))
}

/// Restricts the key file at `path` to mode 0600 if group or others may read or write it.
fn restrict(path: &Path) -> anyhow::Result<KeySource> {
    let mode = std::fs::metadata(path)
        .with_context(|| format!("reading the mode of {}", path.display()))?
        .permissions()
        .mode();
    let others = mode & 0o077;
    if others == 0 {
        return Ok(KeySource::Kept);
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("restricting {} to mode 0600", path.display()))?;
    Ok(KeySource::Restricted)
}

/// A peer as the device holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// Its public key.
    pub key: Key,
    /// Where its packets go: the node's `InternalIP` and the WireGuard port.
    pub endpoint: Option<SocketAddrV4>,
    /// The addresses it may send from and receive for: the node's pod CIDRs.
    pub allowed: BTreeSet<IpNet>,
}

/// A node that is no peer although it published something.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// The node's name.
    pub node: String,
    /// Why it is skipped.
    pub reason: &'static str,
}

/// The peers the other nodes call for: each with a pod CIDR, an `InternalIP` and a valid key,
/// by node name, allowed its pod CIDR and, with `cluster6`, its IPv6 pod CIDR. A node with this node's key or a key an earlier node (by name) uses is
/// skipped, as WireGuard has one peer per key.
#[must_use]
pub fn wanted<'a>(
    own_name: &str,
    own_key: &Key,
    port: u16,
    nodes: impl IntoIterator<Item = &'a Node>,
    cluster6: Option<Ipv6Net>,
) -> (Vec<Peer>, Vec<Skipped>) {
    let mut others: Vec<&Node> = nodes
        .into_iter()
        .filter(|n| n.metadata.name.as_deref() != Some(own_name))
        .collect();
    others.sort_by(|a, b| a.metadata.name.cmp(&b.metadata.name));
    let mut peers: Vec<Peer> = Vec::new();
    let mut skipped = Vec::new();
    for node in others {
        let name = node.metadata.name.clone().unwrap_or_default();
        let (Some(cidr), Some(ip)) = (routes::pod_cidr(node), routes::internal_ip(node)) else {
            continue;
        };
        let published = node
            .metadata
            .annotations
            .as_ref()
            .and_then(|a| a.get(ANNOTATION));
        let Some(published) = published else {
            continue;
        };
        let Some(key) = decode(published) else {
            skipped.push(Skipped {
                node: name,
                reason: "its WireGuard key is not 32 bytes in base64",
            });
            continue;
        };
        if key == *own_key {
            skipped.push(Skipped {
                node: name,
                reason: "it published this node's own WireGuard key",
            });
            continue;
        }
        if peers.iter().any(|p| p.key == key) {
            skipped.push(Skipped {
                node: name,
                reason: "another node published the same WireGuard key",
            });
            continue;
        }
        peers.push(Peer {
            key,
            endpoint: Some(SocketAddrV4::new(ip, port)),
            allowed: std::iter::once(IpNet::V4(cidr))
                .chain(
                    cluster6
                        .and_then(|c| routes::pod_cidr6(node, c))
                        .map(IpNet::V6),
                )
                .collect(),
        });
    }
    (peers, skipped)
}

/// What to change on the device so its peers are `wanted`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerPlan {
    /// Peers to add, or to update with their allowed addresses replaced.
    pub set: Vec<Peer>,
    /// Peers to remove, by key.
    pub remove: Vec<Key>,
}

impl PeerPlan {
    /// Whether nothing changes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.remove.is_empty()
    }
}

/// Changes only what differs, so the sessions of unchanged peers stay up.
#[must_use]
pub fn plan(current: &[Peer], wanted: &[Peer]) -> PeerPlan {
    PeerPlan {
        set: wanted
            .iter()
            .filter(|w| !current.contains(w))
            .cloned()
            .collect(),
        remove: current
            .iter()
            .filter(|c| !wanted.iter().any(|w| w.key == c.key))
            .map(|c| c.key)
            .collect(),
    }
}

/// The device as the kernel reports it.
#[derive(Debug, Clone, Default)]
pub struct Device {
    /// Its private key, if set.
    private: Option<PrivateKey>,
    /// Its public key, if a private key is set.
    pub public: Option<Key>,
    /// The port it listens on.
    pub port: u16,
    /// Its peers.
    pub peers: Vec<Peer>,
}

/// Talks to the kernel's WireGuard over generic netlink.
#[derive(Debug, Clone)]
pub struct WireGuard {
    handle: GenetlinkHandle,
}

impl WireGuard {
    /// Opens the generic netlink connection; the returned future drives it.
    ///
    /// # Errors
    ///
    /// Fails when the netlink socket cannot be opened.
    pub fn connect() -> anyhow::Result<(Self, impl Future<Output = ()>)> {
        let (connection, handle, _) =
            genetlink::new_connection().context("opening generic netlink")?;
        Ok((Self { handle }, connection))
    }

    async fn request(
        &mut self,
        attributes: Vec<WireguardAttribute>,
        cmd: WireguardCmd,
        flags: u16,
    ) -> anyhow::Result<Vec<WireguardMessage>> {
        let mut message = NetlinkMessage::from(GenlMessage::from_payload(WireguardMessage {
            cmd,
            attributes,
        }));
        message.header.flags = flags;
        let mut answers = self
            .handle
            .request(message)
            .await
            .map_err(|e| anyhow!("{e}"))?;
        let mut messages = Vec::new();
        while let Some(answer) = answers.next().await {
            match answer.map_err(|e| anyhow!("{e}"))?.payload {
                NetlinkPayload::InnerMessage(genl) => messages.push(genl.payload),
                NetlinkPayload::Error(e) if e.code.is_some() => return Err(e.to_io().into()),
                _ => {}
            }
        }
        Ok(messages)
    }

    /// Reads the device with interface index `index`.
    ///
    /// # Errors
    ///
    /// Returns netlink failures.
    pub async fn get(&mut self, index: u32) -> anyhow::Result<Device> {
        let messages = self
            .request(
                vec![WireguardAttribute::IfIndex(index)],
                WireguardCmd::GetDevice,
                NLM_F_REQUEST | NLM_F_DUMP,
            )
            .await
            .with_context(|| format!("reading {DEVICE}"))?;
        Ok(device_from(&messages))
    }

    /// Sets the private key and the port of the device with interface index `index`.
    ///
    /// # Errors
    ///
    /// Returns netlink failures.
    pub async fn configure(
        &mut self,
        index: u32,
        key: &PrivateKey,
        port: u16,
    ) -> anyhow::Result<()> {
        self.request(
            vec![
                WireguardAttribute::IfIndex(index),
                WireguardAttribute::PrivateKey(key.0),
                WireguardAttribute::ListenPort(port),
            ],
            WireguardCmd::SetDevice,
            NLM_F_REQUEST | NLM_F_ACK,
        )
        .await
        .with_context(|| format!("setting the key and port {port} of {DEVICE}"))?;
        Ok(())
    }

    /// Applies `plan` to the device with interface index `index`.
    ///
    /// # Errors
    ///
    /// Returns the first netlink failure.
    pub async fn apply(&mut self, index: u32, plan: &PeerPlan) -> anyhow::Result<()> {
        let peers: Vec<WireguardPeer> = plan
            .remove
            .iter()
            .map(|key| {
                WireguardPeer(vec![
                    WireguardPeerAttribute::PublicKey(*key),
                    WireguardPeerAttribute::Flags(WireguardPeerFlags::RemoveMe),
                ])
            })
            .chain(plan.set.iter().map(peer_attributes))
            .collect();
        for batch in peers.chunks(PEERS_PER_MESSAGE) {
            self.request(
                vec![
                    WireguardAttribute::IfIndex(index),
                    WireguardAttribute::Peers(batch.to_vec()),
                ],
                WireguardCmd::SetDevice,
                NLM_F_REQUEST | NLM_F_ACK,
            )
            .await
            .with_context(|| format!("setting the peers of {DEVICE}"))?;
        }
        Ok(())
    }
}

fn peer_attributes(peer: &Peer) -> WireguardPeer {
    let mut attributes = vec![
        WireguardPeerAttribute::PublicKey(peer.key),
        WireguardPeerAttribute::Flags(WireguardPeerFlags::ReplaceAllowedIps),
    ];
    if let Some(endpoint) = peer.endpoint {
        attributes.push(WireguardPeerAttribute::Endpoint(SocketAddr::V4(endpoint)));
    }
    attributes.push(WireguardPeerAttribute::AllowedIps(
        peer.allowed
            .iter()
            .map(|net| {
                WireguardAllowedIp(vec![
                    WireguardAllowedIpAttr::Family(match net {
                        IpNet::V4(_) => WireguardAddressFamily::Ipv4,
                        IpNet::V6(_) => WireguardAddressFamily::Ipv6,
                    }),
                    WireguardAllowedIpAttr::IpAddr(net.addr()),
                    WireguardAllowedIpAttr::Cidr(net.prefix_len()),
                ])
            })
            .collect(),
    ));
    WireguardPeer(attributes)
}

/// The device from the messages of one dump. A device with many peers comes in several
/// messages, and one peer's allowed addresses may continue in the next.
fn device_from(messages: &[WireguardMessage]) -> Device {
    let mut device = Device::default();
    let mut peers: BTreeMap<Key, Peer> = BTreeMap::new();
    let mut order: Vec<Key> = Vec::new();
    for message in messages {
        for attribute in &message.attributes {
            match attribute {
                WireguardAttribute::PrivateKey(k) if *k != [0; 32] => {
                    device.private = Some(PrivateKey(*k));
                }
                WireguardAttribute::PublicKey(k) if *k != [0; 32] => device.public = Some(*k),
                WireguardAttribute::ListenPort(p) => device.port = *p,
                WireguardAttribute::Peers(list) => {
                    for peer in list {
                        let Some(key) = peer.iter().find_map(|a| match a {
                            WireguardPeerAttribute::PublicKey(k) => Some(*k),
                            _ => None,
                        }) else {
                            continue;
                        };
                        let entry = peers.entry(key).or_insert_with(|| {
                            order.push(key);
                            Peer {
                                key,
                                endpoint: None,
                                allowed: BTreeSet::new(),
                            }
                        });
                        for a in peer.iter() {
                            match a {
                                WireguardPeerAttribute::Endpoint(SocketAddr::V4(e)) => {
                                    entry.endpoint = Some(*e);
                                }
                                WireguardPeerAttribute::AllowedIps(ips) => {
                                    entry
                                        .allowed
                                        .extend(ips.iter().filter_map(|ip| allowed(ip)));
                                }
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
    device.peers = order.iter().filter_map(|k| peers.remove(k)).collect();
    device
}

fn allowed(ip: &[WireguardAllowedIpAttr]) -> Option<IpNet> {
    let mut addr = None;
    let mut cidr = None;
    for a in ip {
        match a {
            WireguardAllowedIpAttr::IpAddr(ip) => addr = Some(*ip),
            WireguardAllowedIpAttr::Cidr(c) => cidr = Some(*c),
            _ => {}
        }
    }
    IpNet::new(addr?, cidr?).ok()
}

/// Whether `link` is a WireGuard device.
#[must_use]
pub fn is_wireguard(link: &LinkMessage) -> bool {
    link.attributes.iter().any(|a| {
        matches!(a, LinkAttribute::LinkInfo(infos)
            if infos.iter().any(|i| matches!(i, LinkInfo::Kind(InfoKind::Wireguard))))
    })
}

/// The device as [`ensure`] left it.
#[derive(Debug, Clone)]
pub struct Ready {
    /// Its interface index.
    pub index: u32,
    /// The node's public key.
    pub public: Key,
    /// Its peers.
    pub peers: Vec<Peer>,
}

/// Makes the WireGuard device exist, up, with MTU `mtu`, `address` (and `address6`) as its
/// only addresses,
/// `key` as private key and listening on `port`. A device of that name of another kind is
/// replaced; the peers of an existing device are kept.
///
/// # Errors
///
/// Returns the first netlink failure, naming what was being done.
pub async fn ensure(
    handle: &Handle,
    wireguard: &mut WireGuard,
    port: u16,
    mtu: u32,
    address: Ipv4Addr,
    address6: Option<Ipv6Addr>,
    key: &PrivateKey,
) -> anyhow::Result<Ready> {
    let mut link = overlay::find(handle, DEVICE).await?;
    if let Some(existing) = link.as_ref().filter(|l| !is_wireguard(l)) {
        info!(device = DEVICE, "replacing an interface of another kind");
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
                LinkMessageBuilder::<LinkWireguard>::new(DEVICE)
                    .mtu(mtu)
                    .build(),
            )
            .execute()
            .await
            .with_context(|| format!("creating {DEVICE} (WireGuard)"))?;
        info!(device = DEVICE, port, mtu, "created the WireGuard device");
        overlay::find(handle, DEVICE)
            .await?
            .with_context(|| format!("{DEVICE} is missing after it was created"))?
    };
    let index = overlay::settle(handle, &link, mtu, address, address6).await?;
    let mut device = wireguard.get(index).await?;
    if device.private.as_ref() != Some(key) || device.port != port {
        wireguard.configure(index, key, port).await?;
        device = wireguard.get(index).await?;
        if device.port != port {
            bail!("{DEVICE} listens on {} instead of {port}", device.port);
        }
    }
    let public = device
        .public
        .with_context(|| format!("{DEVICE} reports no public key"))?;
    Ok(Ready {
        index,
        public,
        peers: device.peers,
    })
}

/// Deletes the WireGuard device, and with it its routes. Returns whether there was one.
///
/// # Errors
///
/// Returns netlink failures.
pub async fn remove(handle: &Handle) -> anyhow::Result<bool> {
    overlay::delete(handle, DEVICE).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{NodeAddress, NodeSpec, NodeStatus};
    use kube::api::ObjectMeta;
    use rtnetlink::packet_core::{Emitable, ParseableParametrized};
    use std::os::unix::fs::PermissionsExt;

    fn node(name: &str, cidr: &str, ip: &str, key: Option<&str>) -> Node {
        Node {
            metadata: ObjectMeta {
                name: Some(name.into()),
                annotations: key.map(|k| [(ANNOTATION.to_string(), k.to_string())].into()),
                ..ObjectMeta::default()
            },
            spec: Some(NodeSpec {
                pod_cidr: Some(cidr.into()),
                ..NodeSpec::default()
            }),
            status: Some(NodeStatus {
                addresses: Some(vec![NodeAddress {
                    type_: "InternalIP".into(),
                    address: ip.into(),
                }]),
                ..NodeStatus::default()
            }),
        }
    }

    fn key(byte: u8) -> Key {
        [byte; 32]
    }

    fn peer(k: u8, ip: &str, cidr: &str) -> Peer {
        Peer {
            key: key(k),
            endpoint: Some(SocketAddrV4::new(ip.parse().unwrap(), 51871)),
            allowed: BTreeSet::from([cidr.parse().unwrap()]),
        }
    }

    #[test]
    fn keys_round_trip_and_bad_ones_are_refused() {
        let text = encode(&key(7));
        assert_eq!(text.len(), 44);
        assert_eq!(decode(&format!(" {text}\n")), Some(key(7)));
        assert_eq!(decode(&encode(&[0; 32])), None);
        assert_eq!(decode("AAAA"), None);
        assert_eq!(decode("not base64!"), None);
        let clamped = clamp([0xff; 32]);
        assert_eq!(clamped[0], 0xf8);
        assert_eq!(clamped[31], 0x7f);
        assert_eq!(format!("{:?}", PrivateKey(key(1))), "PrivateKey(..)");
    }

    #[test]
    fn the_private_key_is_kept() {
        let dir = std::env::temp_dir().join(format!("plexus-wg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(KEY_FILE);
        let _ = std::fs::remove_file(&path);
        let (first, source) = load_key(&path).unwrap();
        assert_eq!(source, KeySource::Created);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(first.0[0] & 7, 0);
        let (again, source) = load_key(&path).unwrap();
        assert_eq!((again.clone(), source), (first.clone(), KeySource::Kept));
        std::fs::write(&path, "corrupt").unwrap();
        let (new, source) = load_key(&path).unwrap();
        assert_eq!(source, KeySource::Replaced);
        assert_ne!(new, first);
        assert_eq!(load_key(&path).unwrap(), (new, KeySource::Kept));
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(load_key(&path).unwrap().1, KeySource::Replaced);
        assert!(!path.with_extension("tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_readable_key_file_is_restricted() {
        let dir = std::env::temp_dir().join(format!("plexus-wg-mode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(KEY_FILE);
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let wide = std::fs::Permissions::from_mode(0o644);
        std::fs::write(&path, format!("{}\n", encode(&key(9)))).unwrap();
        std::fs::set_permissions(&path, wide.clone()).unwrap();
        let (kept, source) = load_key(&path).unwrap();
        assert_eq!((kept, source), (PrivateKey(key(9)), KeySource::Restricted));
        assert_eq!(mode(&path), 0o600);
        assert_eq!(load_key(&path).unwrap().1, KeySource::Kept);
        // A new key while a temporary file with a wider mode is left over.
        std::fs::write(&path, "corrupt").unwrap();
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, "old").unwrap();
        std::fs::set_permissions(&tmp, wide).unwrap();
        assert_eq!(load_key(&path).unwrap().1, KeySource::Replaced);
        assert_eq!(mode(&path), 0o600);
        assert!(!tmp.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn wireguard_peers_are_planned_from_the_nodes_keys() {
        let own = key(1);
        let nodes = [
            node("self", "10.244.0.0/24", "172.18.0.2", Some(&encode(&own))),
            node("b", "10.244.1.0/24", "172.18.0.3", Some(&encode(&key(2)))),
            node("c", "10.244.2.0/24", "172.18.0.4", Some(&encode(&key(3)))),
            node("d", "10.244.3.0/24", "172.18.0.5", None),
            node("e", "10.244.4.0/24", "172.18.0.6", Some(&encode(&own))),
            node("f", "10.244.5.0/24", "172.18.0.7", Some(&encode(&key(2)))),
            node("g", "10.244.6.0/24", "172.18.0.8", Some("short")),
            node("h", "10.244.7.0/24", "172.18.0.9", Some(&encode(&key(8)))),
        ];
        let (wanted, skipped) = wanted("self", &own, 51871, &nodes, None);
        assert_eq!(
            wanted,
            [
                peer(2, "172.18.0.3", "10.244.1.0/24"),
                peer(3, "172.18.0.4", "10.244.2.0/24"),
                peer(8, "172.18.0.9", "10.244.7.0/24"),
            ]
        );
        assert_eq!(
            skipped.iter().map(|s| s.node.as_str()).collect::<Vec<_>>(),
            ["e", "f", "g"]
        );
        assert!(skipped[0].reason.contains("own"));
        assert!(skipped[1].reason.contains("same"));
        // In the kernel: b current, c moved, x gone, d lost its key (never had a peer here).
        let current = [
            peer(2, "172.18.0.3", "10.244.1.0/24"),
            peer(3, "172.18.0.44", "10.244.2.0/24"),
            peer(9, "172.18.0.10", "10.244.9.0/24"),
            peer(4, "172.18.0.5", "10.244.3.0/24"),
        ];
        let plan = plan(&current, &wanted);
        assert_eq!(
            plan.set,
            [
                peer(3, "172.18.0.4", "10.244.2.0/24"),
                peer(8, "172.18.0.9", "10.244.7.0/24"),
            ]
        );
        assert_eq!(plan.remove, [key(9), key(4)]);
        assert!(super::plan(&wanted, &wanted).is_empty());
    }

    #[test]
    fn ipv6_pod_cidrs_join_the_allowed_addresses() {
        let own = key(1);
        let cluster6 = Some("fd00:10:244::/56".parse().unwrap());
        let mut b = node("b", "10.244.1.0/24", "172.18.0.3", Some(&encode(&key(2))));
        if let Some(spec) = b.spec.as_mut() {
            spec.pod_cidrs = Some(vec!["10.244.1.0/24".into(), "fd00:10:244:1::/64".into()]);
        }
        let c = node("c", "10.244.2.0/24", "172.18.0.4", Some(&encode(&key(3))));
        let (wanted, _) = wanted("self", &own, 51871, &[b.clone(), c], cluster6);
        let mut dual = peer(2, "172.18.0.3", "10.244.1.0/24");
        dual.allowed.insert("fd00:10:244:1::/64".parse().unwrap());
        assert_eq!(
            wanted,
            [dual.clone(), peer(3, "172.18.0.4", "10.244.2.0/24")]
        );
        // Without an IPv6 cluster CIDR the IPv6 pod CIDR is not allowed.
        let (single, _) = super::wanted("self", &own, 51871, &[b], None);
        assert_eq!(single, [peer(2, "172.18.0.3", "10.244.1.0/24")]);
        // Both families go to the kernel and read back.
        let set = peer_attributes(&dual);
        let message = WireguardMessage {
            cmd: WireguardCmd::GetDevice,
            attributes: vec![WireguardAttribute::Peers(vec![set])],
        };
        let genl = GenlMessage::from_payload(message);
        let mut bytes = vec![0; genl.buffer_len()];
        genl.emit(&mut bytes);
        let parsed = GenlMessage::<WireguardMessage>::parse_with_param(bytes.as_slice(), 0)
            .unwrap()
            .payload;
        assert_eq!(device_from(&[parsed]).peers, [dual]);
    }

    #[test]
    fn peers_are_read_back_across_messages() {
        let set = peer_attributes(&peer(2, "172.18.0.3", "10.244.1.0/24"));
        let first = WireguardMessage {
            cmd: WireguardCmd::GetDevice,
            attributes: vec![
                WireguardAttribute::IfIndex(9),
                WireguardAttribute::PrivateKey(key(1)),
                WireguardAttribute::PublicKey(key(5)),
                WireguardAttribute::ListenPort(51871),
                WireguardAttribute::Peers(vec![set]),
            ],
        };
        // The same peer continues with another allowed address in the next message.
        let second = WireguardMessage {
            cmd: WireguardCmd::GetDevice,
            attributes: vec![WireguardAttribute::Peers(vec![WireguardPeer(vec![
                WireguardPeerAttribute::PublicKey(key(2)),
                WireguardPeerAttribute::AllowedIps(vec![WireguardAllowedIp(vec![
                    WireguardAllowedIpAttr::Family(WireguardAddressFamily::Ipv4),
                    WireguardAllowedIpAttr::IpAddr("10.244.8.0".parse().unwrap()),
                    WireguardAllowedIpAttr::Cidr(24),
                ])]),
            ])])],
        };
        // As the kernel would send them.
        let parsed: Vec<WireguardMessage> = [first, second]
            .iter()
            .map(|m| {
                let genl = GenlMessage::from_payload(m.clone());
                let mut bytes = vec![0; genl.buffer_len()];
                genl.emit(&mut bytes);
                GenlMessage::<WireguardMessage>::parse_with_param(bytes.as_slice(), 0)
                    .unwrap()
                    .payload
            })
            .collect();
        let device = device_from(&parsed);
        assert_eq!(device.port, 51871);
        assert_eq!(device.public, Some(key(5)));
        assert_eq!(device.private, Some(PrivateKey(key(1))));
        let mut expected = peer(2, "172.18.0.3", "10.244.1.0/24");
        expected.allowed.insert("10.244.8.0/24".parse().unwrap());
        assert_eq!(device.peers, [expected]);
    }
}
