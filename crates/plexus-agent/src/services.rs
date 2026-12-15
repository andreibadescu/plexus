//! Service load balancing, from Kubernetes objects to the frontends and backend sets of the
//! balancer's maps. Pure, so it is tested without a cluster or a kernel.
//!
//! A frontend is an address, a port, a protocol and a scope: [`Scope::Local`] for clients on
//! the node, [`Scope::External`] for traffic arriving from outside it. `bpf/services.bpf.c`
//! reads what [`compute`] produces and [`plan`] writes.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::Ipv4Addr;

use ipnet::Ipv4Net;
use k8s_openapi::api::core::v1 as core;
use k8s_openapi::api::discovery::v1::EndpointSlice;

use crate::masq::FIRST_MASQUERADE_PORT;
use crate::policy::{TCP, UDP, protocol, slice_port};

/// Which clients a frontend serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    /// Pods and processes on the node, translated at their sockets.
    Local = 0,
    /// Traffic from outside the node, translated on the node's interfaces.
    External = 1,
}

/// An address, port and protocol a Service answers on, for one scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Frontend {
    /// The address.
    pub addr: Ipv4Addr,
    /// The port.
    pub port: u16,
    /// IP protocol number, TCP or UDP.
    pub protocol: u8,
    /// The clients it serves.
    pub scope: Scope,
}

/// Where a frontend's traffic goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Backend {
    /// The endpoint's address.
    pub addr: Ipv4Addr,
    /// Its target port.
    pub port: u16,
    /// Whether the endpoint runs on this node; traffic from outside then keeps its source.
    pub local: bool,
}

/// An endpoint of a Service port, as its endpoint slices list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The address.
    pub addr: Ipv4Addr,
    /// The target port.
    pub port: u16,
    /// The node it runs on, if the slice says.
    pub node: Option<String>,
    /// Ready for traffic.
    pub ready: bool,
    /// Serving while it terminates.
    pub terminating: bool,
}

/// A Service port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    /// IP protocol number, TCP or UDP.
    pub protocol: u8,
    /// The port on the cluster IP, external IPs and load-balancer IPs.
    pub port: u16,
    /// The `NodePort`, if it has one.
    pub node_port: Option<u16>,
    /// Its endpoints.
    pub endpoints: Vec<Endpoint>,
}

/// A Service with an IPv4 cluster IP, as the balancer sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Namespace.
    pub namespace: String,
    /// Name.
    pub name: String,
    /// Its cluster IP.
    pub cluster_ip: Ipv4Addr,
    /// External IPs and the load-balancer IPs it is served on.
    pub external_ips: Vec<Ipv4Addr>,
    /// `internalTrafficPolicy: Local`: the cluster IP uses only the client's node's endpoints.
    pub internal_local: bool,
    /// `externalTrafficPolicy: Local`: traffic from outside uses only the node's endpoints.
    pub external_local: bool,
    /// TCP and UDP ports.
    pub ports: Vec<Port>,
}

fn ipv4(text: &str) -> Option<Ipv4Addr> {
    text.parse().ok()
}

