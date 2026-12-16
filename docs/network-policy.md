# Network policy

plexus enforces Kubernetes NetworkPolicy (`networking.k8s.io/v1`) with eBPF programs on every
pod's interface. It is on by default (`policy.enabled`, see [configuration](configuration.md)).

## What is enforced

- **Isolation as Kubernetes defines it.** A pod selected by a policy with `Ingress` (or
  `Egress`) in its `policyTypes` accepts (or opens) only the connections some such policy
  allows; a pod no policy selects for a direction is unrestricted in it. Policies add up.
  Without `policyTypes`, a policy covers ingress, and egress if it has egress rules.
- **Peers** by `podSelector`, `namespaceSelector`, both together, or `ipBlock` with `except`.
  Selectors support `matchLabels` and the `In`, `NotIn`, `Exists` and `DoesNotExist`
  expressions; `kubernetes.io/metadata.name` selects a namespace by name. Address blocks
  match pod addresses too.
- **Both families.** In a [dual-stack](installation.md#dual-stack) cluster, IPv6 is judged
  by the same rules as IPv4: a selector matches both addresses of a pod, and an `ipBlock`
  matches addresses of its own family only, so `10.0.0.0/8` never admits IPv6 and
  `fd00::/8` never admits IPv4.
- **Ports** by protocol (TCP, UDP, SCTP), number, name and range (`endPort`). A rule without
  ports allows every port and protocol, ICMP and ICMPv6 included. IPv6 extension headers do
  not hide the ports: the programs step over up to six of them, and drop a packet whose
  transport header they cannot find.
- **Replies pass.** Replies to an allowed connection, and ICMP or ICMPv6 errors about it,
  pass in both directions whatever the other side's policies. An error is about a
  connection only when it goes to the source of the packet it quotes, so a pod cannot reach
  a peer its policies refuse by quoting a connection they allow, and only when the quoted
  header is of the error's own IP version. Other errors are judged as new packets.
- **Pods keep their own addresses.** A pod's packets with a source other than its own
  address of that family are dropped, and IPv6 from a pod without an IPv6 address (one
  started before its node had an IPv6 pod CIDR) too. IPv6 neighbour discovery with a hop
  limit of 255 and multicast listener messages with a hop limit of 1, addressed within the
  link, pass, as ARP does; with other hop limits they are judged as any ICMPv6 packet.
- **Pods are not routers.** Router advertisements and redirects a pod sends are dropped
  whatever its policies allow; those sent to a pod are judged as any ICMPv6 packet.
- **The pod's node** can always reach the pod and be reached from it, so kubelet probes work
  under any policy.
- **Services.** An egress rule judges a connection to a Service's cluster IP by its backends:
  it is allowed when every ready backend of that port is allowed. Egress rules can therefore
  name the pods behind a Service, and a pod reaches it by name once DNS is allowed too. The
  backends are the ones kube-proxy uses: endpoint slice ports without a name, without a
  number or numbered 0 give none, and a Service port without backends is refused. Each
  cluster IP of a dual-stack Service follows the backends of its own family. With
  plexus balancing Services (`services.enabled`), the pod's packets already carry the address
  of the backend chosen, so that backend decides.
- **From the first packet.** A new pod's ADD returns only once its rules are in place, so its
  containers never run unprotected. ADD needs the pod's namespace and name in `CNI_ARGS`,
  which containerd and CRI-O always pass, and fails without them, since no policy could
  select the pod. A policy created later applies as soon as each node's agent has seen it.
- **Only packets that can be judged.** A TCP, UDP, SCTP or ICMP packet whose header (20, 8,
  12 or 8 bytes) does not fit within the packet is dropped, whatever the policies: its ports
  cannot be read, and no receiver accepts it. That includes a first fragment too short to
  hold the header. Such packets count in `plexus_policy_drops_total` but show no flow.
- **While the agent is away.** The programs and their state are pinned in the BPF file
  system, so a restarting or missing agent leaves the last policies in force. An agent that
  cannot enforce policy exits, and its node goes `NotReady` instead of starting pods without
  their policies.

## Examples

```yaml
# Only pods labelled role=frontend reach the database, on its port named "postgres".
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: db, namespace: shop}
spec:
  podSelector: {matchLabels: {app: db}}
  policyTypes: [Ingress]
  ingress:
    - from: [{podSelector: {matchLabels: {role: frontend}}}]
      ports: [{port: postgres}]
---
# The frontend may resolve names and reach the database's Service, nothing else.
apiVersion: networking.k8s.io/v1
kind: NetworkPolicy
metadata: {name: frontend-egress, namespace: shop}
spec:
  podSelector: {matchLabels: {role: frontend}}
  policyTypes: [Egress]
  egress:
    - to: [{namespaceSelector: {matchLabels: {kubernetes.io/metadata.name: kube-system}},
            podSelector: {matchLabels: {k8s-app: kube-dns}}}]
      ports: [{protocol: UDP, port: 53}, {protocol: TCP, port: 53}]
    - to: [{podSelector: {matchLabels: {app: db}}}]
      ports: [{port: 5432}]
```

## Seeing what policies do

```console
$ plexus observe shop --verdict dropped
TIME (UTC)    NODE           DIRECTION  SOURCE               DESTINATION     PROTO  VERDICT  EVENT
14:20:03.512  plexus-worker  ingress    shop/scanner:51234   shop/db:5432    TCP    dropped  SYN
```

A dropped connection shows on the node of the pod whose policy refused it: as `ingress` on the
server's node, or `egress` on the client's. The agents export `plexus_policy_drops_total`,
`plexus_policy_isolated_pods`, `plexus_policy_rules` and `plexus_policy_syncs_total`
([observability](observability.md#metrics)).

## How it works

Every distinct label set (a pod's labels, its namespace's labels and the namespace) is one
**identity**. Each agent numbers the identities it knows, maps every pod address and Service
cluster IP to one, and every `ipBlock` prefix to another. For each local pod and direction it
writes the allowed identity, protocol and port blocks into a longest-prefix-match map. The
programs on the pod's interface look up the peer's identities and that map: a few lookups per
new connection, whatever the number of policies. A connection table records what was allowed,
so replies and the rest of a connection pass without another decision.
[Architecture](architecture.md#network-policy) has the details.

## Limits

- IPv4 and IPv6 are filtered; other traffic, such as ARP, passes. ICMP and ICMPv6 cannot
  be allowed by type: a rule allows them with every protocol or not at all.
- Host-network pods are not selected: their traffic is their node's, and other nodes'
  addresses are matched by `ipBlock` rules or rules for every peer. NodePort traffic that
  kube-proxy rewrote to a node's address counts as that node's.
- With kube-proxy, egress to NodePorts, external IPs and load-balancer addresses is judged by
  the address the pod used, and a backend added to a Service with labels the rules refuse is
  refused from the next sync, while kube-proxy may pick it before then. With plexus
  balancing Services, every connection is judged on its backend. Traffic from outside that
  plexus sends to a backend on another node arrives with the first node's address.
- With the Geneve overlay or WireGuard (`routing.mode: geneve` or `wireguard`), other nodes'
  own traffic, NodePort traffic they forward included, arrives from the first address of
  their pod CIDR (for example `10.244.2.1`) instead of their `InternalIP`. An `ipBlock`
  that should admit nodes needs those addresses; one for the whole cluster CIDR already
  covers them.
- A connection allowed once stays allowed while its entry in the connection table lasts,
  even if a policy change would now refuse it. An entry lasts until 6 hours (TCP) or 2
  minutes (other protocols) pass without a packet, or until the table, which holds 65,536
  connections per node and family, needs the room for newer ones and evicts the least
  recently used. A
  connection whose entry is gone is judged again at its next packet, by the policies then in
  force.
- Only a fragmented packet's first fragment is judged. Later fragments carry no ports and
  pass, and without the first fragment the receiver cannot reassemble the packet.
- Named ports in egress rules resolve per identity: if pods with the same labels name a port
  differently, every number is allowed.
- The maps hold 65,536 rules, 4,096 address prefixes of each family and 1,024 pod
  interfaces per node, far
  above the kubelet's default of 110 pods. A sync that does not fit fails
  (`plexus_policy_syncs_total{result="error"}`) and leaves the entries that fit; a pod
  interface without an entry has all its traffic dropped.
- Rules, connections and flows are keyed by the pod interface's index. The kernel hands out
  indexes cyclically, so one returns only after about two billion new interfaces on the node.
  A new pod's entries are written before it starts, so only a connection entry could outlive
  its interface, until it expires.
- AdminNetworkPolicy, layer-7 rules and deny rules are not supported.

## Requirements and turning it off

Linux 6.6 or later, the agent's `BPF` capability and the BPF file system mounted at
`/sys/fs/bpf` (systemd mounts it on common distributions; kind nodes need the host's, see
[installation](installation.md#try-it-on-kind)). With `policy.enabled=false` the agent
removes the pinned programs at its next start and policies have no effect.

Each agent caches every pod, namespace, network policy, Service and endpoint slice in the
cluster. On large clusters, raise `resources.limits.memory` (128 MiB by default) if agents are
killed for memory.
