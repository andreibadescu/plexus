# Architecture

plexus has three parts:

- **`plexus-cni`**, the plugin. The container runtime runs it once per pod operation (ADD,
  DEL, CHECK, STATUS, GC) with the pod's network namespace. It wires interfaces and holds
  no state.
- **`plexus-agent`**, a DaemonSet with one agent per node. It owns the node's pod addresses,
  answers the plugin over a unix socket, routes to the other nodes, masquerades traffic
  leaving the cluster, installs the plugin and its CNI configuration on the node, and
  enforces network policies and observes the pods' flows with eBPF.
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
`Ready` only when pods can actually be wired: with network policy on, STATUS also waits
until the datapath runs with every policy written.

## Network policy

```text
 pod ──► from_pod (TCX ingress of plx…)              to_pod (TCX egress of plx…) ──► pod
         the pod's egress rules, peer = destination   the pod's ingress rules, peer = source
              │                                             │
              ▼  IDENTITIES  address → identity (pods, Service IPs, the node = host)
                 CIDRS       longest prefix → identity (every ipBlock and exception)
                 POLICY      interface, identity, direction, protocol, port block → allowed
                 CONNTRACK   interface, tuple → last seen (replies, later packets)
                 ENDPOINTS   interface → the pod's address, isolation flags
```

- **Label identities.** Every distinct label set (a pod's labels, its namespace's labels and
  the namespace) is one identity. Policies select by labels only, so the agent writes rules
  per identity, not per address, and maps every pod address to its identity. Numbers are
  local to each node: nothing on the wire carries them, since plexus routes pod addresses
  unchanged. A number is never reused while an agent runs, and a new agent numbers above
  those its maps already hold.
- **Address blocks as prefixes.** Every `ipBlock` CIDR and exception is a prefix with an
  identity. Prefixes nest or do not overlap, so an address's longest matching prefix decides
  which blocks contain it, and a rule for a block lists the prefixes inside it and outside
  its exceptions. Pod addresses are looked up as pods and as prefixes.
- **One decision per connection.** The program on the pod's interface drops packets whose
  transport header does not fit within the IPv4 packet (its total length, not the frame,
  which can carry padding) and packets the pod sends from another address. It passes packets
  that match `CONNTRACK` (replies and later packets of an allowed connection, and ICMP errors
  about one) and traffic to and from the node, and otherwise looks up the peer's identities
  in `POLICY`: its pod or Service identity, its prefix and "any". `POLICY` is a
  longest-prefix-match trie whose keys end with the protocol and the port in network order,
  so one entry covers every protocol, every port of one, or an aligned block of a range. An
  allowed packet is recorded in `CONNTRACK`, an LRU table of 65,536 connections per node.
- **Services before NAT.** Egress is decided where the pod sends, before kube-proxy rewrites
  a cluster IP, so each Service's cluster IP has an identity, allowed for a port when the
  rules allow every ready backend of it. Ingress is decided after kube-proxy, on the real
  client and port.
- **No gaps.** The plugin's ADD asks the agent to `attach` after wiring a pod; the agent writes
  the pod's rules, attaches the programs and only then answers, so containers start
  isolated. An ADD without the pod's namespace and name is refused before anything is wired,
  since no policy could select the pod. Changes in pods, namespaces, policies, Services or
  endpoint slices are gathered for 200 ms, recomputed and written as a difference: new rules
  first, then identities and isolation flags, then removals.
- **Pinned.** With policy on, the maps live under `/sys/fs/bpf/plexus/NODE/v1` and the TCX
  links under `.../links`. A restarting or missing agent leaves the last policies in force; a
  new one loads its programs against the same maps, writes the difference once its caches are
  synced and swaps the program of each link atomically (`bpf_link_update`). An agent that
  cannot load or pin them exits, so its node goes `NotReady` rather than start pods
  unprotected.

## The flow observer

```text
 pod netns          host side plx… (both TCX hooks)              agent
 eth0  ───────────► ingress: from_pod ──┐                       ring buffer reader
       ◄─────────── egress:  to_pod  ───┤ LRU flow table        → recent flows (1,024)
                                        └► ring buffer ────────► followers, plexus observe
```

- **The same two traffic-control programs per pod interface** that enforce network policy
  (`crates/plexus-agent/bpf/datapath.bpf.c`, C compiled with clang, MIT OR GPL-2.0). They
  parse Ethernet, IPv4 and the TCP, UDP, SCTP or ICMP header once, decide, then look the flow
  up in an LRU hash table (16,384 flows) and write a 40-byte event with the verdict to a
  256 KiB ring buffer for a new flow, a flow silent for 30 seconds, or a TCP SYN, FIN or RST
  the flow has not reported. Observing never changes a packet. Frames that still carry a VLAN
  tag, TCP headers shorter than 20 bytes and transport headers cut short by the end of the
  IPv4 packet are not observed. Events dropped on a full ring buffer are counted per CPU and
  read every second. Load-time switches turn observation and enforcement on or off, and the
  verifier removes the code that is off.
- **Links.** The agent loads the programs with aya and attaches them through TCX links
  (Linux 6.6+), found through netlink link events and re-listed at every resync. With policy
  off, the agent holds the links: when it stops, the kernel detaches the programs, so nothing
  is left running that nobody reads. With policy on, the links are pinned (above).
- **To the CLI.** The agent reads the ring buffer on a thread woken by the kernel, names its
  own pods' addresses, keeps the last 1,024 flows and streams them, as JSON lines, to
  `plexus-agent observe` over its socket, ending a stream whose client cannot take a line for
  10 seconds. The CLI runs that command in each agent pod and names the remaining addresses
  from the agents' inventories.
- **Isolated failures.** With policy off, if the observer cannot load or attach, the agent
  logs why, reports it to flow requests and to `plexus_flow_observer_up`, and carries on.
  Addresses, routes and readiness never depend on it.

## Security

- The agent runs as root, because it writes the node's CNI directories. It drops every
  capability except `NET_ADMIN` (routes, nftables, attaching programs) and `BPF` (loading
  them), has a read-only root filesystem, no privilege escalation and the default seccomp
  profile. From the API it reads Nodes, and with policy on pods, namespaces, network
  policies, Services and endpoint slices; it writes nothing.
- The programs read packet headers up to the ports and TCP flags, and the headers of the
  packet an ICMP error reports, only within the IPv4 packet, never payloads. The pinned
  policy maps and links are in a root-only directory of the BPF file system; the flow maps
  are not pinned, so no other process can open them. Flows are visible to whoever may exec
  into the agent pods.
- A pod's packets with a source address other than its own are dropped, so no pod can take
  another's identity.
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
| NetworkPolicy | eBPF, node-local label identities, Service backends resolved before NAT | eBPF, cluster-wide identities, its own Service load balancing |
| Visibility | Prometheus metrics, eBPF flow events with verdicts (`plexus observe`) | Hubble flows and metrics |
| IPAM | per-node CIDR from Kubernetes | several modes |
