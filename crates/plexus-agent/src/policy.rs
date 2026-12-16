//! Network policy, from Kubernetes objects to the entries of the datapath's maps. Pure, so it
//! is tested without a cluster or a kernel.
//!
//! Peers are judged by identity: every distinct label set (the pod's labels, its namespace's
//! labels and the namespace) is one identity, numbered by this node's agent. The kernel maps
//! pod addresses to identities (`IDENTITIES`), address-block prefixes to identities
//! (`CIDRS`) and looks up allowed identity, protocol and port blocks per pod interface and
//! direction (`POLICY`). IPv6 addresses and prefixes go to maps of their own (`IDENTITIES6`,
//! `CIDRS6`, `ENDPOINTS6`); identities and rules are shared by both families.
//! `bpf/datapath.bpf.c` reads what [`compute`] produces.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use ipnet::IpNet;
use k8s_openapi::api::core::v1 as core;
use k8s_openapi::api::discovery::v1::EndpointSlice;
use k8s_openapi::api::networking::v1 as networking;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;

/// Labels, sorted.
pub type Labels = BTreeMap<String, String>;

/// The identity in rules that matches every peer.
pub const ANY: u32 = 0;
/// The identity of the node's own addresses, always allowed.
pub const HOST: u32 = 1;
/// The first number the agent hands out; lower ones are reserved.
pub const FIRST_IDENTITY: u32 = 256;

/// `ENDPOINTS` flag: the pod is isolated for egress.
pub const ISOLATED_EGRESS: u32 = 1;
/// `ENDPOINTS` flag: the pod is isolated for ingress.
pub const ISOLATED_INGRESS: u32 = 2;

/// IP protocol numbers network policies name.
pub const TCP: u8 = 6;
/// UDP.
pub const UDP: u8 = 17;
/// SCTP.
pub const SCTP: u8 = 132;

/// The namespace label the control plane sets to the namespace's name.
const NAMESPACE_NAME: &str = "kubernetes.io/metadata.name";

/// Which way a rule applies, as the kernel numbers it: rules for packets the pod sends
/// (egress) are 0, for packets it receives (ingress) 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
    /// The pod sends.
    Egress = 0,
    /// The pod receives.
    Ingress = 1,
}

/// A label selector. An empty one matches everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selector {
    labels: Labels,
    expressions: Vec<Expression>,
    /// Set for a selector Kubernetes would not accept, which then matches nothing.
    invalid: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Expression {
    In(String, BTreeSet<String>),
    NotIn(String, BTreeSet<String>),
    Exists(String),
    DoesNotExist(String),
}

impl Selector {
    /// A selector from its Kubernetes form.
    #[must_use]
    pub fn from_k8s(selector: &LabelSelector) -> Self {
        let mut invalid = false;
        let expressions = selector
            .match_expressions
            .iter()
            .flatten()
            .filter_map(|e| {
                let values: BTreeSet<String> = e.values.iter().flatten().cloned().collect();
                let key = e.key.clone();
                let expression = match e.operator.as_str() {
                    "In" if !values.is_empty() => Expression::In(key, values),
                    "NotIn" if !values.is_empty() => Expression::NotIn(key, values),
                    "Exists" if values.is_empty() => Expression::Exists(key),
                    "DoesNotExist" if values.is_empty() => Expression::DoesNotExist(key),
                    _ => {
                        invalid = true;
                        return None;
                    }
                };
                Some(expression)
            })
            .collect();
        Self {
            labels: selector.match_labels.clone().unwrap_or_default(),
            expressions,
            invalid,
        }
    }

    /// A selector requiring these labels.
    #[must_use]
    pub fn labels(labels: &[(&str, &str)]) -> Self {
        Self {
            labels: labels
                .iter()
                .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
                .collect(),
            ..Self::default()
        }
    }

    /// Whether the labels satisfy every requirement.
    #[must_use]
    pub fn matches(&self, labels: &Labels) -> bool {
        !self.invalid
            && self
                .labels
                .iter()
                .all(|(k, v)| labels.get(k).is_some_and(|have| have == v))
            && self.expressions.iter().all(|e| match e {
                Expression::In(k, values) => labels.get(k).is_some_and(|v| values.contains(v)),
                Expression::NotIn(k, values) => labels.get(k).is_none_or(|v| !values.contains(v)),
                Expression::Exists(k) => labels.contains_key(k),
                Expression::DoesNotExist(k) => !labels.contains_key(k),
            })
    }
}

/// A port a container declares, for named ports in rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedPort {
    /// Its name.
    pub name: String,
    /// IP protocol number.
    pub protocol: u8,
    /// The number.
    pub port: u16,
}

/// A pod as policies see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pod {
    /// Namespace.
    pub namespace: String,
    /// Name.
    pub name: String,
    /// Labels.
    pub labels: Labels,
    /// Its IPv4 address, once it has one.
    pub ip: Option<Ipv4Addr>,
    /// Its IPv6 address, in a dual-stack cluster.
    pub ip6: Option<Ipv6Addr>,
    /// Named container ports.
    pub ports: Vec<NamedPort>,
}

impl Pod {
    /// A pod from its Kubernetes object. Host-network pods and pods that have finished are
    /// left out: the first use their node's address and the second hold none.
    #[must_use]
    pub fn from_k8s(pod: &core::Pod) -> Option<Self> {
        let spec = pod.spec.as_ref()?;
        if spec.host_network == Some(true) {
            return None;
        }
        let status = pod.status.as_ref();
        if matches!(
            status.and_then(|s| s.phase.as_deref()),
            Some("Succeeded" | "Failed")
        ) {
            return None;
        }
        let addresses: Vec<IpAddr> = status.map_or_else(Vec::new, |s| {
            s.pod_ips
                .iter()
                .flatten()
                .map(|p| p.ip.as_str())
                .chain(s.pod_ip.as_deref())
                .filter_map(|ip| ip.parse::<IpAddr>().ok())
                .collect()
        });
        let ip = addresses.iter().find_map(|ip| match ip {
            IpAddr::V4(v4) => Some(*v4),
            IpAddr::V6(_) => None,
        });
        let ip6 = addresses.iter().find_map(|ip| match ip {
            IpAddr::V6(v6) => Some(*v6),
            IpAddr::V4(_) => None,
        });
        let ports = spec
            .containers
            .iter()
            .chain(spec.init_containers.iter().flatten())
            .flat_map(|c| c.ports.iter().flatten())
            .filter_map(|p| {
                Some(NamedPort {
                    name: p.name.clone()?,
                    protocol: protocol(p.protocol.as_deref())?,
                    port: u16::try_from(p.container_port).ok()?,
                })
            })
            .collect();
        Some(Self {
            namespace: pod.metadata.namespace.clone()?,
            name: pod.metadata.name.clone()?,
            labels: pod.metadata.labels.clone().unwrap_or_default(),
            ip,
            ip6,
            ports,
        })
    }
}

/// One end a rule allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Peer {
    /// Pods matching `pods` (all if `None`) in namespaces matching `namespaces` (the policy's
    /// own if `None`).
    Pods {
        /// Namespace selector.
        namespaces: Option<Selector>,
        /// Pod selector.
        pods: Option<Selector>,
    },
    /// Addresses in `cidr` outside every `except`, of the block's family only.
    Block {
        /// The block.
        cidr: IpNet,
        /// Exceptions inside it.
        except: Vec<IpNet>,
    },
}

/// A port, by number or name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortRef {
    /// A number, with an optional last port of a range.
    Number(u16, Option<u16>),
    /// A container port's name.
    Name(String),
}

/// The ports a rule allows for one protocol: all of them, or one or a range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortSpec {
    /// IP protocol number.
    pub protocol: u8,
    /// `None` for every port of the protocol.
    pub port: Option<PortRef>,
}

/// One rule: peers (`None` for every peer) and ports (empty for every port and protocol).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rule {
    /// Allowed peers.
    pub peers: Option<Vec<Peer>>,
    /// Allowed ports.
    pub ports: Vec<PortSpec>,
}

/// A network policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// Its namespace, where it selects pods.
    pub namespace: String,
    /// Its name.
    pub name: String,
    /// The pods it applies to.
    pub selector: Selector,
    /// Ingress rules, if it applies to ingress.
    pub ingress: Option<Vec<Rule>>,
    /// Egress rules, if it applies to egress.
    pub egress: Option<Vec<Rule>>,
}

