# plexus

<img src="docs/assets/plexus.svg" width="80" alt="plexus logo" align="right">

[![verify][verify-badge]][verify] [![release][release-badge]][releases]
[![license][license-badge]](LICENSE)

A Kubernetes CNI written in Rust.
Overview: [stack.andreibadescu.com/cni](https://stack.andreibadescu.com/cni).

plexus gives every pod an address, connects pods across nodes, can announce pods and
Services to your routers over BGP, and enforces NetworkPolicy, balances Services and shows
the flows pods make through eBPF programs. It is small enough to read in a weekend: about
17,000 lines of Rust with its tests and 1,100 lines of eBPF C, and every design choice
written down with its trade-offs.

```sh
kubectl apply -f https://github.com/andreibadescu/plexus/releases/latest/download/plexus.yaml
```

## Highlights

- **Routed pod networking.** A veth pair per pod, no bridge. Each node routes every other
  node's pod CIDR via that node, through a Geneve overlay when the network between the
  nodes doesn't carry pod addresses, or encrypted in WireGuard. Pods see each other's real
  addresses. Traffic leaving the cluster is masqueraded. IPv4, or dual stack with an IPv6
  address for every pod too.
- **Pod and Service addresses on your network.** With BGP on, each node announces its pod
  CIDR to your routers, so machines outside the cluster reach pods by their addresses, and
  the Service external and load-balancer IPs it serves, from every node or only those with a
  local backend. Node labels choose each node's routers, such as its rack's. The agent only
  announces and listens on no port, and graceful restart keeps the routes while it restarts.
- **Safe by construction.** One agent per node owns its addresses and saves them atomically.
  It refuses to start on state it can't trust. Failed operations roll back. Nodes report
  `NotReady` while the agent is down instead of starting pods without a network. An
  admission policy keeps each agent to its own node: it may set only that node's WireGuard
  key.
- **NetworkPolicy in eBPF.** Pod and namespace selectors, address blocks, named ports and
  ranges, ingress and egress, for IPv4 and IPv6, decided by label identities with a few map
  lookups per new connection. Stateful, enforced from a pod's first packet, and kept in force
  while the agent restarts.
- **Services without kube-proxy.** Cluster IPs are balanced where pods and the node connect,
  so packets carry the backend's address from the first one; NodePorts, external and
  load-balancer IPs are translated on the node's interfaces. Backends and traffic policies as
  kube-proxy chooses them, written without gaps, and kept working while the agent restarts.
- **Flow visibility.** eBPF programs on every pod interface report new connections, TCP
  handshakes and closes with pod names, and whether a policy dropped them. `plexus observe`
  shows them from every node or follows them live.
- **Operable.** A `plexus` CLI for status, endpoints, routes, BGP sessions and flows.
  Prometheus metrics, JSON logs, health probes, and a Helm chart with a validated schema and
  documented defaults.
- **Supply chain.** Multi-architecture images (amd64, arm64) from static binaries, scanned
  with Trivy, signed with cosign, with SBOMs. Dependencies are pinned and at least 7 days old.
- **Tested for real.** Every push runs the end-to-end test on a three-node cluster without
  kube-proxy: 105 checks, from "pods on different nodes connect" to "policy holds while the
  agent is away" and pods across a network that drops their addresses, over Geneve and
  WireGuard, with nothing readable on the wire, and pods and Services reached from an FRR
  router that learned their routes over BGP. Then 25 more in a dual-stack cluster: IPv6
  between pods natively, over Geneve and in WireGuard, IPv6 Services and masquerade, and
  network policy, spoofed sources, crafted ICMPv6 and flows over IPv6.

## How it works

```text
 pod netns                   node                                        other node
 eth0 10.244.1.5/32          plx3fa9c2e81d04 (veth, no address)
 default via 169.254.1.1 ──► 10.244.1.5/32 dev plx…         (pod route, plugin)
                             10.244.2.0/24 via 172.18.0.4    (node route, agent) ──► 172.18.0.4
                             nftables: masquerade pod traffic leaving 10.244.0.0/16
```

| Part | Role |
| --- | --- |
| `plexus-cni` | The plugin the container runtime runs for each pod: creates the veth pair, the pod's /32 address, its link-local gateway and the node's route to it. Stateless. |
| `plexus-agent` | A DaemonSet: owns each node's pod addresses, answers the plugin over a unix socket, routes between nodes, announces its pod CIDR and Service addresses over BGP, masquerades, enforces network policies, observes flows and balances Services with eBPF, exports metrics, installs the plugin. |
| `plexus-api` | The small JSON protocol between them. |
| `plexus` | The CLI: reads every agent through the Kubernetes API. |

More: [architecture](docs/architecture.md), including packet walks, network policy, the flow
observer and a comparison with Cilium.

## Install

```sh
# kubectl (cluster CIDR 10.244.0.0/16)
kubectl apply -f https://github.com/andreibadescu/plexus/releases/latest/download/plexus.yaml

# Helm, any cluster CIDR
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus \
  --namespace kube-system --set clusterCIDR=10.244.0.0/16
```

Requirements, a kind quick start, signature verification and uninstalling:
[installation](docs/installation.md). Settings and defaults:
[configuration](docs/configuration.md).

Then, with the [CLI](docs/cli.md):

```console
$ plexus status
NODE                  AGENT  VERSION  POD CIDR       ADDRESSES  ROUTES  LAST SYNC
plexus-control-plane  ready  0.3.0    10.244.0.0/24  3/253      2       ok, 12s ago
plexus-worker         ready  0.3.0    10.244.1.0/24  2/253      2       ok, 12s ago
```

## Documentation

| | |
| --- | --- |
| [Installation](docs/installation.md) | Requirements, kubectl, Helm, kind, verifying signatures, upgrades |
| [Configuration](docs/configuration.md) | Every setting with its default |
| [CLI](docs/cli.md) | `plexus status`, `endpoints`, `routes`, `observe`: install and permissions |
| [Network policy](docs/network-policy.md) | What is enforced, examples, seeing drops, limits |
| [Architecture](docs/architecture.md) | Datapath, addresses, network policy, failure handling, security, Cilium comparison |
| [Observability](docs/observability.md) | Metrics, scraping, queries, logs, flows |
| [Troubleshooting](docs/troubleshooting.md) | NotReady nodes, stuck pods, CNI error codes, inspecting a node |
| [Development](docs/development.md) | Building, checks, the test cluster, releasing |
| [Changelog](CHANGELOG.md) | What each release added and changed |

## Roadmap

| Milestone | Status |
| --- | --- |
| Pod networking: IPAM, routed veths, routes between nodes, masquerade | done |
| Distribution: Helm, manifest, signed multi-arch images, metrics, settings, docs | done |
| `plexus` CLI: status, endpoints, routes, BGP sessions | done |
| Flow observer in eBPF: `plexus observe` | done |
| NetworkPolicy in eBPF with label identities | done |
| kube-proxy replacement in eBPF | done |
| Geneve overlay | done |
| WireGuard encryption | done |
| BGP: each node announces its pod CIDR | done |
| Agents limited to their own node's key annotation (admission policy) | done |
| BGP: Service load-balancer and external IPs, peers chosen per node | done |
| IPv6 and dual stack: pod addresses, routing and masquerade | done |
| IPv6 and dual stack: network policy and flows | done |
| IPv6 and dual stack: Services, BGP | next |
| Services: session affinity and health-check node ports | planned |
| WireGuard key rotation on a schedule | planned |

Plans and their evidence live in [`openspec/`](openspec/).

## License

Apache-2.0, see [LICENSE](LICENSE). The eBPF programs in `crates/plexus-agent/bpf` are
dual-licensed MIT OR GPL-2.0, so the kernel accepts them.

[verify]: https://github.com/andreibadescu/plexus/actions/workflows/verify.yml
[verify-badge]: https://github.com/andreibadescu/plexus/actions/workflows/verify.yml/badge.svg
[releases]: https://github.com/andreibadescu/plexus/releases/latest
[release-badge]: https://img.shields.io/github/v/release/andreibadescu/plexus
[license-badge]: https://img.shields.io/badge/license-Apache--2.0-blue
