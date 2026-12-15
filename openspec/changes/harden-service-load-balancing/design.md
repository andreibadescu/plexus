# Design: harden Service load balancing

## Flows to removed backends

`from_network` keeps a flow from outside in `NAT_FWD` (the client's tuple to the frontend,
and its backend) and `NAT_REV` (the backend's reply tuple, and the frontend). Both are least
recently used hashes of 65,536 entries, so an entry lives until the table needs its room,
long after its connection ended. A packet with a known tuple goes to the recorded backend,
SYN or not. When that backend's pod is gone, a client that picks the same source port again
(NATs and busy clients do) is sent to an address nothing answers.

kube-proxy clears connection tracking only for UDP when an endpoint goes away and leaves TCP
to the kernel, which ends a TCP entry when the connection closes. plexus has no connection
state, so it cannot tell a closed TCP flow from an open one. Clearing every TCP flow to a
backend that is no longer chosen would cut connections that kube-proxy keeps: a pod that
terminates leaves the backend set as soon as another is ready, while it still serves its
open connections.

So the agent clears by what the endpoint slices list:

| Entry | Cleared when its backend |
| --- | --- |
| UDP flow, unconnected UDP socket's choice | is in no backend set (as before) |
| TCP flow | is in no backend set and no endpoint slice of a balanced Service lists it |

A pod that is deleted leaves its slices, so its flows go; a pod that terminates keeps its
connections until it is gone. The scan reads every entry of `NAT_FWD`, `NAT_REV` and
`SOCK_STICKY` from user space, so it runs only when needed: after the agent starts, and when
an address and port that was chosen or listed at the last sync is not any more. A pod that
is deleted while no agent runs therefore loses its flows when the next agent starts.

If the address of a deleted pod is given to a new pod that another Service lists on the same
port before the agent syncs, the old flows stay and lead to the new pod. kube-proxy has the
same exposure for UDP. Each node hands out addresses in turn from a cursor, so an address
comes back only after every other free address of its pool has been handed out.

## Ports of masqueraded replies

Traffic from outside for a backend on another node is masqueraded to source ports
32768-65535 (`masq::NODEPORT_SOURCE_PORTS`), and the node's own sockets pick ephemeral ports
from 32768-60999 by default. Replies to both arrive on the node's address at such a port.
`from_network` translates any packet whose destination is a frontend for traffic from
outside: a TCP reply has ACK set and passes, but a UDP reply, or a TCP packet of a flow
`NAT_FWD` still holds, is taken for Service traffic and sent to a backend.

NodePorts sit below 32768 by default, and the docs say the range must stay there. External
IPs and load-balancer IPs can be any address, including one of the node's own (an external
IP set to a node's address, or a load-balancer IP an announcer adds to the node's
interface). For those, the frontend for traffic from outside is not written when its port is
32768 or above; the same holds for a NodePort range moved above 32767. The frontend for
clients on the node stays: socket programs only see connections the node makes, never
replies.

Refusing beats the alternatives: moving the masquerade range below 32768 would collide with
NodePorts, and telling replies apart needs the connection state plexus does not keep. An
address that is not the node's own never receives replies, so its frontends are served on
every port. `services::compute` keeps its output; `services::refuse_masqueraded` removes
those frontends and returns them, so the agent logs them when the list changes and exports
their number.

## Interfaces without the Service programs

`sync_interfaces` attaches `from_network` and `to_network` to every interface with a global
IPv4 address and retries at each sync. A failure was only logged. Now the names of the
interfaces without the programs after the last sync are kept in `Shared`, and STATUS
answers `Unavailable` naming them, as it does until the Service maps are written. The node
becomes `NotReady`, so the scheduler stops placing pods on it and load balancers that follow
node readiness stop sending it traffic it would drop. The agent retries at every sync (every
30 seconds by default, sooner after a Service change), and STATUS answers ready once every
interface has the programs; an interface that goes away is no longer listed.

The cost: a node whose interface refuses the programs for good stays `NotReady`, and after
five minutes Kubernetes evicts pods that do not tolerate `node.kubernetes.io/not-ready`.
Logging only would hide a node that silently drops NodePort traffic; the agent already exits
when it cannot load the balancer at all. The log line names the interface and the error, and
the troubleshooting guide says what to do.

## Recovery

Nothing new is persisted. The flows a scan clears are rebuilt by the next packet of a new
connection; the refused frontends and the interface list are recomputed at every sync.
