# Changelog

Releases of plexus, newest first. Settings are described in
[configuration](docs/configuration.md), installation and upgrades in
[installation](docs/installation.md).

## 0.3.0 (2026-12-16)

### Added

- **NetworkPolicy in eBPF** (`policy.enabled`, on by default): pod and namespace selectors,
  address blocks with exceptions, named ports and port ranges, ingress and egress, decided by
  label identities. Stateful, enforced from a pod's first packet and kept in force while the
  agent restarts. `plexus observe` shows which flows a policy dropped.
- **Services without kube-proxy** (`services.enabled`): cluster IPs balanced where pods and
  the node connect, NodePorts, external IPs and load-balancer IPs translated on the node's
  interfaces, with backends and traffic policies as kube-proxy chooses them. `apiServer.host`
  and `apiServer.port` let the agents reach the API server before any Service works.
- **Geneve overlay** (`routing.mode=geneve`, UDP `routing.genevePort`, 6081) for nodes on
  networks that do not carry pod addresses. Each node accepts Geneve only from the cluster's
  nodes.
- **WireGuard encryption between nodes** (`routing.mode=wireguard`, UDP
  `routing.wireguardPort`, 51871). Each node generates its key and publishes the public key
  as a node annotation; an agent that cannot set up encryption exits instead of sending in
  the clear.
- **BGP** (`bgp.enabled`, `bgp.asn`, `bgp.peers`): each node announces its pod CIDR to your
  routers, announce only and listening on no port, with graceful restart. Service external
  and load-balancer IPs inside `bgp.serviceIPs` are announced as /32s by the nodes that serve
  them: every node with `externalTrafficPolicy: Cluster`, only nodes with a local backend
  with `Local`. `bgp.peers[].nodeSelector` chooses each node's routers, such as its rack's.
  `plexus bgp` shows every session, and `plexus_bgp_session_up` exports it.
- **Node-write admission policy** (`admissionPolicy.enabled`, on by default): the
  ValidatingAdmissionPolicy `plexus-agent-nodes` lets each agent set only its own node's
  WireGuard key annotation, never another node's or any node's addresses.
- **Flow observer**: eBPF programs on every pod interface report new connections, TCP
  handshakes and closes with pod names (`flows.enabled`, on by default). `plexus observe`
  shows recent flows from every node or follows them live, with filters.

### Changed

- Kubernetes 1.30 or newer is required, for the admission policy. Where service account
  tokens carry no node, the agents cannot publish their WireGuard keys; install with
  `admissionPolicy.enabled=false` there.
- Network policy and the flow observer need Linux 6.6 or newer and the BPF file system at
  `/sys/fs/bpf`. With `policy.enabled` (the default) an agent without them exits and its
  node stays `NotReady`; set `policy.enabled=false` on older kernels. kind nodes need the
  host's `/sys/fs/bpf` mounted ([installation](docs/installation.md#try-it-on-kind)).
- The end-to-end test runs on a three-node cluster without kube-proxy, with 105 checks.

## 0.2.0 (2026-12-14)

### Added

- The `plexus` CLI: `status`, `endpoints`, `routes` and `version`, reading every agent through
  the Kubernetes API.

## 0.1.0 (2026-12-14)

### Added

- The CNI plugin and the node agent: a routed veth pair and a /32 address per pod from its
  node's pod CIDR, routes between nodes and masquerade for traffic leaving the cluster.
- A Helm chart with a validated schema and the plain manifest rendered from it.
- Multi-architecture images (amd64, arm64) scanned with Trivy, signed with cosign and with
  SBOMs; Prometheus metrics, JSON logs and health probes.