impl Policy {
    /// A policy from its Kubernetes object. Parts the API server would have refused, such as
    /// an unparsable address block, allow nothing.
    #[must_use]
    pub fn from_k8s(policy: &networking::NetworkPolicy) -> Option<Self> {
        let spec = policy.spec.as_ref()?;
        let types = spec.policy_types.clone().unwrap_or_default();
        let (ingress, egress) = if types.is_empty() {
            (true, spec.egress.as_ref().is_some_and(|e| !e.is_empty()))
        } else {
            (
                types.iter().any(|t| t == "Ingress"),
                types.iter().any(|t| t == "Egress"),
            )
        };
        let rules = |peers: Vec<Option<&Vec<networking::NetworkPolicyPeer>>>,
                     ports: Vec<Option<&Vec<networking::NetworkPolicyPort>>>| {
            peers
                .into_iter()
                .zip(ports)
                .map(|(peers, ports)| Rule {
                    peers: peers
                        .filter(|p| !p.is_empty())
                        .map(|p| p.iter().filter_map(peer).collect()),
                    ports: ports.into_iter().flatten().filter_map(port).collect(),
                })
                .collect::<Vec<_>>()
        };
        let ingress_rules = spec.ingress.iter().flatten();
        let egress_rules = spec.egress.iter().flatten();
        Some(Self {
            namespace: policy.metadata.namespace.clone()?,
            name: policy.metadata.name.clone()?,
            selector: spec
                .pod_selector
                .as_ref()
                .map_or_else(Selector::default, Selector::from_k8s),
            ingress: ingress.then(|| {
                rules(
                    ingress_rules.clone().map(|r| r.from.as_ref()).collect(),
                    ingress_rules.map(|r| r.ports.as_ref()).collect(),
                )
            }),
            egress: egress.then(|| {
                rules(
                    egress_rules.clone().map(|r| r.to.as_ref()).collect(),
                    egress_rules.map(|r| r.ports.as_ref()).collect(),
                )
            }),
        })
    }
}

/// A peer that cannot be understood allows nothing: a selector that matches nothing.
fn peer(peer: &networking::NetworkPolicyPeer) -> Option<Peer> {
    if let Some(block) = &peer.ip_block {
        let Ok(cidr) = block.cidr.parse::<IpNet>() else {
            return None;
        };
        let except = block
            .except
            .iter()
            .flatten()
            .filter_map(|e| e.parse::<IpNet>().ok())
            .map(|e| e.trunc())
            .collect();
        return Some(Peer::Block {
            cidr: cidr.trunc(),
            except,
        });
    }
    if peer.namespace_selector.is_none() && peer.pod_selector.is_none() {
        return None;
    }
    Some(Peer::Pods {
        namespaces: peer.namespace_selector.as_ref().map(Selector::from_k8s),
        pods: peer.pod_selector.as_ref().map(Selector::from_k8s),
    })
}

fn port(port: &networking::NetworkPolicyPort) -> Option<PortSpec> {
    let protocol = protocol(port.protocol.as_deref())?;
    let end = port.end_port.and_then(|e| u16::try_from(e).ok());
    let port = match &port.port {
        None => None,
        Some(IntOrString::Int(n)) => Some(PortRef::Number(u16::try_from(*n).ok()?, end)),
        Some(IntOrString::String(name)) => Some(PortRef::Name(name.clone())),
    };
    Some(PortSpec { protocol, port })
}

/// The target port an endpoint slice gives the Service port named `name`, as kube-proxy reads
/// it: a slice port with that name and protocol and a number other than 0.
pub(crate) fn slice_port(slice: &EndpointSlice, name: &str, proto: u8) -> Option<u16> {
    slice.ports.iter().flatten().find_map(|p| {
        (p.name.as_deref() == Some(name) && protocol(p.protocol.as_deref()) == Some(proto))
            .then_some(p.port)
            .flatten()
            .and_then(|n| u16::try_from(n).ok())
            .filter(|&n| n != 0)
    })
}

/// The protocol number for a Kubernetes protocol name; TCP when unset.
pub(crate) fn protocol(name: Option<&str>) -> Option<u8> {
    match name.unwrap_or("TCP") {
        "TCP" => Some(TCP),
        "UDP" => Some(UDP),
        "SCTP" => Some(SCTP),
        _ => None,
    }
}

/// A Service port and the ready backends behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServicePort {
    /// IP protocol number.
    pub protocol: u8,
    /// The port on the cluster IP.
    pub port: u16,
    /// The backends' addresses, of both families, and target ports.
    pub backends: Vec<(IpAddr, u16)>,
}

/// A Service with a cluster IP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Namespace.
    pub namespace: String,
    /// Name.
    pub name: String,
    /// Its cluster IPs, at most one per family.
    pub ips: Vec<IpAddr>,
    /// Its ports with their backends.
    pub ports: Vec<ServicePort>,
}

impl Service {
    /// A Service from its object and its endpoint slices, with the backends kube-proxy would
    /// use: the ready ones, or the serving terminating ones when none is ready. Like
    /// kube-proxy, it ignores slice ports without a name or a number, or numbered 0. `None`
    /// for Services without a cluster IP.
    #[must_use]
    pub fn from_k8s(service: &core::Service, slices: &[&EndpointSlice]) -> Option<Self> {
        let spec = service.spec.as_ref()?;
        let mut ips: Vec<IpAddr> = Vec::new();
        for ip in spec
            .cluster_ips
            .iter()
            .flatten()
            .chain(spec.cluster_ip.as_ref())
            .filter_map(|ip| ip.parse::<IpAddr>().ok())
        {
            if !ips.iter().any(|known| known.is_ipv4() == ip.is_ipv4()) {
                ips.push(ip);
            }
        }
        if ips.is_empty() {
            return None;
        }
        let ports = spec
            .ports
            .iter()
            .flatten()
            .filter_map(|sp| {
                let proto = protocol(sp.protocol.as_deref())?;
                let name = sp.name.clone().unwrap_or_default();
                let mut ready = Vec::new();
                let mut serving = Vec::new();
                for slice in slices
                    .iter()
                    .filter(|s| s.address_type == "IPv4" || s.address_type == "IPv6")
                {
                    let Some(number) = slice_port(slice, &name, proto) else {
                        continue;
                    };
                    for endpoint in &slice.endpoints {
                        let conditions = endpoint.conditions.as_ref();
                        let is_ready = conditions.and_then(|c| c.ready).unwrap_or(true);
                        let is_serving = conditions.and_then(|c| c.serving).unwrap_or(is_ready);
                        for address in &endpoint.addresses {
                            let Ok(address) = address.parse::<IpAddr>() else {
                                continue;
                            };
                            if is_ready {
                                ready.push((address, number));
                            } else if is_serving {
                                serving.push((address, number));
                            }
                        }
                    }
                }
                let mut backends = if ready.is_empty() { serving } else { ready };
                backends.sort_unstable();
                backends.dedup();
                Some(ServicePort {
                    protocol: proto,
                    port: u16::try_from(sp.port).ok()?,
                    backends,
                })
            })
            .collect();
        Some(Self {
            namespace: service.metadata.namespace.clone()?,
            name: service.metadata.name.clone()?,
            ips,
            ports,
        })
    }
}

/// What the cluster holds, as policies see it.
#[derive(Debug, Clone, Default)]
pub struct Cluster {
    /// Pods with their labels and addresses.
    pub pods: Vec<Pod>,
    /// Namespaces and their labels.
    pub namespaces: BTreeMap<String, Labels>,
    /// Network policies.
    pub policies: Vec<Policy>,
    /// Services with cluster IPs.
    pub services: Vec<Service>,
}

/// A pod interface on this node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Local {
    /// The host side's interface index.
    pub ifindex: u32,
    /// The pod's address, from the agent's leases.
    pub ip: Option<Ipv4Addr>,
    /// The pod's IPv6 address, from the agent's leases.
    pub ip6: Option<Ipv6Addr>,
    /// The pod's namespace and name, when the plugin was told.
    pub pod: Option<(String, String)>,
}

/// What a number stands for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum IdentityKey {
    /// Pods with these labels in this namespace, whose labels are `namespace_labels`.
    Labels {
        /// Namespace.
        namespace: String,
        /// The pods' labels.
        labels: Labels,
        /// The namespace's labels.
        namespace_labels: Labels,
    },
    /// A Service's cluster IP of one family.
    Service {
        /// Namespace.
        namespace: String,
        /// Name.
        name: String,
        /// Whether it is the IPv6 cluster IP.
        ipv6: bool,
    },
    /// The addresses whose longest matching prefix is this one.
    Prefix(IpNet),
}

