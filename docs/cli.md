# The plexus CLI

`plexus` shows what every node's agent knows: readiness, version, pod CIDR, address pool usage,
the pods' addresses, the routes between nodes, BGP sessions and the flows the pods make.

## Install

```sh
os=$(uname -s | tr '[:upper:]' '[:lower:]'); arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSLo plexus "https://github.com/andreibadescu/plexus/releases/latest/download/plexus-$os-$arch"
chmod +x plexus && sudo mv plexus /usr/local/bin/
```

Builds exist for Linux and macOS, amd64 and arm64. Each has a cosign bundle next to it:

```sh
cosign verify-blob plexus-linux-amd64 --bundle plexus-linux-amd64.sigstore.json \
  --certificate-identity-regexp '^https://github.com/andreibadescu/plexus/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

As a kubectl plugin: `ln -s "$(command -v plexus)" /usr/local/bin/kubectl-plexus`, then
`kubectl plexus status`.

## Commands

```console
$ plexus status
NODE                  AGENT  VERSION  POD CIDR       ADDRESSES  ROUTES  LAST SYNC
plexus-control-plane  ready  0.3.0    10.244.0.0/24  3/253      2       ok, 12s ago
plexus-worker         ready  0.3.0    10.244.1.0/24  2/253      2       ok, 12s ago
plexus-worker2        ready  0.3.0    10.244.2.0/24  1/253      2       ok, 12s ago

$ plexus endpoints kube-system
NAMESPACE    POD                       IP          NODE                  INTERFACE
kube-system  coredns-559f6c778d-6k8g6  10.244.0.2  plexus-control-plane  plxc1b2e32f4fb8

$ plexus routes
NODE                  DESTINATION    VIA         ROUTING
plexus-control-plane  10.244.1.0/24  172.18.0.4  native

$ plexus bgp
NODE                  PEER            ASN    STATE        FOR  ANNOUNCED                                                   LAST ERROR
plexus-control-plane  172.18.0.9:179  64512  established  4m   10.244.0.0/24,198.51.100.80/32                              -
plexus-worker         172.18.0.9:179  64512  established  2m   10.244.1.0/24,198.51.100.80/32,198.51.100.81/32 +2 more     the peer closed the connection
```

| Command | Shows |
| --- | --- |
| `plexus status` | Every node's agent, with both pod CIDRs of a dual-stack node (`10.244.0.0/24,fd00:10:244::/64`). Exits 1 if any node has no ready agent or its routes haven't synced successfully, so scripts and CI can use it. |
| `plexus endpoints [NAMESPACE]` | Pods with their address, node and the host side of their veth (`ip link show <interface>` on the node). In a dual-stack cluster an `IPV6` column (`ip6` in JSON) holds each pod's IPv6 address. |
| `plexus routes` | The routes each node keeps to the other nodes' pod CIDRs, of both families in a dual-stack cluster, and how they get there: `native` via the other node's address, `geneve` through the overlay with that address as tunnel destination, or `wireguard` encrypted to it. |
| `plexus bgp` | Each node's BGP sessions, one row per peer chosen for the node: the peer, its AS, the state and for how long, the prefixes announced (the pod CIDR and Service addresses; the table shows the first three and how many more, `-o json` all) and the last error. Exits 1 unless every session is established; says so when no agent speaks BGP, or when agents do but no node has a peer chosen. |
| `plexus observe [NAMESPACE[/POD]]` | Recent flows on every node, newest last, or new ones with `--follow`. See [Flows](#flows). |
| `plexus version` | The CLI's version and every agent's (`--client` for the CLI's only). |

Every command takes `-o json`, `--context` (a kubeconfig context) and `--namespace` (where
plexus is installed, default `kube-system`, or `PLEXUS_NAMESPACE`).

## Flows

```console
$ plexus observe plexus-e2e/client-a --protocol tcp --port 8080
TIME (UTC)    NODE            DIRECTION  SOURCE                      DESTINATION                PROTO  VERDICT    EVENT
14:02:11.084  plexus-worker   egress     plexus-e2e/client-a:40312   plexus-e2e/server-b:8080   TCP    forwarded  SYN
14:02:11.085  plexus-worker2  ingress    plexus-e2e/client-a:40312   plexus-e2e/server-b:8080   TCP    forwarded  SYN
14:02:11.086  plexus-worker   egress     plexus-e2e/client-a:40312   plexus-e2e/server-b:8080   TCP    forwarded  FIN,ACK (5 packets, 412 bytes)

$ plexus observe kube-system --follow
plexus: following flows on 3 nodes; Ctrl-C to stop
```

| Option | Effect |
| --- | --- |
| `NAMESPACE` or `NAMESPACE/POD` | Only flows with a pod of that namespace, or that pod, at either end. |
| `--protocol tcp\|udp\|icmp\|icmpv6` | Only that protocol. |
| `--port N` | Only flows with port N at either end. |
| `--verdict forwarded\|dropped` | Only flows network policies let through, or only those they dropped. |
| `--last N` | How many recent flows to show (default 20). Each node keeps its last 1,024. |
| `-f`, `--follow` | Print new flows as they happen, until Ctrl-C. |
| `-o json` | Flows as JSON: an array, or one object per line with `--follow`. |

Each row is one flow event, observed on a pod's interface: `egress` when the pod sent it,
`ingress` when it received it. `VERDICT` is `dropped` when a
[network policy](network-policy.md) refused the packet. `EVENT` is the packet's TCP flags, an
ICMP message or `new`, and for a TCP state change after the first packet the flow's packets
and bytes so far. Addresses plexus assigned are shown as `namespace/pod`.
[Observability](observability.md#flows) explains what is reported. The command exits 1 if a
node's flows could not be read, and says why on stderr.

## How it works and what it needs

The CLI uses your kubeconfig, like kubectl. It lists nodes and the agent pods, then runs
`plexus-agent inventory` inside each ready agent pod (as `kubectl exec` would), and for flows
`plexus-agent observe`. These commands ask the agent over its root-only socket, so the agents
open no port for the CLI.

Permissions needed: `list` on nodes, `list` on pods and `create` on `pods/exec` in the plexus
namespace. Cluster administrators have them.
