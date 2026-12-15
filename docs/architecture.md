# Architecture

plexus has three parts:

- **`plexus-cni`**, the plugin. The container runtime runs it once per pod operation (ADD,
  DEL, CHECK, STATUS, GC) with the pod's network namespace. It wires interfaces and holds
  no state.
- **`plexus-agent`**, a DaemonSet with one agent per node. It owns the node's pod addresses,
  answers the plugin over a unix socket, routes to the other nodes, masquerades traffic
  leaving the cluster, installs the plugin and its CNI configuration on the node, and
  observes the pods' flows with eBPF.
- **`plexus-api`**, the JSON protocol between the two: one request and one answer per
  connection on `/var/run/plexus/plexus.sock`.

## The datapath

```text
 pod netns                     node (host netns)                          other node
 eth0 10.244.1.5/32            plx3fa9c2e81d04 (no address)
 default via 169.254.1.1  ───► 10.244.1.5/32 dev plx… proto 113
 neigh 169.254.1.1 =           10.244.2.0/24 via 172.18.0.4 proto 112 ────► 172.18.0.4
   MAC of plx…                 unreachable 10.244.1.0/24 proto 112
                               nftables table ip plexus: masquerade 10.244/16 → outside
```

- **A routed veth pair per pod, no bridge.** The pod side is `eth0` with a /32 address. Its
  default gateway is the link-local 169.254.1.1, and a permanent neighbour entry maps that
  to the host side's MAC, so every packet from the pod enters the node's routing table. The
  host side has no address; a /32 route sends the pod's address into it. Calico routes the
  same way (with proxy ARP), and Cilium attaches its eBPF programs to this host-side
  interface, which is where plexus's flow observer runs too.
- **Routes between nodes ("native routing").** The agent watches Nodes and installs one
  route per other node: its pod CIDR via its `InternalIP`. That is Cilium's
  `routingMode: native` with `autoDirectNodeRoutes`, and it needs the nodes on one L2
  network. An overlay (VXLAN or Geneve) is on the roadmap for networks that don't route
  pod addresses.
- **Its own CIDR unreachable.** Packets for an address in the node's CIDR that no pod holds
  are dropped instead of following the default route out of the node.
- **Masquerade.** Traffic from pods to anything outside the cluster CIDR leaves with the
  node's address, because only node addresses route outside the cluster. Traffic inside the
  cluster keeps pod addresses.
- **Ownership marks.** Routes the agent manages carry protocol 112, pod routes protocol 113
  (`ip route show proto 112`). The agent deletes stray protocol 112 routes and never touches
  others.

### A packet's path

1. **Same node:** pod A → its gateway (the host side of its veth) → the node's /32 route
   for pod B → pod B's veth.
2. **Other node:** pod A → host side → `10.244.2.0/24 via 172.18.0.4` → node 2 → its /32
   route for the pod. No encapsulation and no NAT, so the server sees pod A's address.
3. **Service:** kube-proxy's iptables rules rewrite the ClusterIP to a backend pod as the
   packet enters the node from pod A's veth. From there it is case 1 or 2.
4. **Outside:** pod A → host side → default route; the nftables `postrouting` rule
   masquerades it to the node's address.

## Addresses

Each node's agent hands out addresses from that node's pod CIDR, as /32s. The network
address, the broadcast address and the first address are never used; a /24 holds 253 pods.
Freed addresses are not reused straight away. The pool is saved to
`/var/lib/plexus/ipam.json` after every change. It is written to a temporary file first and
renamed, so a crash leaves the old or the new file. If saving fails, the change is undone.

If the file is unreadable, or holds addresses for a CIDR the node no longer has, the agent
refuses to start. Starting empty could hand out addresses that running pods still use.

## Plugin and agent

The plugin derives interface names from the pod: `plx` plus 48 bits of an FNV-1a hash of
the container ID and interface name. That way DEL finds what ADD created without storing
anything. A failed ADD removes its interfaces and frees the address. DEL and GC succeed for
pods plexus doesn't know.

When the agent is down, ADD and DEL answer CNI error 11 ("try again later"), and STATUS
answers 50, which makes containerd report the node `NotReady`. New pods wait instead of
starting without a network.

The agent writes the CNI configuration last: after it knows the pod CIDR, has applied the
masquerade rules, listens on its socket and has installed the plugin. A node becomes
`Ready` only when pods can actually be wired.

## The flow observer

```text
 pod netns          host side plx… (both TCX hooks)              agent
 eth0  ───────────► ingress: flow_from_pod ──┐                  ring buffer reader
       ◄─────────── egress:  flow_to_pod  ───┤ LRU flow table   → recent flows (1,024)
                                             └► ring buffer ───► followers, plexus observe
```

- **Two traffic-control programs per pod interface** (`crates/plexus-agent/bpf/datapath.bpf.c`,
  C compiled with clang, MIT OR GPL-2.0). They parse Ethernet, IPv4 and the TCP, UDP or ICMP
  header, look the flow up in an LRU hash table (16,384 flows) and write a 40-byte event to a
  256 KiB ring buffer for a new flow, a flow silent for 30 seconds, or a TCP SYN, FIN or RST
  the flow has not reported. They always return `TCX_NEXT`: packets continue unchanged.
  Frames that still carry a VLAN tag and TCP headers shorter than 20 bytes are skipped.
  Events dropped on a full ring buffer are counted per CPU and read every second.
- **Links the agent holds.** The agent loads the programs with aya and attaches them through
  TCX links (Linux 6.6+), found through netlink link events and re-listed at every resync.
  When the agent stops, its links close and the kernel detaches the programs, so nothing is
  left running that nobody reads.
- **To the CLI.** The agent reads the ring buffer on a thread woken by the kernel, names its
  own pods' addresses, keeps the last 1,024 flows and streams them, as JSON lines, to
  `plexus-agent observe` over its socket, ending a stream whose client cannot take a line for
  10 seconds. The CLI runs that command in each agent pod and names the remaining addresses
  from the agents' inventories.
- **Isolated failures.** The observer starts after the agent serves the plugin. If it cannot
  load or attach, the agent logs why, reports it to flow requests and to
  `plexus_flow_observer_up`, and carries on. Addresses, routes and readiness never depend on
  it.

## Security

- The agent runs as root, because it writes the node's CNI directories. It drops every
  capability except `NET_ADMIN` (routes, nftables, attaching programs) and `BPF` (loading the
  flow observer), has a read-only root filesystem, no privilege escalation and the default
  seccomp profile. It can only read Nodes from the API.
- The flow observer reads packet headers up to the ports and TCP flags, never payloads. Its
  maps are not pinned, so no other process can open them. Flows are visible to whoever may
  exec into the agent pods.
- The socket is mode 0600 in a 0700 directory. The plugin, run by the container runtime as
  root, is the only client.
- Images are built from static musl binaries on Alpine, scanned with Trivy, signed with
  cosign and published with SBOMs.

## Compared with Cilium

| | plexus today | Cilium |
| --- | --- | --- |
| Pod wiring | routed veth, static gateway neighbour | routed veth, eBPF |
| Between nodes | native routing | native routing or VXLAN/Geneve |
| Services | kube-proxy | eBPF kube-proxy replacement |
| NetworkPolicy | not yet (roadmap: eBPF, label identities) | eBPF, identities |
| Visibility | Prometheus metrics, eBPF flow events (`plexus observe`) | Hubble flows and metrics |
| IPAM | per-node CIDR from Kubernetes | several modes |
