# Configuration

The Helm chart's values map to environment variables of the agent; the plain manifest sets
the same variables with their defaults. Only `clusterCIDR` must match your cluster.

| Helm value | Agent variable | Default | What it does |
| --- | --- | --- | --- |
| `clusterCIDR` | `PLEXUS_CLUSTER_CIDR` | `10.244.0.0/16` | The CIDR every node's pod CIDR comes from (the controller manager's `--cluster-cidr`). Traffic leaving it is masqueraded. For a [dual-stack](installation.md#dual-stack) cluster, the IPv4 and the IPv6 CIDR comma-separated in either order, such as `10.244.0.0/16,fd00:10:244::/56`: every pod then also gets an IPv6 address from its node's IPv6 pod CIDR. IPv4 is required, one CIDR per family, an IPv6 prefix of /112 or shorter. Network policy and flows cover both families. An IPv6 CIDR needs `services.enabled=false` for now (plexus' Services cover IPv4 only) and an `mtu` of 0 or at least 1280; with Geneve or WireGuard the node interface must leave the device at least 1280 bytes too. |
| `masquerade` | `PLEXUS_MASQUERADE` | `true` | Rewrite the source of pod traffic leaving `clusterCIDR` to the node's address. Turn off only if the outside network routes pod addresses back to the nodes, for example with `bgp.enabled`. |
| `mtu` | `PLEXUS_MTU` | `0` (1500 natively; with Geneve, the node interface's MTU minus 36; with WireGuard, minus 60) | MTU of pod interfaces, 576 to 9216. Lower it when the node network's MTU is smaller. |
| `routing.mode` | `PLEXUS_ROUTING` | `native` | How pod traffic reaches other nodes: `native` routes each node's pod CIDR via its `InternalIP` (nodes on one L2 network, or routers that know the pod CIDRs); `geneve` carries it in Geneve between the nodes' `InternalIP`s, for networks that do not carry pod addresses ([architecture](architecture.md#the-geneve-overlay)); `wireguard` carries it encrypted in WireGuard between the nodes' `InternalIP`s, on any network ([architecture](architecture.md#wireguard-encryption)). Geneve and WireGuard need the kernel's `geneve` or `wireguard` module and the port open between nodes; an agent that cannot create its device exits, so its node stays `NotReady`. With `wireguard` the chart lets the agent patch `nodes/status`, to publish its public key as the annotation `plexus.andreibadescu.com/wireguard-public-key`. |
| `routing.genevePort` | `PLEXUS_GENEVE_PORT` | `6081` | The Geneve overlay's UDP port, 1 to 65535. Only the cluster's nodes may send to it, over IPv4. |
| `routing.wireguardPort` | `PLEXUS_WIREGUARD_PORT` | `51871` | The UDP port WireGuard listens on, 1 to 65535, the same on every node. Not WireGuard's customary 51820, so a tunnel of your own on the node does not collide. |
| `bgp.enabled` | | `false` | Announce each node's pod CIDR, and with `bgp.serviceIPs` the Service addresses it serves, to routers over BGP, so machines outside the cluster reach pods and Services by their addresses ([architecture](architecture.md#bgp)). The agent connects to its peers from its node, listens on no port and installs nothing the peers send. The node's readiness never depends on BGP. |
| `bgp.asn` | `PLEXUS_BGP_ASN` | `64512` | The AS every node speaks as, 1 to 4294967295 except 23456. A peer in the same AS is iBGP, one in another AS eBGP. Passed only with `bgp.enabled`. |
| `bgp.peers` | `PLEXUS_BGP_PEERS` | `[]` | The routers nodes peer with: `address` (IPv4), `asn`, optionally `port` (179) and optionally `nodeSelector`, a map of labels and values a node must all carry to peer with the router; without one every node does. A node follows its labels: adding or removing them starts or ends its sessions, and an ended session sends a cease so the router withdraws the node's routes at once. The agent reads them as `ASN@ADDRESS[:PORT][;KEY=VALUE...]`, comma-separated, and speaks BGP when the variable lists any. At least one with `bgp.enabled`; an address only once. |
| `bgp.serviceIPs` | `PLEXUS_BGP_SERVICE_IPS` | `[]` | Blocks (IPv4 CIDRs) of Service external IPs and load-balancer IPs the nodes announce as /32 routes: every node while the Service has a backend, or with `externalTrafficPolicy: Local` only the nodes with a backend of their own ([architecture](architecture.md#service-addresses)). Empty announces none, since anyone who may create a Service may set its external IPs. Must not overlap `clusterCIDR`. The agent then watches Services and endpoint slices, also with `services.enabled=false`. Passed only with `bgp.enabled`. |
| `resyncSeconds` | `PLEXUS_RESYNC_SECONDS` | `30` | How often routes and masquerade rules are re-applied without changes, to repair drift. At least 5. |
| `admissionPolicy.enabled` | | `true` | Install the ValidatingAdmissionPolicy `plexus-agent-nodes` and its binding, which let each agent change only its own node, and on it only its WireGuard key annotation, never its addresses ([security](architecture.md#security)). RBAC alone lets every agent patch every node's status. Needs Kubernetes 1.30 or newer with node names in pod-bound tokens (on by default, GA in 1.32); turn it off only where tokens carry none, as the agents could not publish their keys. |
| `flows.enabled` | `PLEXUS_FLOWS` | `true` | Observe the pods' flows with eBPF for `plexus observe`. Needs Linux 6.6 or later; with `policy.enabled=false`, an agent that cannot load it reports the observer unavailable and pods are unaffected. |
| `policy.enabled` | `PLEXUS_POLICY` | `true` | Enforce Kubernetes NetworkPolicy with eBPF ([network policy](network-policy.md)). Needs Linux 6.6 or later and the BPF file system at `/sys/fs/bpf`. An agent that cannot enforce exits, so its node stays `NotReady` instead of starting pods without their policies. |
| `services.enabled` | `PLEXUS_SERVICES` | `false` | Balance Services in eBPF instead of kube-proxy ([architecture](architecture.md#services)). Needs Linux 6.6 or later, cgroup v2 and the BPF file system at `/sys/fs/bpf`; the chart then mounts the node's `/sys/fs/cgroup` read-only. An agent that cannot balance exits, so its node stays `NotReady`. |
| `apiServer.host`, `apiServer.port` | `KUBERNETES_SERVICE_HOST`, `KUBERNETES_SERVICE_PORT` | none (the `kubernetes` Service), `6443` | The API server the agents use. Set it when the cluster runs without kube-proxy: nothing balances the `kubernetes` Service before the agents do. |
| `logging.level` | `PLEXUS_LOG_LEVEL` | `info` | `error`, `warn`, `info`, `debug`, `trace`, or per-module filters such as `plexus_agent=debug,info`. |
| `logging.format` | `PLEXUS_LOG_FORMAT` | `text` | `text` or `json` (one object per line). |
| `metrics.enabled`, `metrics.port` | `PLEXUS_METRICS_ADDR` | `true`, `9965` (`0.0.0.0:9965`) | Serve `/metrics` and `/healthz` on every node; `off` disables them. |
| `metrics.serviceMonitor.enabled` | | `false` | Create a ServiceMonitor for the Prometheus Operator. |
| `metrics.serviceMonitor.interval`, `.labels` | | `30s`, `{}` | Scrape interval and extra labels for the ServiceMonitor. |
| `image.repository`, `.tag`, `.digest`, `.pullPolicy` | | `ghcr.io/andreibadescu/plexus`, chart's appVersion, none, `IfNotPresent` | The agent image. A digest takes precedence over the tag. |
| `cni.binDir`, `cni.confDir` | | `/opt/cni/bin`, `/etc/cni/net.d` | Where the node's runtime looks for CNI plugins and configuration. |
| `resources`, `priorityClassName`, `nodeSelector`, `tolerations`, `updateStrategy`, `podAnnotations`, `podLabels`, `imagePullSecrets` | | see `values.yaml` | The usual DaemonSet scheduling knobs. The defaults run the agent on every Linux node, before other workloads. |

Advanced variables, without Helm values: `PLEXUS_SOCKET` (`/var/run/plexus/plexus.sock`),
`PLEXUS_STATE_DIR` (`/var/lib/plexus`), `PLEXUS_CNI_BIN_DIR`, `PLEXUS_CNI_CONF_DIR`,
`PLEXUS_PLUGIN` and `PLEXUS_CGROUP_DIR` (`/host/sys/fs/cgroup`, the node's cgroup hierarchy)
(the paths inside the agent's container).

Invalid settings stop the agent with a message naming the variable, rather than running with
a guess. The chart's schema catches most of them before the install.

## Examples

```sh
# A cluster with another pod network and a smaller MTU, logs for a pipeline:
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system \
  --set clusterCIDR=10.42.0.0/16 --set mtu=1450 --set logging.format=json

# A cluster without kube-proxy: plexus balances Services, agents reach the API server directly.
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system \
  --set services.enabled=true --set apiServer.host=10.0.0.10 --set apiServer.port=6443

# A dual-stack cluster: every pod gets an IPv4 and an IPv6 address, network policy covers
# both; kube-proxy balances.
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system \
  --set 'clusterCIDR=10.244.0.0/16\,fd00:10:244::/56'

# Nodes in different subnets, or a cloud network that drops pod addresses:
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system \
  --set routing.mode=geneve

# Pod traffic between nodes encrypted, on any network:
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system \
  --set routing.mode=wireguard

# Pod addresses routed by the network: each node announces its pod CIDR to two routers.
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system \
  --set bgp.enabled=true --set bgp.asn=64513 \
  --set bgp.peers[0].address=192.0.2.1 --set bgp.peers[0].asn=64512 \
  --set bgp.peers[1].address=192.0.2.2 --set bgp.peers[1].asn=64512

# The same, and the Service addresses in 198.51.100.0/24, each node to its rack's router.
helm install plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system \
  --set bgp.enabled=true --set bgp.asn=64513 --set 'bgp.serviceIPs={198.51.100.0/24}' \
  --set bgp.peers[0].address=192.0.2.1 --set bgp.peers[0].asn=64512 \
  --set bgp.peers[0].nodeSelector.rack=a \
  --set bgp.peers[1].address=192.0.2.65 --set bgp.peers[1].asn=64512 \
  --set bgp.peers[1].nodeSelector.rack=b

# Scraped by kube-prometheus-stack:
helm upgrade plexus oci://ghcr.io/andreibadescu/charts/plexus -n kube-system --reuse-values \
  --set metrics.serviceMonitor.enabled=true --set metrics.serviceMonitor.labels.release=kube-prometheus-stack
```