/// The agent's identity numbers. A number is never given to another key while the agent
/// runs, so the maps never read an old entry with a new meaning.
#[derive(Debug, Clone)]
pub struct Numbering {
    next: u32,
    assigned: HashMap<IdentityKey, u32>,
}

impl Numbering {
    /// Numbering that starts above `largest_in_use`, the largest number the maps hold.
    #[must_use]
    pub fn above(largest_in_use: u32) -> Self {
        Self {
            next: largest_in_use.saturating_add(1).max(FIRST_IDENTITY),
            assigned: HashMap::new(),
        }
    }

    fn number(&mut self, key: &IdentityKey) -> u32 {
        if let Some(&n) = self.assigned.get(key) {
            return n;
        }
        let n = self.next;
        self.next = self.next.saturating_add(1);
        self.assigned.insert(key.clone(), n);
        n
    }

    /// Forgets keys that are no longer used. Their numbers are not handed out again.
    fn retain(&mut self, used: &HashSet<IdentityKey>) {
        self.assigned.retain(|k, _| used.contains(k));
    }
}

/// A pod interface's entry: its IPv4 address (unspecified if unknown) and isolation flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Endpoint {
    /// The pod's IPv4 address; packets it sends from another are dropped.
    pub addr: Ipv4Addr,
    /// [`ISOLATED_EGRESS`] and [`ISOLATED_INGRESS`].
    pub flags: u32,
}

/// One allowed peer identity at one pod interface, in one direction, for some ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RuleKey {
    /// The host side's interface index.
    pub ifindex: u32,
    /// The peer's identity.
    pub identity: u32,
    /// Which way.
    pub direction: Direction,
    /// The protocol, `None` for every protocol.
    pub protocol: Option<u8>,
    /// A block of ports: the first port and how many leading bits are fixed (16 for one
    /// port). `None` for every port of the protocol.
    pub ports: Option<(u16, u8)>,
}

impl RuleKey {
    /// The key's prefix length in the kernel's trie: interface, identity and direction are
    /// 72 bits, the protocol 8 and the port 16.
    #[must_use]
    pub fn prefix_len(&self) -> u32 {
        match (self.protocol, self.ports) {
            (None, _) => 72,
            (Some(_), None) => 80,
            (Some(_), Some((_, bits))) => 80 + u32::from(bits),
        }
    }

    /// Whether the key allows a packet of `protocol` to `port`.
    #[must_use]
    pub fn allows(&self, protocol: u8, port: u16) -> bool {
        match (self.protocol, self.ports) {
            (None, _) => true,
            (Some(p), None) => p == protocol,
            (Some(p), Some((base, bits))) => {
                let mask = if bits == 0 {
                    0
                } else {
                    u16::MAX << (16 - u32::from(bits.min(16)))
                };
                p == protocol && port & mask == base & mask
            }
        }
    }
}

/// Everything the datapath's policy maps should hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State {
    /// `ENDPOINTS`: pod interfaces.
    pub endpoints: BTreeMap<u32, Endpoint>,
    /// `ENDPOINTS6`: the IPv6 addresses of the pods that have one.
    pub endpoints6: BTreeMap<u32, Ipv6Addr>,
    /// `IDENTITIES` and `IDENTITIES6`: addresses of pods, Services and the node.
    pub identities: BTreeMap<IpAddr, u32>,
    /// `CIDRS` and `CIDRS6`: address-block prefixes.
    pub cidrs: BTreeMap<IpNet, u32>,
    /// `POLICY`: allowed peers.
    pub rules: BTreeSet<RuleKey>,
}

impl State {
    /// Pod interfaces isolated for egress and for ingress.
    #[must_use]
    pub fn isolated(&self) -> (usize, usize) {
        let count = |flag| {
            self.endpoints
                .values()
                .filter(|e| e.flags & flag != 0)
                .count()
        };
        (count(ISOLATED_EGRESS), count(ISOLATED_INGRESS))
    }
}

/// The ports a [`PortSpec`] covers: blocks of `(first port, fixed bits)`, or `None` for every
/// port of the protocol. A name resolves through `names`.
fn port_blocks(spec: &PortSpec, names: &[NamedPort]) -> Option<Vec<(u16, u8)>> {
    match &spec.port {
        None => None,
        Some(PortRef::Number(port, end)) => Some(blocks(*port, end.unwrap_or(*port).max(*port))),
        Some(PortRef::Name(name)) => Some(
            names
                .iter()
                .filter(|n| &n.name == name && n.protocol == spec.protocol)
                .map(|n| (n.port, 16))
                .collect(),
        ),
    }
}

/// The aligned blocks that cover `first..=last` exactly, at most 30.
#[must_use]
pub fn blocks(first: u16, last: u16) -> Vec<(u16, u8)> {
    let mut out = Vec::new();
    let mut start = u32::from(first);
    let end = u32::from(last);
    while start <= end {
        let mut size: u32 = 1;
        while start % (size * 2) == 0 && start + size * 2 - 1 <= end && size < 1 << 16 {
            size *= 2;
        }
        // size is a power of two up to 2^16, so its log fits in u8.
        let bits = 16 - u8::try_from(size.trailing_zeros()).unwrap_or(16);
        out.push((u16::try_from(start).unwrap_or(u16::MAX), bits));
        start += size;
    }
    out
}

/// One label set with its pods.
struct Group<'a> {
    number: u32,
    namespace: &'a str,
    labels: &'a Labels,
    namespace_labels: Labels,
    ports: Vec<NamedPort>,
}

/// The labels of a namespace, with its name label even if the namespace is not known yet.
fn namespace_labels(cluster: &Cluster, namespace: &str) -> Labels {
    let mut labels = cluster
        .namespaces
        .get(namespace)
        .cloned()
        .unwrap_or_default();
    labels
        .entry(NAMESPACE_NAME.into())
        .or_insert_with(|| namespace.into());
    labels
}

/// The map entries for `cluster`, for the pod interfaces in `local` and a node whose own
/// addresses are `host`. `numbering` keeps identity numbers stable between calls.
#[must_use]
pub fn compute(
    cluster: &Cluster,
    local: &[Local],
    host: &[IpAddr],
    numbering: &mut Numbering,
) -> State {
    let mut state = State::default();
    let mut used = HashSet::new();
    let groups = label_groups(cluster, local, numbering, &mut used, &mut state);
    for &ip in host {
        state.identities.insert(ip, HOST);
    }
    // One identity per cluster IP, so each family follows its own backends.
    let services: Vec<(&Service, bool, u32)> = cluster
        .services
        .iter()
        .flat_map(|s| s.ips.iter().map(move |ip| (s, *ip)))
        .map(|(s, ip)| {
            let key = IdentityKey::Service {
                namespace: s.namespace.clone(),
                name: s.name.clone(),
                ipv6: ip.is_ipv6(),
            };
            let number = numbering.number(&key);
            used.insert(key);
            state.identities.entry(ip).or_insert(number);
            (s, ip.is_ipv6(), number)
        })
        .collect();
    // Every address block and exception is a prefix with an identity.
    for policy in &cluster.policies {
        let rules = policy.ingress.iter().chain(policy.egress.iter()).flatten();
        for peer in rules.flat_map(|r| r.peers.iter().flatten()) {
            if let Peer::Block { cidr, except } = peer {
                for prefix in std::iter::once(cidr).chain(except) {
                    let key = IdentityKey::Prefix(*prefix);
                    let number = numbering.number(&key);
                    used.insert(key);
                    state.cidrs.insert(*prefix, number);
                }
            }
        }
    }
    let by_name: HashMap<(&str, &str), &Pod> = cluster
        .pods
        .iter()
        .map(|p| ((p.namespace.as_str(), p.name.as_str()), p))
        .collect();
    for endpoint in local {
        let pod = endpoint
            .pod
            .as_ref()
            .and_then(|(ns, name)| by_name.get(&(ns.as_str(), name.as_str())).copied());
        let flags = pod.map_or(0, |pod| {
            endpoint_rules(&mut state, cluster, endpoint, pod, &groups, &services)
        });
        state.endpoints.insert(
            endpoint.ifindex,
            Endpoint {
                addr: endpoint.ip.unwrap_or(Ipv4Addr::UNSPECIFIED),
                flags,
            },
        );
        if let Some(ip6) = endpoint.ip6 {
            state.endpoints6.insert(endpoint.ifindex, ip6);
        }
    }
    numbering.retain(&used);
    state
}