impl Service {
    /// A Service from its object and its endpoint slices. `None` for Services kube-proxy
    /// ignores: `ExternalName`, headless and those without an IPv4 cluster IP. SCTP ports are
    /// left out: the kernel has no connect hook for SCTP sockets. Load-balancer IPs with
    /// `ipMode: Proxy` are left to the load balancer, and those of a Service with
    /// `loadBalancerSourceRanges` are not served rather than served to every source.
    #[must_use]
    pub fn from_k8s(service: &core::Service, slices: &[&EndpointSlice]) -> Option<Self> {
        let spec = service.spec.as_ref()?;
        if spec.type_.as_deref() == Some("ExternalName") {
            return None;
        }
        let cluster_ip = spec
            .cluster_ips
            .iter()
            .flatten()
            .chain(spec.cluster_ip.as_ref())
            .find_map(|ip| ipv4(ip))?;
        let mut external_ips: Vec<Ipv4Addr> = spec
            .external_ips
            .iter()
            .flatten()
            .filter_map(|ip| ipv4(ip))
            .collect();
        let source_ranges = spec
            .load_balancer_source_ranges
            .as_ref()
            .is_some_and(|r| !r.is_empty());
        if spec.type_.as_deref() == Some("LoadBalancer") && !source_ranges {
            let ingress = service
                .status
                .as_ref()
                .and_then(|s| s.load_balancer.as_ref())
                .and_then(|lb| lb.ingress.as_ref());
            external_ips.extend(
                ingress
                    .into_iter()
                    .flatten()
                    .filter(|i| i.ip_mode.as_deref() != Some("Proxy"))
                    .filter_map(|i| i.ip.as_deref().and_then(ipv4)),
            );
        }
        external_ips.sort_unstable();
        external_ips.dedup();
        let ports = spec
            .ports
            .iter()
            .flatten()
            .filter_map(|sp| {
                let proto = protocol(sp.protocol.as_deref()).filter(|p| [TCP, UDP].contains(p))?;
                let name = sp.name.clone().unwrap_or_default();
                let mut endpoints = Vec::new();
                for slice in slices.iter().filter(|s| s.address_type == "IPv4") {
                    let Some(number) = slice_port(slice, &name, proto) else {
                        continue;
                    };
                    for endpoint in &slice.endpoints {
                        let conditions = endpoint.conditions.as_ref();
                        let ready = conditions.and_then(|c| c.ready).unwrap_or(true);
                        let serving = conditions.and_then(|c| c.serving).unwrap_or(ready);
                        let terminating = conditions.and_then(|c| c.terminating).unwrap_or(false);
                        for address in endpoint.addresses.iter().filter_map(|a| ipv4(a)) {
                            endpoints.push(Endpoint {
                                addr: address,
                                port: number,
                                node: endpoint.node_name.clone(),
                                ready,
                                terminating: serving && terminating,
                            });
                        }
                    }
                }
                Some(Port {
                    protocol: proto,
                    port: u16::try_from(sp.port).ok()?,
                    node_port: sp
                        .node_port
                        .and_then(|n| u16::try_from(n).ok())
                        .filter(|&n| n != 0),
                    endpoints,
                })
            })
            .collect();
        Some(Self {
            namespace: service.metadata.namespace.clone()?,
            name: service.metadata.name.clone()?,
            cluster_ip,
            external_ips,
            internal_local: spec.internal_traffic_policy.as_deref() == Some("Local"),
            external_local: spec.external_traffic_policy.as_deref() == Some("Local"),
            ports,
        })
    }
}

/// The backends kube-proxy would use among `endpoints`: the ready ones, or the serving
/// terminating ones when none is ready.
fn choose<'a>(endpoints: impl Iterator<Item = &'a Endpoint> + Clone, node: &str) -> Vec<Backend> {
    let backend = |e: &Endpoint| Backend {
        addr: e.addr,
        port: e.port,
        local: e.node.as_deref() == Some(node),
    };
    let mut chosen: Vec<Backend> = endpoints.clone().filter(|e| e.ready).map(backend).collect();
    if chosen.is_empty() {
        chosen = endpoints.filter(|e| e.terminating).map(backend).collect();
    }
    chosen.sort_unstable();
    chosen.dedup();
    chosen
}

/// The frontends of `services` on node `node`, whose addresses serve `NodePorts`, with their
/// backends. A frontend two Services claim goes to the first by namespace and name.
#[must_use]
pub fn compute(
    services: &[Service],
    node: &str,
    node_addrs: &[Ipv4Addr],
) -> BTreeMap<Frontend, Vec<Backend>> {
    let mut sorted: Vec<&Service> = services.iter().collect();
    sorted.sort_by(|a, b| (&a.namespace, &a.name).cmp(&(&b.namespace, &b.name)));
    let mut out = BTreeMap::new();
    for service in sorted {
        for port in &service.ports {
            let all = choose(port.endpoints.iter(), node);
            let own = port
                .endpoints
                .iter()
                .filter(|e| e.node.as_deref() == Some(node));
            let local = choose(own, node);
            let external = if service.external_local { &local } else { &all };
            let mut add = |addr: Ipv4Addr, number: u16, scope: Scope, backends: &Vec<Backend>| {
                let frontend = Frontend {
                    addr,
                    port: number,
                    protocol: port.protocol,
                    scope,
                };
                out.entry(frontend).or_insert_with(|| backends.clone());
            };
            let internal = if service.internal_local { &local } else { &all };
            add(service.cluster_ip, port.port, Scope::Local, internal);
            // Clients on the node reach NodePorts and external addresses through every
            // backend, as with kube-proxy; the traffic policy applies from outside.
            if let Some(node_port) = port.node_port {
                for &addr in node_addrs {
                    add(addr, node_port, Scope::Local, &all);
                    add(addr, node_port, Scope::External, external);
                }
            }
            for &addr in &service.external_ips {
                add(addr, port.port, Scope::Local, &all);
                add(addr, port.port, Scope::External, external);
            }
        }
    }
    out
}

