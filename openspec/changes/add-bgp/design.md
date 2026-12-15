# Design: announcing pod CIDRs with BGP

## A speaker of its own

A node only has to tell its routers one thing: "this pod CIDR is reached through me". That
takes four BGP message types (OPEN, KEEPALIVE, UPDATE, NOTIFICATION) and a small session
state machine. Calico runs BIRD beside its agent for this, and Cilium embeds GoBGP. A
routing daemon as a sidecar would add an image, a process to supervise, generated
configuration, a listening port on every node and a routing table plexus does not want.
The Rust BGP code available is either a message library that still needs the session
around it, or a whole routing daemon. So plexus has its own speaker in one module,
`bgp.rs`, of a size meant to be read in one sitting, and adds no dependency: the session is
a tokio TCP stream.

## Announce only

- **Active only.** The agent connects to each peer, from the node's network namespace, and
  listens on no port. It needs no capability to bind port 179, and no node opens a port.
  The router must accept the session: a passive neighbour or a dynamic-neighbour range
  covering the nodes (FRR `bgp listen range`, BIRD `dynamic`, most vendors' equivalents).
- **Nothing imported.** UPDATEs from the peer are checked for length and dropped, and they
  count as a sign of life for the hold timer. Nothing a peer sends reaches the kernel, so a
  peer, or someone posing as one, cannot change how the node routes. Learning routes would
  let nodes on different networks route natively through their routers. That is a later
  step, and it would need route policy.
- **One prefix.** Each agent announces its node's pod CIDR, the only prefix it can deliver:
  the node holds the /32 routes to its pods, and its own CIDR is unreachable otherwise.
  Other nodes' CIDRs are theirs to announce. The next hop is the local address of the TCP
  connection to the peer, which is the address the peer reaches the node at, normally its
  `InternalIP`. The router ID is the `InternalIP`. An agent with BGP on waits for it, as with
  the overlays.
- **Routes between nodes do not change.** BGP is not a routing mode. With `native`, nodes
  still route to each other directly, and the routers' routes serve everything else. With
  `geneve` or `wireguard`, pod traffic between nodes still goes through the overlay, and
  traffic from outside reaches the right node by its route.

## The session

```text
 Idle ──connect──► Connect ──TCP up, OPEN sent──► OpenSent ──OPEN checked, KEEPALIVE sent──►
 OpenConfirm ──KEEPALIVE──► Established: UPDATE (pod CIDR), End-of-RIB, then KEEPALIVEs
 any error ──NOTIFICATION (when there is one to send), close──► Idle, retried after 1 s … 30 s
```

- **OPEN.** Version 4, the AS (AS_TRANS, 23456, in the 2-octet field when the AS needs 4
  octets), hold time 90 s and the router ID. Capabilities: multiprotocol IPv4 unicast,
  4-octet AS numbers, and graceful restart. The peer's OPEN is checked: version 4 (otherwise
  NOTIFICATION 2/1), the configured AS (2/2), a router ID that is not zero and, for iBGP,
  not the node's own (2/3), and a hold time of 0 or at least 3 s (2/6). Optional parameters
  other than capabilities are refused (2/4). Unknown capabilities are ignored.
- **Timers.** The hold time is the smaller of the two, and keepalives go every third of it.
  A hold time of 0 means neither side sends keepalives or expects them. A connection gets
  10 s to open, and the peer's OPEN must arrive within 90 s. A session that hears nothing
  for the hold time sends NOTIFICATION 4 (hold timer expired) and closes.
- **UPDATE.** IPv4 unicast in the base NLRI field. Attributes: ORIGIN IGP, AS_PATH and
  NEXT_HOP. For eBGP the AS_PATH is one AS_SEQUENCE holding the node's AS, and for iBGP it is
  empty, with LOCAL_PREF 100. A peer without the 4-octet capability gets 2-octet AS numbers,
  with AS_TRANS and an AS4_PATH when the AS needs 4 octets. End-of-RIB (an empty UPDATE)
  follows.
- **Messages from the peer.** The 16-byte marker, a length from 19 to 4,096 and a known
  type are checked (NOTIFICATION 1/1, 1/2, 1/3). A second OPEN, or a KEEPALIVE before the
  OPEN, is a state machine error (5). A NOTIFICATION from the peer is recorded with its code
  named ("OPEN message error: bad peer AS"). The reader buffers bytes until a whole message
  has arrived, so a keepalive tick never cuts a message in half.
- **Retries.** A failed connection or session is retried after 1, 2, 4, 8, 16 and then 30
  seconds. The delay goes back to 1 s once a session has been established.

## Graceful restart