/// Groups the pods that have an address by label set and maps their addresses of both
/// families to the group's identity. The agent's own leases give local pods their addresses
/// before the API does, and win over an address another pod object still claims.
fn label_groups<'a>(
    cluster: &'a Cluster,
    local: &[Local],
    numbering: &mut Numbering,
    used: &mut HashSet<IdentityKey>,
    state: &mut State,
) -> Vec<Group<'a>> {
    let local_ips: HashMap<(&str, &str), Vec<IpAddr>> = local
        .iter()
        .filter_map(|l| {
            let (ns, name) = l.pod.as_ref()?;
            let ips: Vec<IpAddr> =
                l.ip.map(IpAddr::V4)
                    .into_iter()
                    .chain(l.ip6.map(IpAddr::V6))
                    .collect();
            (!ips.is_empty()).then_some(((ns.as_str(), name.as_str()), ips))
        })
        .collect();
    let mut groups: Vec<Group<'a>> = Vec::new();
    let mut group_of: HashMap<IdentityKey, usize> = HashMap::new();
    let mut pods: Vec<&Pod> = cluster.pods.iter().collect();
    pods.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    for pod in pods {
        let name = (pod.namespace.as_str(), pod.name.as_str());
        let leased = local_ips.get(&name);
        let ips: Vec<IpAddr> = leased.cloned().unwrap_or_else(|| {
            pod.ip
                .map(IpAddr::V4)
                .into_iter()
                .chain(pod.ip6.map(IpAddr::V6))
                .collect()
        });
        if ips.is_empty() {
            continue;
        }
        let namespace_labels = namespace_labels(cluster, &pod.namespace);
        let key = IdentityKey::Labels {
            namespace: pod.namespace.clone(),
            labels: pod.labels.clone(),
            namespace_labels: namespace_labels.clone(),
        };
        let number = numbering.number(&key);
        let index = *group_of.entry(key.clone()).or_insert_with(|| {
            groups.push(Group {
                number,
                namespace: &pod.namespace,
                labels: &pod.labels,
                namespace_labels,
                ports: Vec::new(),
            });
            groups.len() - 1
        });
        groups[index].ports.extend(pod.ports.iter().cloned());
        used.insert(key);
        for ip in ips {
            if leased.is_some() || !state.identities.contains_key(&ip) {
                state.identities.insert(ip, number);
            }
        }
    }
    groups
}