/// The Service addresses node `node` announces over BGP: the external and load-balancer IPs
/// inside `blocks` that the node serves to traffic from outside with at least one backend, as
/// [`compute`] chooses them. With `externalTrafficPolicy: Cluster` any backend counts, with
/// `Local` only one on the node, so routers never send a node traffic it would drop.
#[must_use]
pub fn announced(services: &[Service], node: &str, blocks: &[Ipv4Net]) -> BTreeSet<Ipv4Addr> {
    // Without node addresses, the frontends for traffic from outside are the Services'
    // external and load-balancer IPs.
    compute(services, node, &[])
        .into_iter()
        .filter(|(frontend, backends)| {
            frontend.scope == Scope::External
                && !backends.is_empty()
                && blocks.iter().any(|b| b.contains(&frontend.addr))
        })
        .map(|(frontend, _)| frontend.addr)
        .collect()
}

/// What the balancer's maps hold.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    /// Frontends with their backend set and backend count.
    pub frontends: BTreeMap<Frontend, (u32, u16)>,
    /// Backend sets, by number, with their backends by slot.
    pub sets: BTreeMap<u32, BTreeMap<u32, Backend>>,
}

/// The backend set number of frontends without backends; never written.
pub const EMPTY_SET: u32 = 0;

/// The most backends one frontend gets: its count is 16 bits wide.
const MAX_BACKENDS: usize = u16::MAX as usize;

impl Table {
    /// The backends of a set if its slots are exactly 0 to n - 1.
    fn content(&self, set: u32) -> Option<Vec<Backend>> {
        let slots = self.sets.get(&set)?;
        slots
            .iter()
            .enumerate()
            .all(|(i, (&slot, _))| u32::try_from(i) == Ok(slot))
            .then(|| slots.values().copied().collect())
    }

    /// The backends a frontend uses, if they can be read.
    fn backends_of(&self, frontend: Frontend) -> Option<Vec<Backend>> {
        let &(set, count) = self.frontends.get(&frontend)?;
        if count == 0 {
            return Some(Vec::new());
        }
        self.content(set)
            .filter(|backends| backends.len() == usize::from(count))
    }

    /// The largest backend set number in the table.
    #[must_use]
    pub fn largest_set(&self) -> u32 {
        self.sets
            .keys()
            .copied()
            .chain(self.frontends.values().map(|&(set, _)| set))
            .max()
            .unwrap_or(EMPTY_SET)
    }

    /// Every backend of every set, by address and port.
    #[must_use]
    pub fn backends(&self) -> HashSet<(Ipv4Addr, u16)> {
        self.sets
            .values()
            .flat_map(BTreeMap::values)
            .map(|b| (b.addr, b.port))
            .collect()
    }

    /// Entries in all backend sets.
    #[must_use]
    pub fn backend_entries(&self) -> usize {
        self.sets.values().map(BTreeMap::len).sum()
    }
}

/// One change to the maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Write a backend into a slot of a new set.
    AddBackend(u32, u32, Backend),
    /// Point a frontend at a set holding `count` backends.
    SetFrontend(Frontend, u32, u16),
    /// Remove a frontend.
    RemoveFrontend(Frontend),
    /// Remove a slot of a set nothing points to any more.
    RemoveBackend(u32, u32),
}

/// Numbers backend sets. Numbers are never handed out twice while the agent runs, and start
/// above the largest the maps hold.
#[derive(Debug, Clone)]
pub struct SetNumbers {
    next: u32,
}

impl SetNumbers {
    /// Numbers above `largest_in_use`.
    #[must_use]
    pub fn above(largest_in_use: u32) -> Self {
        Self {
            next: largest_in_use + 1,
        }
    }