When an agent restarts (an upgrade, a settings change, a crash), its pods, routes and
datapath stay in the kernel. Without graceful restart, the router would withdraw the node's
pod CIDR the moment the TCP connection drops. Traffic from outside would stop until the new
agent announces again, although the node never stopped forwarding.

The OPEN therefore carries the graceful restart capability: restart time 120 s, with IPv4
unicast marked "forwarding state preserved". A peer acting as helper keeps the node's route
for up to 120 s after the connection drops, as stale. When the new agent's session comes up,
the agent announces again and sends End-of-RIB, and the helper drops whatever stale routes
were not announced again. The agent stops by closing the connection without a NOTIFICATION:
a Cease would tell the peer to drop the routes at once.

The cost: when a node is removed for good, or BGP is turned off, its route stays at the
routers for up to 120 s, and traffic for its pods goes to a node that no longer answers for
them. The pod CIDR is not handed to another node in that time (Kubernetes frees it with the
Node object).

FRR, as helper, keeps a dynamic neighbour (`bgp listen range`) that dropped for the whole
restart time, and refuses its new connection meanwhile ("not fully closed down yet"). The
route stays, but the session only comes back once the 120 s are over, plus up to one retry
delay. Neighbours configured one by one reconnect at once. The installation guide says so,
and the E2E router lists the nodes.

## Failures and visibility

BGP never touches readiness. A node whose sessions are down still serves its pods, and
traffic inside the cluster does not need BGP. Each session reports its state, when it
entered that state, the prefixes it announced while established, and the last error (a
refused connection, a NOTIFICATION sent or received, an expired hold timer). The agent logs
state changes, puts the sessions in its inventory for `plexus bgp`, and exports
`plexus_bgp_session_up{peer="ADDRESS:PORT"}`.

Nothing is saved: the sessions come from the settings and the Node object. A restarted
agent sets them up again, and the peers learn the same prefix.

## Settings

`bgp.enabled` turns BGP on. `bgp.asn` is the AS every node speaks as (1 to 4294967295,
except 23456), and `bgp.peers` lists `{address, asn, port}`, with port 179 by default. The
chart passes them as `PLEXUS_BGP_ASN` and `PLEXUS_BGP_PEERS` (`ASN@ADDRESS[:PORT]`,
comma-separated) only when BGP is enabled. The agent speaks BGP when `PLEXUS_BGP_PEERS` is
set, and refuses to start on a missing or invalid AS, a malformed peer or a peer listed
twice. Every node peers with every listed peer. Choosing peers per node (a rack's nodes with
its top-of-rack routers) is a later step.

## Security

- BGP sessions are plain TCP. plexus offers no TCP MD5 or TCP-AO. Routers should accept
  sessions only from the node addresses, and only the prefixes nodes may announce: inside
  the cluster CIDR, a /24 (or the configured node mask) at most, one per node.
- Announcements are not secret: they list a pod CIDR and a node address the routers need
  anyway.
- The agent installs nothing it learns, so BGP adds no way into the node's routing.

## Follow-ups from the WireGuard review

- **`nodes/status` is cluster-wide.** RBAC cannot limit `patch` on `nodes/status` to the
  agent's own node. A compromised agent can rewrite another node's key annotation and its
  `InternalIP` in `status.addresses`. Peers would then encrypt that node's traffic to a key
  and an address the compromised node controls, which allows interception, not only denial
  of service. Protection against a compromised node stays out of scope, and the
  architecture's security notes say so plainly, with three ideas for later: a
  ValidatingAdmissionPolicy that lets the agent's service account change only the key
  annotation of the node its token is bound to (`authentication.kubernetes.io/node-name` in
  the request's user info); a separate publisher with credentials scoped to one node; or a
  peer endpoint taken from a field the agent cannot write.
- **Key file mode.** `load_key` kept an existing key file with whatever mode it had. Now a
  file readable or writable by group or others is restricted to 0600 when loaded, and the
  agent warns that the key may have been read and says how to rotate it. A leftover
  `wireguard.tmp` is removed before a new key is written, so `O_CREAT`'s mode applies.

## Testing

Unit tests cover the messages byte by byte, the checks on the peer's OPEN, and whole
sessions against a peer on loopback: establishment, the UPDATE and End-of-RIB, keepalives,
a NOTIFICATION, a closed connection, an expired hold timer and the retry. The E2E test runs
FRR, a widely deployed routing suite, in a container on the kind network, accepting the
nodes as passive eBGP neighbours. That shows the speaker works with a real implementation,
including graceful restart, and lets the test reach pods from outside the cluster through
the routes FRR learned.