/// Writes the rules of the policies that select `pod` on `endpoint` and returns its isolation
/// flags.
fn endpoint_rules(
    state: &mut State,
    cluster: &Cluster,
    endpoint: &Local,
    pod: &Pod,
    groups: &[Group<'_>],
    services: &[(&Service, bool, u32)],
) -> u32 {
    let selecting: Vec<&Policy> = cluster
        .policies
        .iter()
        .filter(|p| p.namespace == pod.namespace && p.selector.matches(&pod.labels))
        .collect();
    let mut flags = 0;
    for (direction, flag) in [
        (Direction::Egress, ISOLATED_EGRESS),
        (Direction::Ingress, ISOLATED_INGRESS),
    ] {
        let lists: Vec<&Vec<Rule>> = selecting
            .iter()
            .filter_map(|p| match direction {
                Direction::Egress => p.egress.as_ref(),
                Direction::Ingress => p.ingress.as_ref(),
            })
            .collect();
        // A policy for this direction isolates the pod, even with no rules at all.
        if lists.is_empty() {
            continue;
        }
        flags |= flag;
        for rule in lists.into_iter().flatten() {
            allow(state, endpoint.ifindex, direction, rule, pod, groups);
        }
    }
    if flags & ISOLATED_EGRESS != 0 {
        allow_services(state, endpoint, services);
    }
    flags
}

/// Adds the keys for one rule of `pod`, whose host interface is `ifindex`.
fn allow(
    state: &mut State,
    ifindex: u32,
    direction: Direction,
    rule: &Rule,
    pod: &Pod,
    groups: &[Group<'_>],
) {
    // Peers: identities with the ports they name, or ANY.
    let mut peers: Vec<(u32, &[NamedPort])> = Vec::new();
    match &rule.peers {
        None => {
            peers.push((ANY, &[]));
            // A named egress port resolves through the peer's own ports, so every pod
            // group that names it gets its own entry.
            for group in groups {
                peers.push((group.number, &group.ports));
            }
        }
        Some(list) => {
            for peer in list {
                match peer {
                    Peer::Pods {
                        namespaces,
                        pods: selector,
                    } => {
                        for group in groups {
                            let in_namespace = match namespaces {
                                None => group.namespace == pod.namespace,
                                Some(s) => s.matches(&group.namespace_labels),
                            };
                            let selected =
                                selector.as_ref().is_none_or(|s| s.matches(group.labels));
                            if in_namespace && selected {
                                peers.push((group.number, &group.ports));
                            }
                        }
                    }
                    Peer::Block { cidr, except } => {
                        for (prefix, &number) in &state.cidrs {
                            if cidr.contains(prefix) && !except.iter().any(|e| e.contains(prefix)) {
                                peers.push((number, &[]));
                            }
                        }
                    }
                }
            }
        }
    }
    for (identity, peer_ports) in peers {
        if rule.ports.is_empty() {
            if identity == ANY || rule.peers.is_some() {
                state.rules.insert(RuleKey {
                    ifindex,
                    identity,
                    direction,
                    protocol: None,
                    ports: None,
                });
            }
            continue;
        }
        for spec in &rule.ports {
            // Ingress names are the pod's own ports; egress names the peer's.
            let names = match direction {
                Direction::Ingress => pod.ports.as_slice(),
                Direction::Egress => peer_ports,
            };
            let is_named = matches!(spec.port, Some(PortRef::Name(_)));
            // Rules for every peer use ANY, except for named egress ports, which need the
            // peer's identity to resolve.
            let wanted = if rule.peers.is_some() {
                true
            } else if is_named && direction == Direction::Egress {
                identity != ANY
            } else {
                identity == ANY
            };
            if !wanted {
                continue;
            }
            let protocol = Some(spec.protocol);
            match port_blocks(spec, names) {
                None => {
                    state.rules.insert(RuleKey {
                        ifindex,
                        identity,
                        direction,
                        protocol,
                        ports: None,
                    });
                }
                Some(blocks) => {
                    for block in blocks {
                        state.rules.insert(RuleKey {
                            ifindex,
                            identity,
                            direction,
                            protocol,
                            ports: Some(block),
                        });
                    }
                }
            }
        }
    }
}

/// Whether the pod on `ifindex` may send `protocol` to `addr:port`, as the kernel decides it
/// for a new connection.
#[must_use]
pub fn allows(
    state: &State,
    ifindex: u32,
    direction: Direction,
    addr: impl Into<IpAddr>,
    protocol: u8,
    port: u16,
) -> bool {
    let addr = addr.into();
    let identity = state.identities.get(&addr).copied();
    if identity == Some(HOST) {
        return true;
    }
    let prefix = state
        .cidrs
        .iter()
        .filter(|(p, _)| p.contains(&addr))
        .max_by_key(|(p, _)| p.prefix_len())
        .map(|(_, &n)| n);
    let range = |identity: u32| {
        let low = RuleKey {
            ifindex,
            identity,
            direction,
            protocol: None,
            ports: None,
        };
        let high = RuleKey {
            protocol: Some(u8::MAX),
            ports: Some((u16::MAX, u8::MAX)),
            ..low
        };
        state
            .rules
            .range(low..=high)
            .any(|k| k.allows(protocol, port))
    };
    identity.is_some_and(|i| i != ANY && range(i)) || prefix.is_some_and(range) || range(ANY)
}

/// Allows each cluster IP's Service ports whose every backend of that family the egress rules
/// allow.
fn allow_services(state: &mut State, endpoint: &Local, services: &[(&Service, bool, u32)]) {
    let own = |addr: IpAddr| match addr {
        IpAddr::V4(v4) => Some(v4) == endpoint.ip,
        IpAddr::V6(v6) => Some(v6) == endpoint.ip6,
    };
    let mut keys = Vec::new();
    for (service, ipv6, identity) in services {
        for port in &service.ports {
            let mut backends = port
                .backends
                .iter()
                .filter(|(addr, _)| addr.is_ipv6() == *ipv6)
                .peekable();
            let allowed = backends.peek().is_some()
                && backends.all(|&(addr, number)| {
                    own(addr)
                        || allows(
                            state,
                            endpoint.ifindex,
                            Direction::Egress,
                            addr,
                            port.protocol,
                            number,
                        )
                });
            if allowed {
                keys.push(RuleKey {
                    ifindex: endpoint.ifindex,
                    identity: *identity,
                    direction: Direction::Egress,
                    protocol: Some(port.protocol),
                    ports: Some((port.port, 16)),
                });
            }
        }
    }
    state.rules.extend(keys);
}

/// One change to the maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Add an allowed peer.
    AddRule(RuleKey),
    /// Add or change a prefix's identity.
    SetCidr(IpNet, u32),
    /// Add or change an address's identity.
    SetIdentity(IpAddr, u32),
    /// Add or change a pod interface's IPv6 address.
    SetEndpoint6(u32, Ipv6Addr),
    /// Add or change a pod interface.
    SetEndpoint(u32, Endpoint),
    /// Remove a pod interface.
    RemoveEndpoint(u32),
    /// Remove a pod interface's IPv6 address.
    RemoveEndpoint6(u32),
    /// Remove an address.
    RemoveIdentity(IpAddr),
    /// Remove a prefix.
    RemoveCidr(IpNet),
    /// Remove an allowed peer.
    RemoveRule(RuleKey),
}

/// The changes that turn `current` into `desired`, ordered so that everything both allow
/// stays allowed while they are written: new rules and prefixes first, then addresses and
/// pod interfaces, then removals.
#[must_use]
pub fn changes(current: &State, desired: &State) -> Vec<Change> {
    let mut out = Vec::new();
    out.extend(
        desired
            .rules
            .difference(&current.rules)
            .map(|k| Change::AddRule(*k)),
    );
    out.extend(
        desired
            .cidrs
            .iter()
            .filter(|(k, v)| current.cidrs.get(k) != Some(v))
            .map(|(k, v)| Change::SetCidr(*k, *v)),
    );
    out.extend(
        desired
            .identities
            .iter()
            .filter(|(k, v)| current.identities.get(k) != Some(v))
            .map(|(k, v)| Change::SetIdentity(*k, *v)),
    );
    out.extend(
        desired
            .endpoints6
            .iter()
            .filter(|(k, v)| current.endpoints6.get(k) != Some(v))
            .map(|(k, v)| Change::SetEndpoint6(*k, *v)),
    );
    out.extend(
        desired
            .endpoints
            .iter()
            .filter(|(k, v)| current.endpoints.get(k) != Some(v))
            .map(|(k, v)| Change::SetEndpoint(*k, *v)),
    );
    out.extend(
        current
            .endpoints
            .keys()
            .filter(|k| !desired.endpoints.contains_key(k))
            .map(|k| Change::RemoveEndpoint(*k)),
    );
    out.extend(
        current
            .endpoints6
            .keys()
            .filter(|k| !desired.endpoints6.contains_key(k))
            .map(|k| Change::RemoveEndpoint6(*k)),
    );
    out.extend(
        current
            .identities
            .keys()
            .filter(|k| !desired.identities.contains_key(k))
            .map(|k| Change::RemoveIdentity(*k)),
    );
    out.extend(
        current
            .cidrs
            .keys()
            .filter(|k| !desired.cidrs.contains_key(k))
            .map(|k| Change::RemoveCidr(*k)),
    );
    out.extend(
        current
            .rules
            .difference(&desired.rules)
            .map(|k| Change::RemoveRule(*k)),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> Labels {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    fn pod(namespace: &str, name: &str, ip: [u8; 4], pairs: &[(&str, &str)]) -> Pod {
        Pod {
            namespace: namespace.into(),
            name: name.into(),
            labels: labels(pairs),
            ip: Some(Ipv4Addr::from(ip)),
            ip6: None,
            ports: Vec::new(),
        }
    }

    fn local(ifindex: u32, pod: &Pod) -> Local {
        Local {
            ifindex,
            ip: pod.ip,
            ip6: pod.ip6,
            pod: Some((pod.namespace.clone(), pod.name.clone())),
        }
    }

    fn policy(namespace: &str, selector: Selector) -> Policy {
        Policy {
            namespace: namespace.into(),
            name: "p".into(),
            selector,
            ingress: None,
            egress: None,
        }
    }

    fn tcp(port: u16) -> PortSpec {
        PortSpec {
            protocol: TCP,
            port: Some(PortRef::Number(port, None)),
        }
    }

    fn selector_json(json: &str) -> Selector {
        Selector::from_k8s(&serde_json::from_str(json).unwrap())
    }

    #[test]
    fn selectors_follow_kubernetes_rules() {
        let web = labels(&[("app", "web"), ("tier", "front")]);
        let db = labels(&[("app", "db")]);
        let bare = Labels::new();
        let check = |json: &str, want: [bool; 3]| {
            let s = selector_json(json);
            assert_eq!(
                [s.matches(&web), s.matches(&db), s.matches(&bare)],
                want,
                "{json}"
            );
        };
        check("{}", [true, true, true]);
        check(r#"{"matchLabels":{"app":"web"}}"#, [true, false, false]);
        check(
            r#"{"matchExpressions":[{"key":"app","operator":"In","values":["web","db"]}]}"#,
            [true, true, false],
        );
        check(
            r#"{"matchExpressions":[{"key":"app","operator":"NotIn","values":["web"]}]}"#,
            [false, true, true],
        );
        check(
            r#"{"matchExpressions":[{"key":"tier","operator":"Exists"}]}"#,
            [true, false, false],
        );
        check(
            r#"{"matchExpressions":[{"key":"tier","operator":"DoesNotExist"}]}"#,
            [false, true, true],
        );
        check(
            r#"{"matchLabels":{"app":"web"},"matchExpressions":[{"key":"tier","operator":"In","values":["back"]}]}"#,
            [false, false, false],
        );
        // Kubernetes refuses these; they match nothing.
        check(
            r#"{"matchExpressions":[{"key":"app","operator":"In","values":[]}]}"#,
            [false, false, false],
        );
        check(
            r#"{"matchExpressions":[{"key":"app","operator":"Gt","values":["1"]}]}"#,
            [false, false, false],
        );
    }

    #[test]
    fn pods_with_the_same_labels_share_an_identity() {
        let a = pod("ns", "a", [10, 244, 1, 2], &[("app", "web")]);
        let b = pod("ns", "b", [10, 244, 2, 2], &[("app", "web")]);
        let mut c = pod("ns", "c", [10, 244, 1, 3], &[("app", "db")]);
        let mut cluster = Cluster {
            pods: vec![a.clone(), b.clone(), c.clone()],
            ..Cluster::default()
        };
        let mut numbering = Numbering::above(0);
        let state = compute(&cluster, &[], &[], &mut numbering);
        let id = |s: &State, p: &Pod| s.identities[&IpAddr::from(p.ip.unwrap())];
        assert_eq!(id(&state, &a), id(&state, &b));
        assert_ne!(id(&state, &a), id(&state, &c));
        assert!(id(&state, &a) >= FIRST_IDENTITY);
        let old = id(&state, &c);
        c.labels = labels(&[("app", "cache")]);
        cluster.pods[2] = c.clone();
        let state = compute(&cluster, &[], &[], &mut numbering);
        let new = id(&state, &c);
        assert_ne!(new, old);
        // The old label set comes back: it gets a new number, never the freed one twice.
        c.labels = labels(&[("app", "db")]);
        cluster.pods[2] = c.clone();
        let state = compute(&cluster, &[], &[], &mut numbering);
        assert!(id(&state, &c) > new);
        assert!(state.identities.values().all(|&n| n != old));
        // A new agent numbers above the maps it inherits.
        assert_eq!(
            Numbering::above(900).number(&IdentityKey::Prefix("10.0.0.0/8".parse().unwrap())),
            901
        );
    }

    #[test]
    fn isolation_and_rules_follow_selecting_policies() {
        let server = pod("ns", "server", [10, 244, 1, 2], &[("app", "server")]);
        let client = pod("ns", "client", [10, 244, 1, 3], &[("role", "client")]);
        let other = pod("other", "client", [10, 244, 2, 3], &[("role", "client")]);
        let mut deny = policy("ns", Selector::labels(&[("app", "server")]));
        deny.ingress = Some(Vec::new());
        let mut allow = policy("ns", Selector::labels(&[("app", "server")]));
        allow.ingress = Some(vec![Rule {
            peers: Some(vec![Peer::Pods {
                namespaces: Some(Selector::labels(&[("team", "e2e")])),
                pods: Some(Selector::labels(&[("role", "client")])),
            }]),
            ports: vec![tcp(8080)],
        }]);
        let cluster = Cluster {
            pods: vec![server.clone(), client.clone(), other.clone()],
            namespaces: BTreeMap::from([("ns".into(), labels(&[("team", "e2e")]))]),
            policies: vec![deny, allow],
            services: Vec::new(),
        };
        let locals = [local(10, &server), local(11, &client)];
        let state = compute(
            &cluster,
            &locals,
            &[IpAddr::from([172, 18, 0, 2])],
            &mut Numbering::above(0),
        );
        assert_eq!(state.endpoints[&10].flags, ISOLATED_INGRESS);
        assert_eq!(
            state.endpoints[&11].flags, 0,
            "no policy selects the client"
        );
        assert_eq!(state.endpoints[&10].addr, server.ip.unwrap());
        let ingress =
            |addr: Ipv4Addr, port| allows(&state, 10, Direction::Ingress, addr, TCP, port);
        assert!(ingress(client.ip.unwrap(), 8080));
        assert!(
            !ingress(client.ip.unwrap(), 8081),
            "only the port the rule names"
        );
        assert!(
            !ingress(other.ip.unwrap(), 8080),
            "namespace without the label"
        );
        assert!(
            ingress(Ipv4Addr::new(172, 18, 0, 2), 22),
            "the node is always allowed"
        );
        assert_eq!(state.isolated(), (0, 1));
    }

    #[test]
    fn address_blocks_become_prefixes() {
        let client = pod("ns", "client", [10, 244, 1, 3], &[]);
        let server_a = pod("ns", "a", [10, 244, 1, 2], &[]);
        let server_b = pod("ns", "b", [10, 244, 2, 2], &[]);
        let mut p = policy("ns", Selector::default());
        p.egress = Some(vec![Rule {
            peers: Some(vec![Peer::Block {
                cidr: "10.244.0.0/16".parse().unwrap(),
                except: vec!["10.244.1.2/32".parse().unwrap()],
            }]),
            ports: Vec::new(),
        }]);
        let cluster = Cluster {
            pods: vec![client.clone(), server_a.clone(), server_b.clone()],
            policies: vec![p],
            ..Cluster::default()
        };
        let state = compute(
            &cluster,
            &[local(5, &client)],
            &[],
            &mut Numbering::above(0),
        );
        assert_eq!(state.cidrs.len(), 2);
        let egress = |addr: Ipv4Addr| allows(&state, 5, Direction::Egress, addr, UDP, 53);
        assert!(
            egress(server_b.ip.unwrap()),
            "a pod address inside the block"
        );
        assert!(!egress(server_a.ip.unwrap()), "the exception");
        assert!(!egress(Ipv4Addr::new(8, 8, 8, 8)), "outside the block");
    }

    #[test]
    fn named_ports_resolve_on_the_right_side() {
        let mut server = pod("ns", "server", [10, 244, 1, 2], &[("app", "server")]);
        server.ports = vec![NamedPort {
            name: "http".into(),
            protocol: TCP,
            port: 8080,
        }];
        let client = pod("ns", "client", [10, 244, 1, 3], &[("app", "client")]);
        let named = PortSpec {
            protocol: TCP,
            port: Some(PortRef::Name("http".into())),
        };
        let mut ingress = policy("ns", Selector::labels(&[("app", "server")]));
        ingress.ingress = Some(vec![Rule {
            peers: None,
            ports: vec![named.clone()],
        }]);
        let mut egress = policy("ns", Selector::labels(&[("app", "client")]));
        egress.egress = Some(vec![Rule {
            peers: None,
            ports: vec![named],
        }]);
        let cluster = Cluster {
            pods: vec![server.clone(), client.clone()],
            policies: vec![ingress, egress],
            ..Cluster::default()
        };
        let state = compute(
            &cluster,
            &[local(1, &server), local(2, &client)],
            &[],
            &mut Numbering::above(0),
        );
        let any_peer = Ipv4Addr::new(192, 0, 2, 1);
        assert!(allows(&state, 1, Direction::Ingress, any_peer, TCP, 8080));
        assert!(!allows(&state, 1, Direction::Ingress, any_peer, UDP, 8080));
        assert!(allows(
            &state,
            2,
            Direction::Egress,
            server.ip.unwrap(),
            TCP,
            8080
        ));
        assert!(
            !allows(&state, 2, Direction::Egress, any_peer, TCP, 8080),
            "no pod names it there"
        );
    }

    #[test]
    fn port_ranges_become_blocks() {
        assert_eq!(blocks(8080, 8080), vec![(8080, 16)]);
        assert_eq!(blocks(8000, 8003), vec![(8000, 14)]);
        assert_eq!(blocks(0, u16::MAX), vec![(0, 0)]);
        for (first, last) in [(8000, 8100), (1, 65534), (32768, 60999), (3, 3)] {
            let covered = blocks(first, last);
            assert!(covered.len() <= 30, "{first}-{last}: {}", covered.len());
            for port in 0..=u16::MAX {
                let key = |&(base, bits)| RuleKey {
                    ifindex: 0,
                    identity: 0,
                    direction: Direction::Ingress,
                    protocol: Some(TCP),
                    ports: Some((base, bits)),
                };
                let hit = covered.iter().map(key).any(|k| k.allows(TCP, port));
                assert_eq!(
                    hit,
                    (first..=last).contains(&port),
                    "{first}-{last} port {port}"
                );
            }
        }
        let key = RuleKey {
            ifindex: 0,
            identity: 0,
            direction: Direction::Egress,
            protocol: Some(TCP),
            ports: Some((8000, 14)),
        };
        assert_eq!(key.prefix_len(), 94);
        assert_eq!(
            RuleKey {
                protocol: None,
                ..key
            }
            .prefix_len(),
            72
        );
        assert_eq!(RuleKey { ports: None, ..key }.prefix_len(), 80);
    }

    fn service(name: &str, ip: [u8; 4], backends: &[(Ipv4Addr, u16)]) -> Service {
        Service {
            namespace: "ns".into(),
            name: name.into(),
            ips: vec![Ipv4Addr::from(ip).into()],
            ports: vec![ServicePort {
                protocol: TCP,
                port: 80,
                backends: backends.iter().map(|&(a, p)| (a.into(), p)).collect(),
            }],
        }
    }

    #[test]
    fn service_backends_decide_the_verdict() {
        let client = pod("ns", "client", [10, 244, 1, 3], &[("app", "client")]);
        let web1 = pod("ns", "web1", [10, 244, 1, 4], &[("app", "web")]);
        let web2 = pod("ns", "web2", [10, 244, 2, 4], &[("app", "web")]);
        let db = pod("ns", "db", [10, 244, 2, 5], &[("app", "db")]);
        let mut p = policy("ns", Selector::labels(&[("app", "client")]));
        p.egress = Some(vec![Rule {
            peers: Some(vec![Peer::Pods {
                namespaces: None,
                pods: Some(Selector::labels(&[("app", "web")])),
            }]),
            ports: vec![tcp(8080)],
        }]);
        let ip = |p: &Pod| p.ip.unwrap();
        let cluster = Cluster {
            pods: vec![client.clone(), web1.clone(), web2.clone(), db.clone()],
            policies: vec![p],
            services: vec![
                service(
                    "web",
                    [10, 96, 0, 10],
                    &[(ip(&web1), 8080), (ip(&web2), 8080)],
                ),
                service(
                    "mixed",
                    [10, 96, 0, 11],
                    &[(ip(&web1), 8080), (ip(&db), 8080)],
                ),
                service("self", [10, 96, 0, 12], &[(ip(&client), 9000)]),
                service("empty", [10, 96, 0, 13], &[]),
                service("wrong-port", [10, 96, 0, 14], &[(ip(&web1), 9090)]),
            ],
            ..Cluster::default()
        };
        let state = compute(
            &cluster,
            &[local(3, &client)],
            &[],
            &mut Numbering::above(0),
        );
        let to =
            |addr: [u8; 4]| allows(&state, 3, Direction::Egress, Ipv4Addr::from(addr), TCP, 80);
        assert!(to([10, 96, 0, 10]), "every backend allowed");
        assert!(!to([10, 96, 0, 11]), "one backend refused");
        assert!(to([10, 96, 0, 12]), "the pod itself");
        assert!(!to([10, 96, 0, 13]), "no backends");
        assert!(!to([10, 96, 0, 14]), "a port the rule does not allow");
    }

    #[test]
    fn endpoint_slice_ports_without_a_number_give_no_backends() {
        let service: core::Service = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "web"},
            "spec": {"clusterIP": "10.96.0.10", "ports": [{"name": "http", "port": 80}]}
        }))
        .unwrap();
        let unnamed: core::Service = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "plain"},
            "spec": {"clusterIP": "10.96.0.11", "ports": [{"port": 80}]}
        }))
        .unwrap();
        let slice = |port: serde_json::Value, addr: &str| -> EndpointSlice {
            serde_json::from_value(serde_json::json!({
                "metadata": {"namespace": "ns", "name": "web-1"},
                "addressType": "IPv4",
                "ports": [port],
                "endpoints": [{"addresses": [addr], "conditions": {"ready": true}}]
            }))
            .unwrap()
        };
        let no_number = slice(
            serde_json::json!({"name": "http", "protocol": "TCP"}),
            "10.244.1.4",
        );
        let zero = slice(
            serde_json::json!({"name": "http", "port": 0, "protocol": "TCP"}),
            "10.244.1.4",
        );
        let no_name = slice(
            serde_json::json!({"port": 8080, "protocol": "TCP"}),
            "10.244.1.4",
        );
        let usable = slice(
            serde_json::json!({"name": "http", "port": 8080, "protocol": "TCP"}),
            "10.244.2.4",
        );
        let backends = |service: &core::Service, slices: &[&EndpointSlice]| {
            Service::from_k8s(service, slices).unwrap().ports[0]
                .backends
                .clone()
        };
        assert_eq!(backends(&service, &[&no_number, &zero]), Vec::new());
        assert_eq!(
            backends(&unnamed, &[&no_name]),
            Vec::new(),
            "a missing name is not the empty name"
        );
        assert_eq!(
            backends(&service, &[&no_number, &zero, &usable]),
            vec![(IpAddr::from([10, 244, 2, 4]), 8080)]
        );
        // A client whose egress rules allow every pod still cannot use a port without backends.
        let client = pod("ns", "client", [10, 244, 1, 3], &[("app", "client")]);
        let web = pod("ns", "web", [10, 244, 1, 4], &[("app", "web")]);
        let mut p = policy("ns", Selector::labels(&[("app", "client")]));
        p.egress = Some(vec![Rule {
            peers: Some(vec![Peer::Pods {
                namespaces: None,
                pods: Some(Selector::default()),
            }]),
            ports: Vec::new(),
        }]);
        let cluster = Cluster {
            pods: vec![client.clone(), web],
            policies: vec![p],
            services: vec![
                Service::from_k8s(&service, &[&no_number, &zero]).unwrap(),
                Service::from_k8s(&unnamed, &[&no_name]).unwrap(),
            ],
            ..Cluster::default()
        };
        let state = compute(
            &cluster,
            &[local(3, &client)],
            &[],
            &mut Numbering::above(0),
        );
        let to =
            |addr: [u8; 4]| allows(&state, 3, Direction::Egress, Ipv4Addr::from(addr), TCP, 80);
        assert!(to([10, 244, 1, 4]), "the backend's own address is allowed");
        assert!(!to([10, 96, 0, 10]), "no backends without a number");
        assert!(!to([10, 96, 0, 11]), "no backends without a name");
    }

    #[test]
    fn a_policy_update_never_refuses_what_both_states_allow() {
        let rule = |identity| RuleKey {
            ifindex: 1,
            identity,
            direction: Direction::Ingress,
            protocol: None,
            ports: None,
        };
        let endpoint = |flags| Endpoint {
            addr: Ipv4Addr::new(10, 244, 1, 2),
            flags,
        };
        let old_addr = IpAddr::from([10, 244, 1, 3]);
        let old6: Ipv6Addr = "fd00:10:244:1::3".parse().unwrap();
        let current = State {
            endpoints: BTreeMap::from([(1, endpoint(0)), (2, endpoint(0))]),
            endpoints6: BTreeMap::from([(2, old6)]),
            identities: BTreeMap::from([
                (old_addr, 300),
                (IpAddr::from([10, 244, 1, 4]), 301),
                (IpAddr::V6(old6), 301),
            ]),
            cidrs: BTreeMap::from([("10.0.0.0/8".parse().unwrap(), 302)]),
            rules: BTreeSet::from([rule(300), rule(301)]),
        };
        let new6: Ipv6Addr = "fd00:10:244:1::2".parse().unwrap();
        let desired = State {
            endpoints: BTreeMap::from([(1, endpoint(ISOLATED_INGRESS))]),
            endpoints6: BTreeMap::from([(1, new6)]),
            identities: BTreeMap::from([(old_addr, 303), (IpAddr::V6(new6), 303)]),
            cidrs: BTreeMap::from([
                ("10.1.0.0/16".parse().unwrap(), 304),
                ("fd00:10:244::/56".parse().unwrap(), 305),
            ]),
            rules: BTreeSet::from([rule(300), rule(303)]),
        };
        let plan = changes(&current, &desired);
        let rank = |c: &Change| match c {
            Change::AddRule(_) | Change::SetCidr(..) => 0,
            Change::SetIdentity(..) | Change::SetEndpoint(..) | Change::SetEndpoint6(..) => 1,
            _ => 2,
        };
        assert!(
            plan.windows(2).all(|w| rank(&w[0]) <= rank(&w[1])),
            "{plan:?}"
        );
        assert!(plan.contains(&Change::AddRule(rule(303))));
        assert!(plan.contains(&Change::SetIdentity(old_addr, 303)));
        assert!(plan.contains(&Change::SetEndpoint(1, endpoint(ISOLATED_INGRESS))));
        assert!(plan.contains(&Change::RemoveEndpoint(2)));
        assert!(plan.contains(&Change::SetEndpoint6(1, new6)));
        assert!(plan.contains(&Change::RemoveEndpoint6(2)));
        assert!(plan.contains(&Change::SetIdentity(IpAddr::V6(new6), 303)));
        assert!(plan.contains(&Change::RemoveIdentity(IpAddr::V6(old6))));
        assert!(plan.contains(&Change::SetCidr("fd00:10:244::/56".parse().unwrap(), 305)));
        assert!(plan.contains(&Change::RemoveRule(rule(301))));
        assert!(!plan.contains(&Change::RemoveRule(rule(300))));
        assert_eq!(changes(&desired, &desired), Vec::new());
    }

    #[test]
    fn policies_convert() {
        let policy: networking::NetworkPolicy = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "p"},
            "spec": {
                "podSelector": {"matchLabels": {"app": "server"}},
                "ingress": [{
                    "from": [
                        {"podSelector": {"matchLabels": {"role": "client"}}},
                        {"ipBlock": {"cidr": "10.0.0.1/8", "except": ["10.1.0.0/16"]}},
                        {"ipBlock": {"cidr": "not a cidr"}}
                    ],
                    "ports": [
                        {"port": 8000, "endPort": 8100},
                        {"protocol": "UDP", "port": "dns"},
                        {"protocol": "SCTP"},
                        {"protocol": "ICMP", "port": 1}
                    ]
                }, {}]
            }
        }))
        .unwrap();
        let p = Policy::from_k8s(&policy).unwrap();
        assert!(
            p.egress.is_none(),
            "no egress rules, no policyTypes: ingress only"
        );
        let rules = p.ingress.unwrap();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1], Rule::default(), "an empty rule allows everything");
        assert_eq!(rules[0].peers.as_ref().unwrap().len(), 2);
        assert_eq!(
            rules[0].peers.as_ref().unwrap()[1],
            Peer::Block {
                cidr: "10.0.0.0/8".parse().unwrap(),
                except: vec!["10.1.0.0/16".parse().unwrap()]
            }
        );
        assert_eq!(
            rules[0].ports,
            vec![
                PortSpec {
                    protocol: TCP,
                    port: Some(PortRef::Number(8000, Some(8100)))
                },
                PortSpec {
                    protocol: UDP,
                    port: Some(PortRef::Name("dns".into()))
                },
                PortSpec {
                    protocol: SCTP,
                    port: None
                },
            ]
        );
        let egress_only: networking::NetworkPolicy = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "e"},
            "spec": {"podSelector": {}, "policyTypes": ["Egress"]}
        }))
        .unwrap();
        let e = Policy::from_k8s(&egress_only).unwrap();
        assert_eq!((e.ingress, e.egress), (None, Some(Vec::new())));
    }

    #[test]
    fn pods_convert() {
        let host: core::Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "h"},
            "spec": {"hostNetwork": true, "containers": []},
            "status": {"podIP": "172.18.0.2"}
        }))
        .unwrap();
        assert_eq!(Pod::from_k8s(&host), None);
        let done: core::Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "d"},
            "spec": {"containers": []},
            "status": {"phase": "Succeeded", "podIP": "10.244.1.9"}
        }))
        .unwrap();
        assert_eq!(Pod::from_k8s(&done), None);
        let web: core::Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "w", "labels": {"app": "web"}},
            "spec": {"containers": [{"name": "c", "ports": [
                {"name": "http", "containerPort": 8080},
                {"containerPort": 9090}
            ]}]},
            "status": {"phase": "Running", "podIPs": [{"ip": "fd00::1"}, {"ip": "10.244.1.9"}]}
        }))
        .unwrap();
        let web = Pod::from_k8s(&web).unwrap();
        assert_eq!(web.ip, Some(Ipv4Addr::new(10, 244, 1, 9)));
        assert_eq!(
            web.ports,
            vec![NamedPort {
                name: "http".into(),
                protocol: TCP,
                port: 8080
            }]
        );
    }

    #[test]
    fn services_convert() {
        let service: core::Service = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "web"},
            "spec": {"clusterIP": "10.96.0.10", "ports": [
                {"name": "http", "port": 80, "targetPort": "http"},
                {"name": "dns", "port": 53, "protocol": "UDP"}
            ]}
        }))
        .unwrap();
        let slice: EndpointSlice = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "web-1"},
            "addressType": "IPv4",
            "ports": [{"name": "http", "port": 8080, "protocol": "TCP"}],
            "endpoints": [
                {"addresses": ["10.244.1.9"], "conditions": {"ready": true}},
                {"addresses": ["10.244.2.9"], "conditions": {"ready": false, "serving": true}},
                {"addresses": ["10.244.3.9"]}
            ]
        }))
        .unwrap();
        let s = Service::from_k8s(&service, &[&slice]).unwrap();
        assert_eq!(s.ips, vec![IpAddr::from([10, 96, 0, 10])]);
        assert_eq!(
            s.ports[0].backends,
            vec![
                (IpAddr::from([10, 244, 1, 9]), 8080),
                (IpAddr::from([10, 244, 3, 9]), 8080)
            ]
        );
        assert_eq!(s.ports[1].backends, Vec::new(), "no slice serves dns");
        let headless: core::Service = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "h"},
            "spec": {"clusterIP": "None"}
        }))
        .unwrap();
        assert_eq!(Service::from_k8s(&headless, &[]), None);
        // Dual stack: both cluster IPs, and the backends of both slices.
        let dual: core::Service = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "web"},
            "spec": {"clusterIP": "fd00:10:96::a", "clusterIPs": ["fd00:10:96::a", "10.96.0.10"],
                     "ports": [{"name": "http", "port": 80}]}
        }))
        .unwrap();
        let slice6: EndpointSlice = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "web-2"},
            "addressType": "IPv6",
            "ports": [{"name": "http", "port": 8080, "protocol": "TCP"}],
            "endpoints": [{"addresses": ["fd00:10:244:1::9"], "conditions": {"ready": true}}]
        }))
        .unwrap();
        let s = Service::from_k8s(&dual, &[&slice, &slice6]).unwrap();
        assert_eq!(
            s.ips,
            vec![
                "fd00:10:96::a".parse::<IpAddr>().unwrap(),
                IpAddr::from([10, 96, 0, 10])
            ]
        );
        assert_eq!(
            s.ports[0].backends,
            vec![
                (IpAddr::from([10, 244, 1, 9]), 8080),
                (IpAddr::from([10, 244, 3, 9]), 8080),
                ("fd00:10:244:1::9".parse().unwrap(), 8080)
            ]
        );
    }

    /// A dual-stack pod in `ns` labelled `app=NAME`.
    fn dual(name: &str, ip: [u8; 4], ip6: &str) -> Pod {
        Pod {
            ip6: Some(ip6.parse().unwrap()),
            ..pod("ns", name, ip, &[("app", name)])
        }
    }

    #[test]
    fn peers_of_both_families_get_their_identities() {
        let client = dual("client", [10, 244, 1, 3], "fd00:10:244:1::3");
        let web = dual("web", [10, 244, 2, 4], "fd00:10:244:2::4");
        let db = dual("db", [10, 244, 2, 5], "fd00:10:244:2::5");
        let v6 = |p: &Pod| IpAddr::V6(p.ip6.unwrap());
        let v4 = |p: &Pod| IpAddr::V4(p.ip.unwrap());
        // Egress to the web pods by label, to the IPv4 pod range, and to the IPv6 range
        // except db's address.
        let mut p = policy("ns", Selector::labels(&[("app", "client")]));
        p.egress = Some(vec![
            Rule {
                peers: Some(vec![Peer::Pods {
                    namespaces: None,
                    pods: Some(Selector::labels(&[("app", "web")])),
                }]),
                ports: vec![tcp(8080)],
            },
            Rule {
                peers: Some(vec![Peer::Block {
                    cidr: "10.244.0.0/16".parse().unwrap(),
                    except: Vec::new(),
                }]),
                ports: vec![tcp(9000)],
            },
            Rule {
                peers: Some(vec![Peer::Block {
                    cidr: "fd00:10:244::/56".parse().unwrap(),
                    except: vec!["fd00:10:244:2::5/128".parse().unwrap()],
                }]),
                ports: vec![tcp(9100)],
            },
        ]);
        let svc = |name: &str, ips: [&str; 2], backends: Vec<(IpAddr, u16)>| Service {
            namespace: "ns".into(),
            name: name.into(),
            ips: ips.iter().map(|ip| ip.parse().unwrap()).collect(),
            ports: vec![ServicePort {
                protocol: TCP,
                port: 80,
                backends,
            }],
        };
        let cluster = Cluster {
            pods: vec![client.clone(), web.clone(), db.clone()],
            policies: vec![p],
            services: vec![
                svc(
                    "web",
                    ["10.96.0.10", "fd00:10:96::a"],
                    vec![(v4(&web), 8080), (v6(&web), 8080)],
                ),
                // IPv4 backends on 9000 (allowed by the IPv4 block), IPv6 ones on 9100 with
                // db among them (refused by the exception).
                svc(
                    "split",
                    ["10.96.0.11", "fd00:10:96::b"],
                    vec![(v4(&db), 9000), (v6(&web), 9100), (v6(&db), 9100)],
                ),
            ],
            ..Cluster::default()
        };
        let node6: IpAddr = "fd00:10:244:1::1".parse().unwrap();
        let state = compute(
            &cluster,
            &[local(3, &client)],
            &[IpAddr::from([172, 18, 0, 2]), node6],
            &mut Numbering::above(0),
        );
        assert_eq!(state.identities[&v4(&web)], state.identities[&v6(&web)]);
        assert_ne!(state.identities[&v6(&web)], state.identities[&v6(&db)]);
        assert_eq!(state.identities[&node6], HOST);
        assert_eq!(state.endpoints6[&3], client.ip6.unwrap());
        assert_eq!(state.endpoints[&3].addr, client.ip.unwrap());
        let to = |addr: IpAddr, port| allows(&state, 3, Direction::Egress, addr, TCP, port);
        assert!(
            to(v6(&web), 8080) && to(v4(&web), 8080),
            "labels cover both addresses"
        );
        assert!(!to(v6(&db), 8080));
        assert!(to(v4(&db), 9000), "inside the IPv4 block");
        assert!(!to(v6(&db), 9000), "an IPv4 block never matches IPv6");
        assert!(to(v6(&web), 9100), "inside the IPv6 block");
        assert!(!to(v6(&db), 9100), "the IPv6 exception");
        assert!(!to(v4(&web), 9100), "an IPv6 block never matches IPv4");
        assert!(to(node6, 22), "the node's IPv6 address is the host");
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        assert!(to(ip("10.96.0.10"), 80) && to(ip("fd00:10:96::a"), 80));
        assert!(to(ip("10.96.0.11"), 80), "the IPv4 backends are allowed");
        assert!(!to(ip("fd00:10:96::b"), 80), "one IPv6 backend is refused");
        assert_ne!(
            state.identities[&ip("10.96.0.11")],
            state.identities[&ip("fd00:10:96::b")],
            "one identity per cluster IP"
        );
    }

    #[test]
    fn a_pod_without_an_ipv6_address_gets_no_ipv6_entry() {
        let old = pod("ns", "old", [10, 244, 1, 7], &[]);
        let state = compute(
            &Cluster {
                pods: vec![old.clone()],
                ..Cluster::default()
            },
            &[local(4, &old)],
            &[],
            &mut Numbering::above(0),
        );
        assert!(state.endpoints.contains_key(&4) && state.endpoints6.is_empty());
    }
}
