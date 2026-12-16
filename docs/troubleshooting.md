# Troubleshooting

Start with `plexus status` ([CLI](cli.md)): it shows every node's agent, its address pool and
route sync, and exits 1 when a node is not fully served.

## Nodes stay NotReady

`kubectl describe node <node>` shows the runtime's reason.

- **`cni plugin not initialized`**: no agent has written its configuration on that node yet.
  Check `kubectl -n kube-system get pods -o wide -l app.kubernetes.io/name=plexus-agent` and
  the agent's logs. An agent waiting with `waiting for the node's pod CIDR` means the
  controller manager allocates no pod CIDRs (`--allocate-node-cidrs`).
- **`the plexus agent is not available`**: the configuration exists, but the agent is not
  running or not answering on its socket, or, with network policy on, its datapath is not
  running yet. An agent that exits with `network policies cannot be enforced on this node`
  lacks Linux 6.6, the `BPF` capability or the BPF file system at `/sys/fs/bpf` (kind nodes
  need the host's, see [installation](installation.md#try-it-on-kind)); the rest of its log
  line says which. Fix that, or set `policy.enabled=false`. With `services.enabled`, the node
  is also not ready until its Service maps are written, and while the Service programs are
  not attached to one of its interfaces: the message names them, and the agent's log says why
  (`cannot attach the Service programs`). The agent retries at every resync. An agent that
  exits with `Services cannot be balanced on this node` lacks the same, or cgroup v2 at
  `/sys/fs/cgroup`.
- **An agent exits with `the Geneve overlay cannot be set up on this node`** (with
  `routing.mode=geneve`): the rest of the line says why, typically a kernel without the
  `geneve` module, or another collect-metadata Geneve device already on the port
  (`ip -d link show type geneve`); change `routing.genevePort` or remove the other device.
- **An agent exits with `WireGuard cannot be set up on this node`** (with
  `routing.mode=wireguard`): typically a kernel without the `wireguard` module or the port
  taken (`ss -ulpn`); change `routing.wireguardPort` or free it. **`cannot publish the
  WireGuard key`**: the agent may not patch `nodes/status`; the chart grants it with
  `routing.mode=wireguard`, so a DaemonSet switched by hand lacks it. Followed by
  `denied request` from `ValidatingAdmissionPolicy 'plexus-agent-nodes'`: the chart's
  admission policy refused the write. `the plexus agent's token names no node` means the
  cluster's service account tokens carry no node name (Kubernetes before 1.30, or the
  `ServiceAccountTokenPodNodeInfo` feature turned off on 1.30 or 1.31): upgrade, or set
  `admissionPolicy.enabled=false` ([security](architecture.md#security)). Any other message
  of that policy means something tried to change more than the node's own key annotation.
- **An agent exits with `holds N leases for pod CIDR …, but this node now has …`**: the
  Node object was deleted and registered again with another pod CIDR. The agent reads the
  pod CIDR only when it starts, so the node's pods still have old addresses. Drain the node
  first, so the running agent frees them, then restart the agent; if leases remain, move
  `/var/lib/plexus/ipam.json` aside once no pods on the node use the old addresses.
- **An agent restarts with `restarting to set the overlay up again`**: the node's
  `InternalIP` or the MTU of its interface changed; the new agent uses the new value.
- **Agents cannot reach the API server** in a cluster without kube-proxy: set
  `apiServer.host` and `apiServer.port` ([configuration](configuration.md)).

## Pods stay in ContainerCreating

`kubectl describe pod <pod>` shows the plugin's error with its CNI code:

| Code | Meaning | What to check |
| --- | --- | --- |
| 11 | The agent is not running on the node, or could not attach the datapath yet | The agent's pod and logs on that node; a pod the agent's caches do not know yet (`refusing to attach`) |
| 50 | STATUS: the agent is not available | Same as 11 |
| 100 | No address left in the node's pod CIDR | `plexus_ipam_allocated_addresses`; a bigger node CIDR (`--node-cidr-mask-size`) |
| 101 | Creating or removing interfaces or routes failed | The details in the event; the node's kernel log |
| 102 | The agent refused the request or failed to save its state | The agent's logs; disk space on the node; with policy on, an ADD without `K8S_POD_NAMESPACE` and `K8S_POD_NAME` in `CNI_ARGS` |
| 1, 4, 6, 7 | Version, environment or configuration problems | The CNI configuration in `/etc/cni/net.d` |

## Pods can't reach pods on other nodes

On a node (with kind: `docker exec <node> ...`):

```sh
ip route show proto 112   # one route per other node's pod CIDR, plus unreachable for its own
ip route show proto 113   # one /32 per local pod
```

Missing routes mean the agent can't see the other nodes' pod CIDRs or addresses, or fails to
sync (`plexus_route_syncs_total{result="error"}`). If the routes exist, check that the nodes
can reach each other directly: native routing needs one L2 network. If the network between
them drops pod addresses, use `routing.mode=geneve` or `wireguard`
([installation](installation.md#nodes-on-different-networks)).

With the overlay, each route reads `encap ip id 1 src <this node> dst <other node> ttl 64 dev
plexus-geneve`, and `ip -d addr show plexus-geneve` holds the first address of the node's pod
CIDR. Then check that UDP 6081 passes between the nodes' `InternalIP`s (cloud firewalls and
security groups), that `nft list table ip plexus` lists the other nodes in its `input`
chain, and the device's counters (`ip -s link show plexus-geneve`): transmitted packets
without received ones on the other node point at the network.

With WireGuard, each route reads `dev plexus-wg scope link src <first address of the pod
CIDR>`. Check that every node carries the annotation
`plexus.andreibadescu.com/wireguard-public-key`, that `plexus_wireguard_peers` on each node
is the number of other nodes, that the agent logs no `not a WireGuard peer` warning (two
nodes with the same key after cloning a disk: delete `/var/lib/plexus/wireguard.key` and
`plexus-wg` on one and restart its agent), and that UDP 51871 passes between the nodes'
`InternalIP`s. A node without a key is unreachable from pods on other nodes, never reached
in clear.

In a dual-stack cluster, `ip -6 route show proto 112` lists the IPv6 routes: natively via the
other nodes' IPv6 `InternalIP`s (a node without one gets none: check `kubectl get node -o
wide`), with Geneve and WireGuard as above with the IPv6 pod CIDRs, and `ip -6 route show
proto 113` one /128 per local pod. Check `net.ipv6.conf.all.forwarding` on every node (the
agent warns when it is 0). A node without an IPv6 pod CIDR keeps its agent waiting and the
node `NotReady`: the agent logs `waiting for the node's IPv6 pod CIDR inside the cluster CIDR`,
and kube-controller-manager needs both CIDRs in `--cluster-cidr`. An agent that exits with
`plexus-geneve would get MTU …` (or `plexus-wg`) runs on an interface whose MTU leaves the
device less than the 1280 bytes IPv6 needs: raise the node interface's MTU to the value the
message names. With policy on, `plexus observe --protocol icmpv6` and `--verdict dropped`
show what IPv6 traffic the policies refuse, as for IPv4.

## A network policy refuses or allows the wrong traffic

```sh
plexus observe NAMESPACE --verdict dropped   # what policies dropped, and on which side
kubectl describe networkpolicy -n NAMESPACE  # how Kubernetes read the policy
```

A connection is refused on the node of the pod whose policy refused it: `ingress` on the
server's node, `egress` on the client's. Common causes: an egress policy without DNS (allow
UDP and TCP 53 to the cluster DNS pods), a selector that misses the namespace
(`kubernetes.io/metadata.name` selects one by name), a Service with one backend the rules
refuse, or traffic from another node's address, such as NodePort traffic, which only
`ipBlock` rules or rules for every peer match. Connections allowed before a policy change
stay allowed while their connection entry lasts ([limits](network-policy.md#limits)).
`plexus_policy_syncs_total{result="error"}` rising means the agent cannot write its maps;
its log says why. [Network policy](network-policy.md) lists what is supported.

## Pods can't reach the outside

```sh
nft list table ip plexus  # the masquerade rule for traffic leaving the cluster CIDR
```

The rule's CIDR must contain every pod address. If `clusterCIDR` is wrong, pod traffic to
other nodes gets masqueraded, or traffic to the outside doesn't.

## A BGP session is not established

```sh
plexus bgp                                    # every session: state, how long, last error
kubectl -n kube-system logs <agent> | grep BGP
```

- **`connecting: Connection refused`** or **`connecting: timed out`**: the router does not
  listen on that address and port, or a firewall drops TCP 179 from the node. The agent
  connects from the node's own address, normally its `InternalIP`.
- **`the peer closed the connection`** right after connecting: the router does not accept
  the node as a neighbour (no passive neighbour or dynamic range covering its address).
- **`received NOTIFICATION 2/2 OPEN message error: bad peer AS`**: the router expects
  another AS from the node than `bgp.asn`. **`sent NOTIFICATION 2/2 …`**: the router speaks
  as another AS than its `asn` in `bgp.peers`.
- **`sent NOTIFICATION 4/0 hold timer expired`**: the router stopped sending keepalives.
- Established, but machines behind the router still cannot reach pods: check that the
  router installed the route (`show ip bgp`, then its routing table; an eBGP router may need
  `no bgp ebgp-requires-policy` or a policy that accepts the prefix), that the clients route
  through it, and that NetworkPolicy allows them.

The agent retries every failed session after a wait between half and all of a delay that
doubles from 1 s to 30 s; a session that is down never makes the node `NotReady`.

- **A node has no session with a router** (no row in `plexus bgp`): the peer's
  `nodeSelector` does not match the node's labels (`kubectl get node <node> --show-labels`);
  every label must be there with exactly that value. The agent logs "BGP peer chosen for
  this node" and "no longer chosen" as the labels change. With no row anywhere,
  `plexus bgp` says that no peer is chosen for any node.

## A Service address is not announced

```sh
plexus bgp -o json                            # the prefixes each session announces
kubectl -n kube-system logs <agent> | grep 'BGP announcements changed'
```

- The address must lie inside `bgp.serviceIPs`, which is empty by default.
- It must be an external IP, or a load-balancer IP in the Service's status: plexus does not
  assign load-balancer IPs. Load-balancer IPs with `ipMode: Proxy` and those of Services
  with `loadBalancerSourceRanges` are not announced, as plexus does not serve them.
- The Service needs a ready (or serving terminating) backend. With
  `externalTrafficPolicy: Local`, only the nodes with a backend of their own announce it, so
  a node without one is right not to.
- Announced but not reached: the router must accept /32 routes from the nodes (an eBGP
  router may need a policy for them) and use multipath to spread clients over the nodes.

## `plexus observe` shows no flows for a node

`plexus observe` names each node it could not read. "The flow observer is unavailable" carries
the reason, also in the agent's log (`flow observer unavailable`):

- **Linux older than 6.6**: the observer attaches through TCX links, which need 6.6.
- **`Operation not permitted`**: the agent lacks the `BPF` capability, for example because a
  policy removed it.
- **A verifier error**: the kernel rejected the programs; please report it with the kernel
  version.

`plexus_flow_interfaces` should equal the number of `plx…` interfaces on the node. With
network policy off, pod networking never depends on the observer; with it on, an agent whose
programs cannot load exits instead (see [Nodes stay NotReady](#nodes-stay-notready)).

`plexus observe --follow` printing `the agent ended the stream` for a node after the CLI was
suspended or stuck: the agent ends a stream whose client takes no data for 10 seconds, and
logs `the flow client took no data`. Start the command again. Flows missing under load show
up in `plexus_flow_events_lost_total`, and a frame with a VLAN tag is never observed.

## A Service does not answer

With `services.enabled`:

- **"Connection refused" at once**: the Service port has no backends the node may use. Check
  `kubectl get endpointslices -l kubernetes.io/service-name=<name>` for ready endpoints with a
  port of the right name and protocol. With `internalTrafficPolicy: Local`, the client's node
  needs a backend of its own.
- **A NodePort answers on some nodes only**: with `externalTrafficPolicy: Local`, only nodes
  with a backend answer, by design. NodePorts answer on the addresses of the node's
  interfaces, not on `127.0.0.1`.
- **An external IP, load-balancer IP or NodePort on a node's own address at port 32768 or
  above answers pods but not clients outside**: masqueraded replies and the node's own
  sockets use those ports, so the frontend is not served from outside. The agent logs it
  (`not serving these from outside the node`) and `plexus_service_frontends_refused` counts
  it. Use a port below 32768, or an address that is not the node's.
- **A client that reuses its source port** reaches a current backend: flows to a pod no
  endpoint slice lists any more are cleared at the next sync. A terminating pod still listed
  keeps its TCP connections.
- **SCTP Services** are not balanced; keep kube-proxy for them.
- `plexus_service_syncs_total{result="error"}` rising means the maps cannot be written; the
  agent's log says why. `plexus_service_frontends` counts what the node balances.
  `plexus_service_interfaces_failed` above 0 means an interface lacks the Service programs,
  and the node is `NotReady` until they are attached.

## Inspecting a node

```sh
cat /var/lib/plexus/ipam.json          # addresses held, by container and pod
ls -l /opt/cni/bin/plexus /etc/cni/net.d/05-plexus.conflist
ip -d link show type veth              # one plx… interface per pod
ip -d link show plexus-geneve          # the overlay device, with routing.mode=geneve
ip -d link show plexus-wg              # the WireGuard device, with routing.mode=wireguard
ls /sys/fs/bpf/plexus/NODE             # pinned policy maps (v1) and links
ls /sys/fs/bpf/plexus/NODE/services    # pinned Service maps (v1) and links
curl -s localhost:9965/metrics         # the agent's metrics
```
