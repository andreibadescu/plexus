# Design: Service load balancing in eBPF

## Two places, one table

| Traffic | Where it is translated | How |
| --- | --- | --- |
| a pod or the node to a cluster IP, a NodePort on the node's own address, an external or load-balancer IP | `connect4`, `sendmsg4`, `recvmsg4`, `getpeername4` on the node's root cgroup | the socket's destination address is rewritten before the kernel routes anything |
| from outside the node to a NodePort, an external IP or a load-balancer IP | `from_network` (TCX ingress) and `to_network` (TCX egress) on each node interface | destination rewritten on the way in, source rewritten back on the replies |

Both read one table of frontends. A frontend is an address, a port, a protocol and a scope:
`local` for clients on the node, `external` for traffic arriving from outside. A cluster IP
has only a `local` frontend. A NodePort has both on every address of the node; so do external
and load-balancer IPs. Their backend lists differ only under `externalTrafficPolicy: Local`,
which applies from outside; clients on the node get every backend, as with kube-proxy.

## Why at the socket for traffic inside the cluster

kube-proxy, and per-packet NAT in eBPF, rewrite every packet of a connection and keep a
connection table to rewrite the replies. Rewriting the address once, when a socket connects
or sends, needs neither: the packets carry the backend's address from the first one, the pod
interface programs judge and report the real backend, a pod reaching itself through its own
Service is plain local delivery, and the node's own processes are covered by the same
programs. Connected sockets keep their backend; unconnected UDP sockets keep one per socket
and Service (`SOCK_STICKY`), and `recvmsg4` shows replies as coming from the Service
(`SOCK_REVNAT`, keyed by socket cookie and backend).

The costs, stated in the docs:

- Software inside a pod that captures connections with iptables (a sidecar proxy) sees the
  backend's address, not the cluster IP.
- SCTP sockets have no connect hook, so SCTP Services are not balanced. Clusters that need
  them keep kube-proxy.
- A connected UDP socket keeps its backend until it reconnects, even if that backend goes
  away. TCP connections to a removed backend fail as they do with kube-proxy.

The programs attach to the root of the cgroup hierarchy the node's runtime uses, which the
agent sees through a read-only host mount. cgroup v2 is required; on kind every node is its
own cgroup namespace, so each node's programs see only that node's processes.

## Traffic from outside

`from_network` looks up `(destination, port, protocol, external)`. Anything else passes
untouched, after one hash lookup. For a frontend it looks the 5-tuple up in `NAT_FWD`; a new
UDP flow, or a TCP SYN without ACK, picks a backend at random and records the flow in
`NAT_FWD` and its reply tuple in `NAT_REV`. A TCP packet without a matching entry that is not
a SYN is left alone: it can be a reply to a connection the node made from a port that is also
a NodePort. The program rewrites the destination address and port with the kernel's checksum
helpers and lets the kernel route the packet.

- **A backend on this node** gets the client's address. Its replies leave through the node
  interface, where `to_network` finds them in `NAT_REV` and rewrites the source back to the
  frontend.
- **A backend on another node** is marked (`0x00400000`); the nftables `postrouting` chain
  masquerades marked TCP and UDP packets to source ports 32768-65535, above the default
  NodePort range, so a reply can never be taken for new NodePort traffic. The kernel's
  connection tracking undoes the masquerade on the replies, which then leave through the node
  interface and `to_network` rewrites their source as above.

Fragments pass untouched, so a fragmented datagram to a NodePort gets no answer, and ICMP
errors about this traffic are not translated. The NodePort range must stay below 32768.

## Maps

| Map | Key | Value | Written by |
| --- | --- | --- | --- |
| `SERVICES` (hash, 65,536) | address, port, protocol, scope | backend set, count | agent |
| `BACKENDS` (hash, 262,144, no preallocation) | backend set, slot | address, port, on this node | agent |
| `SOCK_REVNAT` (LRU, 65,536) | socket cookie, backend address and port | frontend address and port | `connect4`, `sendmsg4` |
| `SOCK_STICKY` (LRU, 65,536) | socket cookie, frontend | backend | `sendmsg4` |
| `NAT_FWD` (LRU, 65,536) | client's 5-tuple to the frontend | backend | `from_network` |
| `NAT_REV` (LRU, 65,536) | the backend's reply tuple | frontend | `from_network` |

**Backend sets are shared by content.** Frontends with the same backends (a NodePort on each
node address, a cluster IP and its NodePort without traffic policies) point to one set.
Numbers are never reused while an agent runs, and a new agent numbers above those in the maps.

**No gaps.** A changed frontend gets a new set: its backends are written first, then the
frontend is pointed at it in one map update, then the old set is removed. A reader sees the
old list or the new one, never a mix or an empty set. New frontends come after their sets,
removed sets after their frontends.

**Stale flows.** When backends go away, the agent deletes the `NAT_FWD`, `NAT_REV` and
`SOCK_STICKY` entries that point to them, so UDP flows move to a remaining backend, as
kube-proxy clears its UDP connection-tracking entries.

## Lifecycle

With `services.enabled`, the agent loads `services.bpf.c` against maps pinned under
`/sys/fs/bpf/plexus/NODE/services/v1` and pins the cgroup and interface links under
`.../services/links`, independent of policy and the flow observer. A new agent gives each
pinned link its programs atomically and writes the difference once its caches are synced, so
Services keep working while it restarts, as kube-proxy's rules stay while kube-proxy is away.
An agent with `services.enabled=false` removes the pins. If the maps are lost (a reboot), the
agent writes them again from the API before its node is `Ready`; established connections
from outside are then reset, as after losing kube-proxy's connection table.

The node's interfaces are those with a global IPv4 address, other than loopback and pod
interfaces; NodePorts are served on those addresses. They are listed again at every resync,
so a new address answers within one resync period.

**Readiness.** STATUS answers `Unavailable` until the Service maps are written from complete
caches, so the node stays `NotReady` and pods do not start before their Services work. An
agent that cannot load or pin the programs exits, as with policy.

**The API server.** Without kube-proxy the agent cannot reach the API through the
`kubernetes` Service before it has written it. `apiServer.host` and `apiServer.port` set
`KUBERNETES_SERVICE_HOST` and `KUBERNETES_SERVICE_PORT` in the agent's container, which the
Kubernetes client reads in place of the cluster IP.

## Policy

With plexus balancing Services, connections reach the pod interface programs with the
backend's address, so egress rules judge the backend actually chosen. The Service identities
that judge a cluster IP by all its backends stay for clusters that keep kube-proxy.

## Recovery

Nothing the agent needs is kept only in memory: the maps are the state, read back at start.
Losing them loses only established connections from outside the node; losing the agent loses
nothing until a Service changes.