    fn take(&mut self) -> u32 {
        let number = self.next;
        self.next += 1;
        number
    }
}

/// Plans the writes from `current` to `desired` and returns the table they leave. New sets
/// are written first, then frontends are pointed at them, then frontends and sets nothing
/// needs are removed, so a frontend never points at a set that is missing a backend.
/// Frontends with equal backends share a set, and a set already in the maps with the wanted
/// backends is reused.
pub fn plan(
    current: &Table,
    desired: &BTreeMap<Frontend, Vec<Backend>>,
    numbers: &mut SetNumbers,
) -> (Table, Vec<Change>) {
    let mut by_content: HashMap<Vec<Backend>, u32> = current
        .sets
        .keys()
        .filter_map(|&set| current.content(set).map(|content| (content, set)))
        .collect();
    let mut table = Table::default();
    let mut added = Vec::new();
    let mut pointed = Vec::new();
    for (frontend, backends) in desired {
        let backends: Vec<Backend> = backends.iter().take(MAX_BACKENDS).copied().collect();
        let count = u16::try_from(backends.len()).unwrap_or(u16::MAX);
        let set = if backends.is_empty() {
            EMPTY_SET
        } else if let Some(&set) = by_content.get(&backends) {
            set
        } else {
            let set = numbers.take();
            for (slot, backend) in (0u32..).zip(&backends) {
                added.push(Change::AddBackend(set, slot, *backend));
            }
            by_content.insert(backends.clone(), set);
            set
        };
        if set != EMPTY_SET && !table.sets.contains_key(&set) {
            table
                .sets
                .insert(set, (0u32..).zip(backends.iter().copied()).collect());
        }
        let unchanged = current.frontends.get(frontend) == Some(&(set, count))
            && current.backends_of(*frontend).as_ref() == Some(&backends);
        if !unchanged {
            pointed.push(Change::SetFrontend(*frontend, set, count));
        }
        table.frontends.insert(*frontend, (set, count));
    }
    let mut changes = added;
    changes.extend(pointed);
    changes.extend(
        current
            .frontends
            .keys()
            .filter(|f| !desired.contains_key(f))
            .map(|f| Change::RemoveFrontend(*f)),
    );
    let kept: BTreeSet<u32> = table.sets.keys().copied().collect();
    for (&set, slots) in &current.sets {
        if !kept.contains(&set) {
            changes.extend(slots.keys().map(|&slot| Change::RemoveBackend(set, slot)));
        }
    }
    (table, changes)
}

/// Every address and port the endpoint slices of `services` list, ready or not: TCP flows
/// from outside keep a backend while a slice lists it.
#[must_use]
pub fn listed(services: &[Service]) -> HashSet<(Ipv4Addr, u16)> {
    services
        .iter()
        .flat_map(|s| &s.ports)
        .flat_map(|p| &p.endpoints)
        .map(|e| (e.addr, e.port))
        .collect()
}

