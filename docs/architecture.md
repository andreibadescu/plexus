# Architecture

plexus has three parts:

- **`plexus-cni`**, the plugin. The container runtime runs it once per pod operation (ADD,
  DEL, CHECK, STATUS, GC) with the pod's network namespace. It wires interfaces and holds
  no state.
- **`plexus-agent`**, a DaemonSet with one agent per node. It owns the node's pod addresses,
  answers the plugin over a unix socket, routes to the other nodes, can announce its pod
  CIDR and Service addresses to routers over BGP, masquerades traffic leaving the cluster,
  installs the plugin and its CNI configuration on the node, and enforces network policies,
  observes the pods' flows and balances Services with eBPF.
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
  network. For networks that don't carry pod addresses, `routing.mode: geneve` sends the
  same traffic through an overlay ([below](#the-geneve-overlay)).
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
3. **Service:** with `services.enabled`, plexus rewrites the socket's destination from the
   cluster IP to a backend when pod A connects, so the first packet already carries the
   backend's address ([Services](#services)); otherwise kube-proxy's iptables rules rewrite it
   as the packet enters the node from pod A's veth. From there it is case 1 or 2.
4. **Outside:** pod A → host side → default route; the nftables `postrouting` rule
   masquerades it to the node's address.

## The Geneve overlay

With `routing.mode: geneve`, case 2 above goes through a tunnel instead of the network
between the nodes:

```text
 node 172.18.0.3                                                   node 172.18.0.4
 10.244.2.0/24 encap ip id 1 src 172.18.0.3 dst 172.18.0.4 ttl 64
   dev plexus-geneve src 10.244.1.1  ──► UDP 172.18.0.3 → 172.18.0.4:6081 ──►  plexus-geneve
 plexus-geneve: 10.244.1.1/32                [IPv4 10.244.1.5 → 10.244.2.7]     → 10.244.2.7/32 dev plx…
```

- **One device, one route per node.** `plexus-geneve` is a Geneve device in collect-metadata
  mode that carries IPv4 directly, with no inner Ethernet header (Linux 5.18+): no MACs, no
  neighbour or forwarding tables. Each route to another node's pod CIDR is a kernel
  lightweight-tunnel route that names that node's `InternalIP` as tunnel destination, so the
  routes are the whole state, as with native routing. Pods keep their addresses inside the
  tunnel, so policies, flows and Services see the same packets as before.
- **A node-side address.** The device holds the first host of the node's pod CIDR, which IPAM
  never hands out, and the overlay routes use it as preferred source. The node's own
  connections to remote pods, and NodePort traffic masqueraded to a backend on another node,
  leave from it, so the replies come back through the overlay. Remote pods therefore see the
  node's traffic from that address rather than its `InternalIP`.
- **MTU.** The overlay adds 36 bytes (outer IPv4, UDP, Geneve). Unless `mtu` is set, pods get
  the MTU of the node's interface holding its `InternalIP`, minus 36.
- **Only nodes send into it.** Packets that arrive through the device enter the node as if a
  pod sent them, so the `plexus` nftables table drops Geneve from any source other than a
  node's `InternalIP` over IPv4, updated as nodes come and go, and all Geneve over IPv6 (the
  device listens on both; nodes talk over IPv4). The filter also matches packets that arrive
  decapsulated: one to the Geneve port would be decapsulated again by the same socket, so a
  pod could smuggle a packet with any source inside. Reverse-path filtering also drops inner
  sources the overlay would not route back. This keeps out hosts outside the cluster, not a
  machine that forges a node's address on the network; [WireGuard](#wireguard-encryption)
  authenticates every packet.
- **Repair and switching.** The agent checks the device at every sync and creates it again if
  it is gone; an agent that cannot create it at start exits, so its node stays `NotReady`.
  Back on `native`, it deletes the device and its routes. The device, its routes and the
  filter stay in the kernel while the agent restarts.
- The Service interface programs are not attached to `plexus-geneve`, and its address is no
  NodePort address: it carries traffic between nodes only.

## WireGuard encryption

With `routing.mode: wireguard`, case 2 goes through WireGuard: encrypted and authenticated
in UDP between the nodes' `InternalIP`s.

```text
 node 172.18.0.3                                                   node 172.18.0.4
 10.244.2.0/24 dev plexus-wg scope link src 10.244.1.1
   peer <key of 172.18.0.4>: endpoint 172.18.0.4:51871, allowed 10.244.2.0/24
                             ──► UDP 172.18.0.3 → 172.18.0.4:51871 ──►  plexus-wg
 plexus-wg: 10.244.1.1/32        [encrypted: IPv4 10.244.1.5 → 10.244.2.7]  → 10.244.2.7/32 dev plx…
```

- **One device, one route and one peer per node.** `plexus-wg` is the kernel's WireGuard
  device, listening on UDP 51871 (`routing.wireguardPort`; not WireGuard's customary 51820,
  so a tunnel of your own does not collide). Each other node is a peer with its public key,
  its `InternalIP` as endpoint and its pod CIDR as allowed addresses; the route to that CIDR
  only names the device, which picks the peer by destination. WireGuard checks every
  decrypted packet's source against the sending peer's allowed addresses, so a node can only
  send from its own pod CIDR, and drops anything from senders without a peer key.
- **Keys.** Each agent generates its private key once (32 random bytes, clamped as X25519
  requires) and keeps it in `/var/lib/plexus/wireguard.key`, mode 0600, written atomically;
  it never reaches the API or the logs. The kernel derives the public key, which the agent
  publishes as the node annotation `plexus.andreibadescu.com/wireguard-public-key` through
  `nodes/status`, limited to its own node by an [admission policy](#security), and puts back
  at every sync if it is changed. The key survives agent restarts and reboots, so peers keep
  their sessions. To rotate it, delete the file and `plexus-wg` on the node and restart its
  agent.
- **Peers by difference.** At every sync the agent reads the device's peers and changes only
  what differs: new nodes are added, moved ones updated, gone ones removed. Unchanged peers
  are not touched, so their sessions stay up. A node publishing this node's own key, or a
  key an earlier node already uses (a cloned disk), is skipped with a warning.
- **Fail closed.** The routes to every other node go into `plexus-wg` whether or not that
  node has published a key. WireGuard drops packets for a node without a peer, so a new node
  is reached once the others have read its key, and nothing is ever sent in clear instead.
- **Node-side address, MTU, repair, switching** work as with Geneve: the device holds the
  first host of the pod CIDR; pods get the interface MTU minus 60 (outer IPv4, UDP and
  WireGuard's 32 bytes); a deleted device is created again with the same key; an agent that
  cannot create the device or publish its key at start exits, so its node stays `NotReady`;
  switching to another mode deletes the device.
- **What is encrypted.** Pod traffic between nodes, and the node's own traffic to pods on
  other nodes, which leaves from the device's address. Not encrypted: traffic between node
  addresses (host-network pods, the kubelet, the API server) and pod traffic to another
  node's own address, which leaves masqueraded.

### The overlay follows the node

Geneve and WireGuard are set up from the node's `InternalIP` and the MTU of the interface
holding it. The agent compares the `InternalIP` at every node sync and the MTU at every
resync; when either changes it exits, naming the old and new value, and the restarted agent
sets the overlay up from the new ones. Traffic keeps flowing on the kernel's state
meanwhile; pods keep their MTU until they are recreated.

## BGP

With `bgp.enabled`, each agent announces its node's pod CIDR to the routers `bgp.peers`
chooses for it, so the network routes pod addresses to the node that holds them, and with
`bgp.serviceIPs` the Service addresses the node serves:

```text
 node 172.18.0.3 (AS 64513)                 router 172.18.0.9 (AS 64512)
 agent ──TCP 172.18.0.3:4xxxx → :179──►     10.244.1.0/24 via 172.18.0.3   (learned)
   OPEN, KEEPALIVE, UPDATE 10.244.1.0/24    10.244.2.0/24 via 172.18.0.4   (from the next node)
   next hop 172.18.0.3, End-of-RIB          client → 10.244.1.5: routed to 172.18.0.3
```

- **Announce only.** The agent connects to every peer from the node and listens on no port,
  so no node opens a port and the agent needs no privilege to bind 179. Routers must accept
  the session: a passive neighbour, or a dynamic-neighbour range covering the nodes (FRR's
  `bgp listen range`). The agent installs nothing its peers send, so a peer cannot change
  how the node routes, and routes between nodes stay as `routing.mode` sets them. Machines
  outside the cluster that route through the peers reach pods by their addresses, and pods
  see the clients' real addresses. With masquerade off, pods' own connections leave with
  their addresses too.
- **The node's prefixes.** Each agent announces its node's pod CIDR and the Service
  addresses it serves (below), with the local address of the connection (normally the
  `InternalIP`) as next hop, and the `InternalIP` as router ID. For eBGP the AS path holds
  the node's AS; for iBGP it is empty, with local preference 100. 4-octet AS numbers work,
  and a peer without them gets `AS_TRANS` and an `AS4_PATH`. When the prefixes change, the
  session withdraws those that left and announces those that joined, without a reset, in
  messages of at most 4,096 bytes.
- **A speaker of its own** in `crates/plexus-agent/src/bgp.rs`: OPEN with capabilities for
  IPv4 unicast, 4-octet AS numbers and graceful restart; UPDATE and End-of-RIB; KEEPALIVE
  every third of the negotiated hold time (90 s offered); NOTIFICATION for every error it
  detects (bad marker, length or type, another AS, an unacceptable hold time, a bad router
  ID, an unexpected message, an expired hold timer). A failed session is retried after a
  delay that doubles from 1 s to 30 s, each wait drawn at random between half the delay and
  all of it, so nodes that lost their sessions together, when a router restarts, reconnect
  spread out.
- **Kept while the agent restarts.** The OPEN offers graceful restart with a restart time of
  120 s and the forwarding state kept. A peer that supports it keeps the node's route while
  the connection is down, as the kernel keeps forwarding, and drops what the new agent does
  not announce again by its End-of-RIB. The agent stops by closing its connections without a
  NOTIFICATION, which would make the peer drop the route at once. The cost: a node removed
  for good, or BGP turned off, keeps its route at the routers for up to 120 s. FRR keeps a
  dynamic neighbour that dropped for the whole restart time and refuses its new session
  meanwhile, so list the nodes as neighbours there
  ([installation](installation.md#routing-pod-addresses-with-bgp)).
- **Never in the way.** The node's readiness does not depend on BGP. Each session's state,
  the prefixes it announced and its last error are logged, shown by `plexus bgp` and counted
  in `plexus_bgp_session_up`.

### Service addresses

With `bgp.serviceIPs`, a node also announces, as /32 routes, the Service external IPs and
load-balancer IPs inside those blocks that it serves to traffic from outside with a backend,
exactly as the Service balancer computes them:

```text
 solo: externalIPs 198.51.100.80, cluster policy,    router:
       one backend on node B                          198.51.100.80/32 via A, B, C (multipath)
 lb:   status.loadBalancer 198.51.100.81, Local,     198.51.100.81/32 via B
       one backend on node B
```

- **Cluster policy:** every node announces the address while the Service has a backend
  anywhere, and routers with multipath spread clients over the nodes, which forward to a
  backend. **Local policy:** only the nodes with a backend of their own announce it, so no
  traffic reaches a node that would drop it, and the backend sees the client's address.
- **Withdrawn when it stops being served:** the Service or the address goes, the last
  backend goes, or a local backend moves to another node. Announcements are recomputed after
  200 ms without Service or endpoint slice changes, and at every resync.
- **What plexus serves, also with kube-proxy:** not load-balancer IPs with `ipMode: Proxy`,
  nor those of Services with `loadBalancerSourceRanges`. With `services.enabled` the first
  announcement waits until the balancer has written its maps. plexus does not assign
  load-balancer IPs: it announces those a load-balancer IP allocator, or an operator, wrote
  into `status.loadBalancer`.
- **Kept while the agent restarts:** with Service addresses to announce, the sessions connect
  only once the node knows them, so its End-of-RIB does not make a graceful-restart helper
  drop them. If the Services are not listed within 30 s, the agent announces its pod CIDR
  alone, warns, and adds the addresses when they come.
- **Off by default:** anyone allowed to create a Service may set its external IPs, so only
  addresses inside the blocks the operator names are announced, and blocks overlapping the
  cluster CIDR are refused.

### Peers per node

A peer with a `nodeSelector` peers only with the nodes that carry all of its labels with
those values, for example each rack's nodes with that rack's routers; one without a selector
peers with every node. The agent follows its Node's labels through the node watch it already
runs: a session starts when the node gains the labels, and ends when it loses them. A
session ended that way sends NOTIFICATION 6/3 (cease, peer de-configured), so the router
withdraws the node's routes at once, unlike an agent restart, which keeps them. Its row
leaves `plexus bgp` and its `plexus_bgp_session_up` series goes. Until the agent has seen its
Node in the watch, about a second after it starts, it has no peers.

Limits: no TCP MD5 or TCP-AO; IPv4 only; routes from peers are not learned, so nodes on
different networks still need Geneve or WireGuard between them; every chosen peer learns all
of the node's prefixes (no route policy, communities or MED); selectors match labels
exactly (no `In` or `NotIn`).

## Addresses

Each node's agent hands out addresses from that node's pod CIDR, as /32s. The network
address, the broadcast address and the first address are never used; a /24 holds 253 pods.
Freed addresses are not reused straight away. The pool is saved to
`/var/lib/plexus/ipam.json` after every change. It is written to a temporary file first and
renamed, so a crash leaves the old or the new file. If saving fails, the change is undone.

If the file is unreadable, or holds addresses for a CIDR the node no longer has, the agent
refuses to start. Starting empty could hand out addresses that running pods still use.

The agent reads its node's pod CIDR once, when it starts, and builds the address pool, its
route to its own CIDR, the overlay device's address and the BGP announcement from it.
Kubernetes never changes a node's pod CIDR once set: it changes only when the Node object is
deleted and the node registers again with a new one. Drain the node first, so the running
agent frees its pods' addresses, then restart the agent: one that finds leases from the old
CIDR refuses to start, as above.

## Dual stack

With an IPv6 CIDR in `clusterCIDR`, every pod also gets an IPv6 address from its node's IPv6
pod CIDR (the second CIDR in the node's `spec.podCIDRs`), and everything above is repeated
for IPv6:

```text
 pod netns                       node (host netns)
 eth0 fd00:10:244:1::5/128       plx3fa9c2e81d04 (no address)
 default via fe80::1        ───► fd00:10:244:1::5/128 dev plx… proto 113
 neigh fe80::1 = MAC of plx…     neigh fd00:10:244:1::5 = MAC of eth0
                                 fd00:10:244:2::/64 via fc00::4 proto 112 ──► other node
                                 unreachable fd00:10:244:1::/64 proto 112
                                 nftables table ip6 plexus: masquerade fd00:10:244::/56 → outside
```

- **One lease, two addresses.** The agent hands out both from one request and saves them in
  one lease, so a pod never holds one family without the other; if the IPv6 range is full
  the IPv4 address is given back. Of the IPv6 range, the network address and the first host
  are never handed out, nor the subnet anycast addresses of any /64 in it: interface
  identifier 0 and RFC 2526's reserved ones, `fdff:ffff:ffff:ff80` to `fdff:ffff:ffff:ffff`
  and `ffff:ffff:ffff:ff80` and up. A pod started before its node had an IPv6 pod CIDR
  keeps its IPv4 address alone until it is recreated.
- **The same wiring.** The pod holds its IPv6 address as a /128 without duplicate address
  detection, and its default gateway is the link-local `fe80::1`, answered by a permanent
  neighbour entry like `169.254.1.1`. The host also keeps a permanent neighbour entry for the
  pod's address, so neither side waits for neighbour discovery.
- **Routes between nodes.** Natively, each other node's IPv6 pod CIDR goes via its IPv6
  `InternalIP`; a node without one gets no IPv6 route. The Geneve and WireGuard devices carry
  IPv6 too, still between the nodes' IPv4 addresses: the IPv6 route into the overlay has
  the node's IPv4 address as tunnel destination, and WireGuard allows each peer its IPv6 pod
  CIDR as well, so its per-peer source check covers IPv6. Both devices hold the first host of
  the node's IPv6 pod CIDR as the source of the node's own IPv6 packets. Linux turns IPv6 off
  on a device below 1280 bytes, so an agent whose Geneve or WireGuard device would get less
  (the node interface's MTU less the encapsulation) stops with both MTUs in its message, and
  the node stays `NotReady`.
- **Masquerade.** The `ip6 plexus` table masquerades IPv6 pod traffic leaving the IPv6
  cluster CIDR, as `ip plexus` does for IPv4.
- **Network policy and flows** cover IPv6 as IPv4 ([network policy](#network-policy), [the
  flow observer](#the-flow-observer)).
- **IPv4 only, for now:** plexus' Service balancing and BGP. An agent with an IPv6 cluster
  CIDR refuses to start with `services.enabled`, since a Service would hold for IPv4 and not
  for IPv6; kube-proxy balances Services of both families. BGP announces the IPv4 prefixes.

IPv6 forwarding must be on (`net.ipv6.conf.all.forwarding=1`), as dual-stack Kubernetes
requires; the agent warns when it is off and leaves it to the node's configuration, because
turning it on also changes how the node treats router advertisements.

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
                 IDENTITIES6, CIDRS6, CONNTRACK6, ENDPOINTS6: the same for IPv6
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
- **Two families, one set of rules.** IPv6 addresses and prefixes have maps of their own,
  next to the IPv4 ones, whose layout they leave unchanged; `POLICY` is shared, since
  identities do not depend on the family: a pod's two addresses map to one identity, and an
  `ipBlock` is a prefix in the trie of its family only. The IPv6 maps sit in the same pinned
  directory, so an agent from before them finds its maps as it left them.
- **One decision per connection.** The program on the pod's interface drops packets whose
  transport header does not fit within the IP packet (the IPv4 total length or the IPv6
  payload length, not the frame, which can carry padding), IPv6 packets whose transport
  header it does not find within six extension headers, and packets the pod sends from
  another address than its own of that family. It passes packets that match `CONNTRACK`
  (replies and later packets of an allowed connection, and ICMP or ICMPv6 errors about one,
  addressed to the source of the packet they quote, whose header is of their own version)
  and traffic to and from the node, and otherwise looks up the peer's identities in
  `POLICY`: its pod or Service identity, its prefix and "any". `POLICY` is a
  longest-prefix-match trie whose keys end with the protocol and the port in network order,
  so one entry covers every protocol, every port of one, or an aligned block of a range. An
  allowed packet is recorded in `CONNTRACK` or `CONNTRACK6`, LRU tables of 65,536
  connections each per node. IPv6 neighbour discovery with a hop limit of 255, which proves
  it was sent on the link, and multicast listener messages with a hop limit of 1 to a
  link-local address or group pass untouched, as ARP does: the node never forwards them, and
  the neighbour entries between a pod and its node are permanent. Router advertisements and
  redirects from a pod are dropped: a pod is never a router.
- **Services before NAT.** Egress is decided where the pod sends, before kube-proxy rewrites
  a cluster IP, so each Service's cluster IP has an identity, one per family, allowed for a
  port when the rules allow every ready backend of that family. Ingress is decided after
  kube-proxy, on the real client and port. With plexus balancing Services, the pod's
  packets already carry the backend's address, so egress is judged on the backend the
  connection was sent to.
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
  parse Ethernet, IPv4 or IPv6 with its extension headers, and the TCP, UDP, SCTP, ICMP or
  ICMPv6 header once, decide, then look the flow up in an LRU hash table (16,384 flows) and
  write a 64-byte event with the verdict to a 256 KiB ring buffer for a new flow, a flow
  silent for 30 seconds, or a TCP SYN, FIN or RST the flow has not reported. Observing never
  changes a packet. Frames that still carry a VLAN tag, TCP headers shorter than 20 bytes,
  transport headers cut short by the end of the IP packet, and IPv6 neighbour discovery and
  multicast listener messages within the link, with their hop limits, are not observed.
  Events dropped on a full ring buffer are counted per CPU and read every second. Load-time
  switches turn observation and enforcement on or off, and the verifier removes the code
  that is off.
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

## Services

With `services.enabled`, plexus balances Services in place of kube-proxy, in two places that
read one table of frontends (`crates/plexus-agent/bpf/services.bpf.c`):

```text
 pod or node process                                       outside the node
 connect() / sendto() 10.96.0.10:53                        client ──► node-ip:30080
      │                                                                 │
      ▼  cgroup programs on the node's root cgroup                     ▼  from_network (TCX ingress, eth0)
 SERVICES  (cluster IP, port, protocol, local) → backend set          SERVICES (node-ip, 30080, tcp, external)
 BACKENDS  (set, slot) → address, port, on this node                  NAT_FWD / NAT_REV: the flow and its replies
      │                                                                 │  backend on another node: mark → masquerade
      ▼                                                                 ▼
 socket now connected to 10.244.2.7:53                      replies: to_network (TCX egress) rewrites the source back
```

- **At the socket, for clients on the node.** `connect4`, `sendmsg4`, `recvmsg4` and
  `getpeername4` programs on the root of the node's cgroup hierarchy rewrite a TCP or UDP
  socket's destination from a frontend (a cluster IP, a NodePort on one of the node's
  addresses, an external or load-balancer IP) to a backend chosen at random, before the
  kernel routes anything. Replies and `getpeername` show the frontend. Every packet then
  carries the backend's address, so nothing is rewritten per packet, a pod reaching itself
  through its own Service is plain local delivery, and the node's own processes are covered
  too. A Service port without backends fails `connect` and `sendto` with "connection
  refused", as kube-proxy's reject does.
- **On the node's interfaces, for traffic from outside.** `from_network` rewrites the
  destination of TCP and UDP packets for a NodePort, external IP or load-balancer IP to a
  backend and records the flow; only a SYN starts a TCP flow. `to_network` rewrites the
  source of the replies back. A backend on the node sees the client's address. Traffic for a
  backend on another node is marked, and the `plexus` nftables table masquerades it to source
  ports 32768-65535, above the NodePort range, so the replies come back through this node.
- **Backends** are those kube-proxy would use: ready endpoints, or serving terminating ones
  when none is ready; only the node's own for `internalTrafficPolicy: Local` (cluster IPs)
  and `externalTrafficPolicy: Local` (traffic from outside). Clients on the node reach
  NodePorts and external addresses through every backend.
- **No gaps.** Frontends with the same backends share a backend set. A changed frontend is
  pointed at a new set in one map update after the set is written, then the old set is
  removed, so a connection never sees a frontend without backends or with a mix.
- **Flows end with their backend.** Flows from outside live in least-recently-used tables
  with no connection state. UDP flows to backends that left every set are cleared, as
  kube-proxy clears their connection tracking. TCP flows are cleared once no endpoint slice
  lists their backend, so a client that reuses its source port after a pod is deleted reaches
  a current backend, while a terminating pod finishes its connections. The agent checks
  after it starts and whenever a backend stops being chosen or listed.
- **Ports of masqueraded replies.** Replies to masqueraded traffic and to the node's own
  sockets arrive on the node's addresses at ports 32768 and above, so a frontend from outside
  on one of the node's addresses at such a port is not served (it would take those replies);
  clients on the node still reach it. The agent logs these and counts them in
  `plexus_service_frontends_refused`.
- **Pinned and independent.** The maps live under `/sys/fs/bpf/plexus/NODE/services/v1` and
  the links under `.../services/links`, apart from policy and the observer. Services keep
  working while the agent restarts or is missing; a new agent swaps in its programs
  atomically. A node is `NotReady` until its Service maps are written and while one of its
  interfaces lacks the interface programs (retried at every sync), and an agent that cannot
  load the balancer exits. Without kube-proxy the agents reach the API server through
  `apiServer.host`, since nothing balances the `kubernetes` Service before them.

Limits: SCTP Services are not balanced (the kernel has no connect hook for SCTP sockets);
session affinity, topology hints and health-check node ports are not implemented;
load-balancer addresses of Services with `loadBalancerSourceRanges` are not served; NodePorts
answer on the node's interface addresses, not on loopback; fragmented datagrams and ICMP
errors for traffic from outside are not translated; a connected UDP socket keeps its backend
until it reconnects; software inside a pod that captures connections with iptables (a sidecar
proxy) sees the backend's address, not the cluster IP. NodePorts at 32768 or above, and
external or load-balancer IPs on a node's own address at those ports, are not served from
outside (see above).

## Security

- The agent runs as root, because it writes the node's CNI directories. It drops every
  capability except `NET_ADMIN` (routes, nftables, attaching programs) and `BPF` (loading
  them), has a read-only root filesystem, no privilege escalation and the default seccomp
  profile. From the API it reads Nodes, with policy on pods, namespaces and network
  policies, and with policy or Services on Services and endpoint slices. It writes nothing,
  except with WireGuard its node's public key annotation, through `nodes/status`. That
  subresource takes metadata and status but not the node's spec, so the agent cannot change
  taints or pod CIDRs. With Services on it also mounts the node's cgroup hierarchy
  read-only, to attach the socket programs to its root.
- **Each agent writes only its own node's key.** RBAC cannot limit `patch` on
  `nodes/status` to the agent's own node, so on its own it would let a compromised agent, or
  anyone with its token, rewrite any node's key annotation and its `InternalIP` in
  `status.addresses`. The other nodes would then encrypt that node's pod traffic to a key and
  an address the attacker controls: redirection and interception, not only denial of
  service. The chart therefore installs a ValidatingAdmissionPolicy, `plexus-agent-nodes`
  (`admissionPolicy.enabled`, on by default), that the API server checks for every write to
  a Node by the agent's service account. The token the kubelet gets for the agent's pod
  names the pod's node (`authentication.kubernetes.io/node-name` in the request's user
  info), and the policy lets such a request only update that Node, and on it only set the
  annotation `plexus.andreibadescu.com/wireguard-public-key` to a base64 key. It refuses a
  change to `status.addresses` or to anything else (status, spec, labels, other annotations,
  finalizers, owner references), any other Node, creating or deleting Nodes, and tokens that
  name no node. Other users' requests are not evaluated. The agent cannot mint a token for
  another node: it may not create service account tokens. Needs Kubernetes 1.30 or newer,
  where node names in pod-bound tokens are on by default (GA in 1.32). Not protected: the
  node itself. Whoever controls a node holds its private key and sees its pods' traffic
  anyway, may change its own key annotation, which only affects traffic to that node, and
  has the kubelet's credentials, which the NodeRestriction admission plugin keeps to that
  node.
- The programs read packet headers up to the ports and TCP flags, IPv6 extension headers on
  the way, and the headers of the packet an ICMP or ICMPv6 error reports, only within the IP
  packet, never payloads. The pinned
  policy maps and links are in a root-only directory of the BPF file system; the flow maps
  are not pinned, so no other process can open them. Flows are visible to whoever may exec
  into the agent pods. The Service programs change only the destination of sockets and
  packets for a frontend and the source of their replies.
- With network policy on (`policy.enabled`, the default), the programs drop a pod's packets
  whose source is not its own address of that family, and IPv6 from a pod that holds no
  IPv6 address, so no pod can take another's identity. With policy off plexus checks no
  sources: only the node's own reverse-path filter, where it is strict, stops a pod sending
  IPv4 from another pod's address, and nothing stops it for IPv6.
- The Geneve overlay is not encrypted. Each node accepts Geneve only from the other nodes'
  `InternalIP`s; a machine that can forge one of those addresses on the network between the
  nodes can still inject packets, as with any unauthenticated overlay. With WireGuard, pod
  traffic between nodes is encrypted and authenticated. Each node's private key stays in
  `/var/lib/plexus/wireguard.key` on that node, mode 0600; an agent that finds the file with a
  wider mode restricts it and warns that the key may have been read.
- BGP sessions are plain TCP, without TCP MD5 or TCP-AO. Routers should accept sessions only
  from the node addresses, and from each node only one prefix inside the cluster CIDR of the
  node's pod CIDR size, and /32s inside `bgp.serviceIPs`. The agent installs nothing it
  learns, so a peer, or someone posing as one, cannot change how a node routes.
- Service addresses reach the routers only inside `bgp.serviceIPs`: anyone who may create a
  Service may set its external IPs, and announcing any of them would let that person draw
  traffic for addresses that are not theirs across the network. Peers chosen per node
  depend on who may label nodes; a kubelet cannot set labels under
  `node-restriction.kubernetes.io/` (the NodeRestriction admission plugin), so selectors on
  those cannot be met by a compromised node.
- The socket is mode 0600 in a 0700 directory. The plugin, run by the container runtime as
  root, is the only client.
- Images are built from static musl binaries on Alpine, scanned with Trivy, signed with
  cosign and published with SBOMs.

## Compared with Cilium

| | plexus today | Cilium |
| --- | --- | --- |
| Pod wiring | routed veth, static gateway neighbour | routed veth, eBPF |
| Between nodes | native routing or Geneve (kernel tunnel routes) | native routing or VXLAN/Geneve (eBPF) |
| Encryption | WireGuard between nodes, keys in node annotations | WireGuard or IPsec, keys in its own node objects |
| BGP | announces pod CIDRs and Service external and load-balancer IPs, peers chosen by node labels, learns nothing | BGP control plane: pod CIDRs and Service addresses, peers selected per node, route policy |
| Services | eBPF at the socket for cluster IPs, on node interfaces for NodePorts; or kube-proxy | eBPF kube-proxy replacement, socket or per-packet, with session affinity, Maglev and DSR |
| NetworkPolicy | eBPF, node-local label identities, Service backends resolved before NAT | eBPF, cluster-wide identities, its own Service load balancing |
| Visibility | Prometheus metrics, eBPF flow events with verdicts (`plexus observe`) | Hubble flows and metrics |
| IPAM | per-node CIDR from Kubernetes | several modes |
| IP families | IPv4, or dual stack with IPv4-only Services and BGP | IPv4, IPv6 and dual stack throughout |
