# Announce each node's pod CIDR to routers with BGP

## Why

Pod addresses are reachable only from inside the cluster. Native routing needs the nodes on
one L2 network that carries pod addresses, and machines outside the cluster reach pods
through NodePorts or load balancers, with addresses translated on the way. Data centre and
bare-metal networks route with BGP between their routers. A node that announces its pod CIDR
to its routers makes pod addresses part of that network: machines outside the cluster reach
pods directly, the pods see their real addresses, and masquerade can be turned off.

## What changes

- **`bgp.enabled`, `bgp.asn`, `bgp.peers`.** Each agent speaks BGP-4 to every configured
  peer (an IPv4 address, its AS number and optionally a port, default 179) as AS `bgp.asn`,
  with the node's `InternalIP` as router ID, and announces the node's pod CIDR with the
  address it connects from as next hop. Both eBGP (another AS) and iBGP (the same AS) work,
  with 4-octet AS numbers too.
- **Announce only.** The agent opens the connections and listens on no port. It installs
  nothing its peers send, so a peer cannot redirect the node's traffic. Routes between nodes
  stay as `routing.mode` sets them.
- **Kept while the agent restarts.** The agent offers BGP graceful restart (RFC 4724) with
  its forwarding state kept and a restart time of 120 s. A peer that supports it keeps the
  node's route while the agent restarts, since the kernel keeps forwarding. The restarted
  agent announces again and ends with End-of-RIB.
- **Isolated failures.** A peer that cannot be reached, refuses the session or stops
  answering is retried with a backoff from 1 s to 30 s. The agent reports its state and last
  error, and the node's readiness never depends on BGP.
- **Visible.** `plexus bgp` lists each node's sessions: peer, AS, state and how long, the
  prefixes it announces and the last error. It exits 1 unless every session is established.
  The inventory carries the sessions, and `plexus_bgp_session_up{peer}` is 1 for each
  established session.
- **Follow-ups from the WireGuard review.** The architecture's security notes say that
  `patch` on `nodes/status` is cluster-wide. A compromised agent could rewrite another node's
  key annotation and its `InternalIP` in `status.addresses`. Peers would then send that
  node's traffic to a key and an address the compromised node controls: redirection and
  interception, not only denial of service. The notes list ways to narrow this later. The
  agent now restricts an existing WireGuard key file with a wider mode to 0600 when it loads
  it, with a warning, and removes a leftover temporary file before it writes a new key.
- **E2E**: an FRR router on the nodes' network accepts the nodes as passive neighbours.
  Without BGP the router cannot reach pods. With BGP it learns the three pod CIDRs with the
  nodes as next hops and reaches pods by their addresses, and the pods see the router's
  address. It keeps reaching a node's pods while that node's agent restarts. A session refused
  for a wrong AS number is reported while the nodes stay Ready. `plexus bgp` and the metric
  show the sessions.

## Who benefits

Operators of clusters on BGP networks (bare metal, data centres, labs) who want pod
addresses routable outside the cluster. Readers who want to see a BGP speaker small enough
to read: the messages, the session and graceful restart in one file.

## Out of scope

Learning routes from peers, so native routing between nodes on different networks still
needs Geneve or WireGuard. Also out of scope: announcing Service addresses (load-balancer or
external IPs), choosing peers per node, TCP MD5 or TCP-AO authentication, BFD, IPv6,
accepting incoming sessions, and route policy (communities, MED, AS path prepending).