/// Removes from `frontends` those for traffic from outside on one of `node_addrs` at a port
/// of [`FIRST_MASQUERADE_PORT`] or above, and returns them: replies to masqueraded traffic and
/// to the node's own sockets arrive at those ports, and `from_network` would take them for
/// Service traffic. Clients on the node keep their frontends.
pub fn refuse_masqueraded(
    frontends: &mut BTreeMap<Frontend, Vec<Backend>>,
    node_addrs: &[Ipv4Addr],
) -> Vec<Frontend> {
    let refused: Vec<Frontend> = frontends
        .keys()
        .filter(|f| {
            f.scope == Scope::External
                && f.port >= FIRST_MASQUERADE_PORT
                && node_addrs.contains(&f.addr)
        })
        .copied()
        .collect();
    for frontend in &refused {
        frontends.remove(frontend);
    }
    refused
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(text: &str) -> Ipv4Addr {
        text.parse().unwrap()
    }

    fn endpoint(ip: &str, node: &str, ready: bool, terminating: bool) -> Endpoint {
        Endpoint {
            addr: addr(ip),
            port: 8080,
            node: Some(node.into()),
            ready,
            terminating,
        }
    }

    fn backend(ip: &str, local: bool) -> Backend {
        Backend {
            addr: addr(ip),
            port: 8080,
            local,
        }
    }

    fn frontend(ip: &str, port: u16, scope: Scope) -> Frontend {
        Frontend {
            addr: addr(ip),
            port,
            protocol: TCP,
            scope,
        }
    }

    fn service(name: &str, ip: &str, endpoints: Vec<Endpoint>) -> Service {
        Service {
            namespace: "ns".into(),
            name: name.into(),
            cluster_ip: addr(ip),
            external_ips: Vec::new(),
            internal_local: false,
            external_local: false,
            ports: vec![Port {
                protocol: TCP,
                port: 80,
                node_port: None,
                endpoints,
            }],
        }
    }

    #[test]
    fn backends_are_chosen_as_kube_proxy_chooses_them() {
        let node = "n1";
        let nodes = [addr("172.18.0.2"), addr("192.168.1.2")];
        let both = vec![
            endpoint("10.244.1.5", "n1", true, false),
            endpoint("10.244.2.5", "n2", true, false),
            endpoint("10.244.2.6", "n2", false, false),
        ];
        let mut web = service("web", "10.96.0.10", both.clone());
        web.ports[0].node_port = Some(30080);
        web.external_ips = vec![addr("192.0.2.10")];
        web.external_local = true;
        let mut internal = service("internal", "10.96.0.11", both);
        internal.internal_local = true;
        let ending = service(
            "ending",
            "10.96.0.12",
            vec![
                endpoint("10.244.1.7", "n1", false, true),
                endpoint("10.244.2.7", "n2", false, false),
            ],
        );
        let elsewhere = {
            let mut s = service(
                "elsewhere",
                "10.96.0.13",
                vec![endpoint("10.244.2.8", "n2", true, false)],
            );
            s.internal_local = true;
            s
        };
        let services = [web, internal, ending, elsewhere];
        let out = compute(&services, node, &nodes);
        assert_eq!(
            listed(&services),
            [
                "10.244.1.5",
                "10.244.2.5",
                "10.244.2.6",
                "10.244.1.7",
                "10.244.2.7",
                "10.244.2.8"
            ]
            .into_iter()
            .map(|ip| (addr(ip), 8080))
            .collect::<HashSet<_>>(),
            "every endpoint a slice lists, chosen or not"
        );
        let all = vec![backend("10.244.1.5", true), backend("10.244.2.5", false)];
        let own = vec![backend("10.244.1.5", true)];
        assert_eq!(out[&frontend("10.96.0.10", 80, Scope::Local)], all);
        for ip in ["172.18.0.2", "192.168.1.2"] {
            assert_eq!(out[&frontend(ip, 30080, Scope::Local)], all, "{ip}");
            assert_eq!(out[&frontend(ip, 30080, Scope::External)], own, "{ip}");
        }
        assert_eq!(out[&frontend("192.0.2.10", 80, Scope::Local)], all);
        assert_eq!(out[&frontend("192.0.2.10", 80, Scope::External)], own);
        assert_eq!(out[&frontend("10.96.0.11", 80, Scope::Local)], own);
        assert_eq!(
            out[&frontend("10.96.0.12", 80, Scope::Local)],
            vec![backend("10.244.1.7", true)],
            "serving terminating endpoints when none is ready"
        );
        assert_eq!(
            out[&frontend("10.96.0.13", 80, Scope::Local)],
            Vec::new(),
            "no local endpoint: refused"
        );
        assert!(
            !out.contains_key(&frontend("10.96.0.11", 80, Scope::External)),
            "cluster IPs serve no traffic from outside"
        );
        assert_eq!(out.len(), 1 + 4 + 2 + 3);
    }

    #[test]
    fn frontends_in_the_masquerade_range_are_left_out() {
        let node_ip = "172.18.0.2";
        let nodes = [addr(node_ip)];
        let mut svc = service(
            "high",
            "10.96.0.20",
            vec![endpoint("10.244.2.5", "n2", true, false)],
        );
        svc.external_ips = vec![addr(node_ip), addr("192.0.2.10")];
        svc.ports[0].node_port = Some(32767);
        let mut high = svc.ports[0].clone();
        high.port = 40000;
        high.node_port = Some(32768);
        svc.ports.push(high);
        let mut out = compute(&[svc], "n1", &nodes);
        let before = out.clone();
        let refused = refuse_masqueraded(&mut out, &nodes);
        assert_eq!(
            refused,
            vec![
                frontend(node_ip, 32768, Scope::External),
                frontend(node_ip, 40000, Scope::External),
            ],
            "the NodePort and the external IP at or above 32768 on the node's address"
        );
        for f in before.keys() {
            assert_eq!(out.contains_key(f), !refused.contains(f), "{f:?}");
        }
        for kept in [
            frontend(node_ip, 32768, Scope::Local),
            frontend(node_ip, 40000, Scope::Local),
            frontend("192.0.2.10", 40000, Scope::External),
            frontend(node_ip, 32767, Scope::External),
            frontend(node_ip, 80, Scope::External),
        ] {
            assert!(out.contains_key(&kept), "{kept:?} stays");
        }
    }

    fn k8s_service(json: serde_json::Value) -> core::Service {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn services_convert() {
        let web = k8s_service(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "web"},
            "spec": {
                "type": "LoadBalancer", "clusterIP": "10.96.0.10",
                "externalIPs": ["192.0.2.10", "fd00::1"],
                "externalTrafficPolicy": "Local", "internalTrafficPolicy": "Cluster",
                "ports": [
                    {"name": "http", "port": 80, "nodePort": 30080},
                    {"name": "dns", "port": 53, "protocol": "UDP", "nodePort": 30053},
                    {"name": "assoc", "port": 9, "protocol": "SCTP"}
                ]
            },
            "status": {"loadBalancer": {"ingress": [
                {"ip": "198.51.100.1"},
                {"ip": "198.51.100.2", "ipMode": "Proxy"},
                {"hostname": "lb.example"}
            ]}}
        }));
        let slice: EndpointSlice = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "web-1"},
            "addressType": "IPv4",
            "ports": [{"name": "http", "port": 8080, "protocol": "TCP"}],
            "endpoints": [
                {"addresses": ["10.244.1.9"], "nodeName": "n1", "conditions": {"ready": true}},
                {"addresses": ["10.244.2.9"], "conditions": {"ready": false, "serving": true, "terminating": true}},
                {"addresses": ["10.244.3.9"], "conditions": {"ready": false, "serving": false, "terminating": true}}
            ]
        }))
        .unwrap();
        let s = Service::from_k8s(&web, &[&slice]).unwrap();
        assert_eq!(s.cluster_ip, addr("10.96.0.10"));
        assert_eq!(
            s.external_ips,
            vec![addr("192.0.2.10"), addr("198.51.100.1")]
        );
        assert!(s.external_local && !s.internal_local);
        assert_eq!(s.ports.len(), 2, "SCTP ports are left out");
        assert_eq!(s.ports[0].node_port, Some(30080));
        assert_eq!(
            s.ports[0].endpoints,
            vec![
                Endpoint {
                    addr: addr("10.244.1.9"),
                    port: 8080,
                    node: Some("n1".into()),
                    ready: true,
                    terminating: false
                },
                Endpoint {
                    addr: addr("10.244.2.9"),
                    port: 8080,
                    node: None,
                    ready: false,
                    terminating: true
                },
                Endpoint {
                    addr: addr("10.244.3.9"),
                    port: 8080,
                    node: None,
                    ready: false,
                    terminating: false
                },
            ]
        );
        assert_eq!(s.ports[1].endpoints, Vec::new(), "no slice serves dns");

        let mut limited = web.clone();
        if let Some(spec) = limited.spec.as_mut() {
            spec.load_balancer_source_ranges = Some(vec!["203.0.113.0/24".into()]);
        }
        assert_eq!(
            Service::from_k8s(&limited, &[]).unwrap().external_ips,
            vec![addr("192.0.2.10")],
            "load-balancer IPs of a Service with source ranges are not served"
        );
        for ignored in [
            serde_json::json!({"metadata": {"namespace": "ns", "name": "h"}, "spec": {"clusterIP": "None"}}),
            serde_json::json!({"metadata": {"namespace": "ns", "name": "x"},
                "spec": {"type": "ExternalName", "externalName": "example.com"}}),
            serde_json::json!({"metadata": {"namespace": "ns", "name": "v6"}, "spec": {"clusterIP": "fd00::10"}}),
        ] {
            assert_eq!(Service::from_k8s(&k8s_service(ignored), &[]), None);
        }
    }

    /// Two Services with load-balancer IPs, one with `ipMode: Proxy`, and their backend on
    /// n2: one plain, one with `loadBalancerSourceRanges`.
    fn load_balancers() -> (Service, Service) {
        let lb = k8s_service(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "lb"},
            "spec": {"type": "LoadBalancer", "clusterIP": "10.96.0.31",
                "ports": [{"name": "http", "port": 80, "nodePort": 30081}]},
            "status": {"loadBalancer": {"ingress": [
                {"ip": "198.51.100.15", "ipMode": "Proxy"},
                {"ip": "198.51.100.16", "ipMode": "VIP"}
            ]}}
        }));
        let slice: EndpointSlice = serde_json::from_value(serde_json::json!({
            "metadata": {"namespace": "ns", "name": "lb-1"},
            "addressType": "IPv4",
            "ports": [{"name": "http", "port": 8080, "protocol": "TCP"}],
            "endpoints": [{"addresses": ["10.244.2.9"], "nodeName": "n2", "conditions": {"ready": true}}]
        }))
        .unwrap();
        let mut limited = lb.clone();
        limited.metadata.name = Some("limited".into());
        if let Some(spec) = limited.spec.as_mut() {
            spec.load_balancer_source_ranges = Some(vec!["203.0.113.0/24".into()]);
        }
        if let Some(ingress) = limited
            .status
            .as_mut()
            .and_then(|s| s.load_balancer.as_mut())
            .and_then(|lb| lb.ingress.as_mut())
        {
            ingress[1].ip = Some("198.51.100.17".into());
        }
        (
            Service::from_k8s(&lb, &[&slice]).unwrap(),
            Service::from_k8s(&limited, &[&slice]).unwrap(),
        )
    }

    #[test]
    fn service_addresses_announced_over_bgp() {
        let blocks: Vec<Ipv4Net> = vec!["198.51.100.0/24".parse().unwrap()];
        let with = |name: &str, ips: &[&str], local: bool, endpoints: Vec<Endpoint>| {
            let mut s = service(name, "10.96.0.30", endpoints);
            s.external_ips = ips.iter().map(|ip| addr(ip)).collect();
            s.external_local = local;
            s
        };
        let mut cluster = with(
            "cluster",
            &["198.51.100.10", "203.0.113.10"],
            false,
            vec![endpoint("10.244.2.5", "n2", true, false)],
        );
        cluster.ports[0].node_port = Some(30080);
        let (lb, limited) = load_balancers();
        let services = vec![
            cluster,
            with(
                "local-here",
                &["198.51.100.11"],
                true,
                vec![endpoint("10.244.1.5", "n1", true, false)],
            ),
            with(
                "local-away",
                &["198.51.100.12"],
                true,
                vec![endpoint("10.244.2.6", "n2", true, false)],
            ),
            with(
                "ending",
                &["198.51.100.13"],
                true,
                vec![endpoint("10.244.1.7", "n1", false, true)],
            ),
            with(
                "none",
                &["198.51.100.14"],
                false,
                vec![endpoint("10.244.2.8", "n2", false, false)],
            ),
            lb,
            limited,
            // Two Services claim one address: the first by name wins, and it has no backend.
            with("aa-first", &["198.51.100.18"], false, Vec::new()),
            with(
                "zz-second",
                &["198.51.100.18"],
                false,
                vec![endpoint("10.244.2.9", "n2", true, false)],
            ),
        ];
        let on = |node: &str| -> Vec<String> {
            announced(&services, node, &blocks)
                .iter()
                .map(ToString::to_string)
                .collect()
        };
        assert_eq!(
            on("n1"),
            [
                "198.51.100.10",
                "198.51.100.11",
                "198.51.100.13",
                "198.51.100.16"
            ]
        );
        assert_eq!(
            on("n2"),
            ["198.51.100.10", "198.51.100.12", "198.51.100.16"]
        );
        assert!(
            announced(&services, "n1", &[]).is_empty(),
            "no blocks: nothing"
        );
    }

    /// Applies changes to a model of the maps, checking after each that every frontend
    /// points at a complete set.
    fn apply_checked(maps: &mut Table, changes: &[Change]) {
        for change in changes {
            match change {
                Change::AddBackend(set, slot, backend) => {
                    maps.sets.entry(*set).or_default().insert(*slot, *backend);
                }
                Change::SetFrontend(frontend, set, count) => {
                    maps.frontends.insert(*frontend, (*set, *count));
                }
                Change::RemoveFrontend(frontend) => {
                    maps.frontends.remove(frontend);
                }
                Change::RemoveBackend(set, slot) => {
                    let slots = maps.sets.get_mut(set).unwrap();
                    slots.remove(slot);
                    if slots.is_empty() {
                        maps.sets.remove(set);
                    }
                }
            }
            for (frontend, &(set, count)) in &maps.frontends {
                for slot in 0..u32::from(count) {
                    assert!(
                        maps.sets.get(&set).is_some_and(|s| s.contains_key(&slot)),
                        "{frontend:?} points at set {set} without slot {slot} after {change:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn backend_changes_never_leave_a_gap() {
        let a = frontend("10.96.0.10", 80, Scope::Local);
        let b = frontend("172.18.0.2", 30080, Scope::Local);
        let c = frontend("10.96.0.11", 80, Scope::Local);
        let d = frontend("10.96.0.12", 80, Scope::Local);
        let two = vec![backend("10.244.1.5", true), backend("10.244.2.5", false)];
        let one = vec![backend("10.244.2.5", false)];
        let mut numbers = SetNumbers::above(0);
        let first = BTreeMap::from([(a, two.clone()), (b, two.clone()), (c, one.clone())]);
        let mut maps = Table::default();
        let (table, changes) = plan(&maps, &first, &mut numbers);
        apply_checked(&mut maps, &changes);
        assert_eq!(maps, table);
        assert_eq!(
            maps.sets.len(),
            2,
            "frontends with equal backends share a set"
        );
        assert_eq!(maps.frontends[&a], maps.frontends[&b]);
        assert_eq!(maps.backend_entries(), 3);

        // a loses a backend, c goes away, d appears without backends.
        let second = BTreeMap::from([(a, one.clone()), (b, two.clone()), (d, Vec::new())]);
        let (table, changes) = plan(&maps, &second, &mut numbers);
        let position = |wanted: fn(&Change) -> bool| changes.iter().position(wanted);
        let last_add = changes
            .iter()
            .rposition(|c| matches!(c, Change::AddBackend(..)));
        let first_set = position(|c| matches!(c, Change::SetFrontend(..)));
        let first_removal =
            position(|c| matches!(c, Change::RemoveFrontend(..) | Change::RemoveBackend(..)));
        assert!(last_add.is_none() || last_add < first_set);
        assert!(first_set < first_removal);
        assert_eq!(
            table.frontends[&a], maps.frontends[&c],
            "a reuses the set already holding its backends"
        );
        assert_eq!(table.frontends[&d], (EMPTY_SET, 0));
        apply_checked(&mut maps, &changes);
        assert_eq!(maps, table);

        // b moves to new backends: a new number, never one handed out before.
        let used: BTreeSet<u32> = (1..numbers.next).collect();
        let third = BTreeMap::from([(a, one.clone()), (b, vec![backend("10.244.1.6", true)])]);
        let before = maps.clone();
        let (table, changes) = plan(&maps, &third, &mut numbers);
        let new_set = table.frontends[&b].0;
        assert!(
            !used.contains(&new_set),
            "set {new_set} was handed out before"
        );
        apply_checked(&mut maps, &changes);
        assert_eq!(maps, table);
        assert_eq!(
            before
                .backends()
                .difference(&maps.backends())
                .copied()
                .collect::<HashSet<_>>(),
            HashSet::from([(addr("10.244.1.5"), 8080)]),
            "10.244.2.5 stays behind a"
        );

        // Nothing changes: nothing is written.
        let (_, changes) = plan(&maps, &third, &mut numbers);
        assert_eq!(changes, Vec::new());

        // A set with a missing slot is never reused; its frontend is rewritten.
        let mut broken = maps.clone();
        let set = broken.frontends[&b].0;
        broken.frontends.insert(b, (set, 2));
        let (_, changes) = plan(&broken, &third, &mut numbers);
        assert!(changes.contains(&Change::SetFrontend(b, set, 1)));
        let (largest, next) = (
            maps.largest_set(),
            SetNumbers::above(maps.largest_set()).next,
        );
        assert_eq!(next, largest + 1, "a new agent numbers above the maps");
    }
}
