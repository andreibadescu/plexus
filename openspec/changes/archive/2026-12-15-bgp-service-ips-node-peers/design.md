# Design: Service addresses over BGP, and peers per node

## Which addresses, from which nodes

The addresses a node announces are the ones it serves to traffic from outside, as the
Service balancer computes them (`services::compute`): a Service's external IPs, and its
load-balancer IPs unless they have `ipMode: Proxy` or the Service has
`loadBalancerSourceRanges`. A node announces such an address, as a /32, when at least one of
the address's frontends for traffic from outside has a backend on that node's terms:

- `externalTrafficPolicy: Cluster`: any backend kube-proxy would use (the ready endpoints,
  or the serving terminating ones when none is ready). Every node announces, routers with
  multipath spread clients over them, and a node forwards to a backend anywhere.
- `externalTrafficPolicy: Local`: a backend on the node. Only nodes that can serve without
  forwarding announce, so traffic never reaches a node that would drop it, and the client's
  address is kept.

Using the balancer's own computation means the routes never promise what the node does not
serve. The same computation describes what kube-proxy serves, so the announcements work
with `services.enabled=false` too; the agent then watches Services and endpoint slices only
for BGP. Two Services claiming one address follow the balancer's rule: the first by
namespace and name wins each frontend.

Announcements are recomputed on every Service and endpoint slice change, after the same
200 ms of quiet the balancer waits for, and on every resync. With `services.enabled`, the
first set is computed only once the balancer has written its maps from complete caches, so
no route arrives before the node can serve it.

## Safe by default

Anyone allowed to create a Service may set `spec.externalIPs` to any address, and any
controller that writes Service status may set a load-balancer IP. Announcing those to the
network would let them draw traffic for addresses that are not theirs (the externalIPs issue
of CVE-2020-8554, network-wide). So the agent announces only addresses inside
`bgp.serviceIPs`, which is empty by default, and refuses blocks that overlap the cluster
CIDR, whose addresses belong to pods. Routers should accept from the nodes only /32 routes
inside the same blocks.

## Changing announcements within a session

The speaker's prefixes become a `watch` channel holding the node's whole set: the pod CIDR
and the Service addresses. A session announces the set when it is established, ends with
End-of-RIB, and from then on sends the difference whenever the set changes: an UPDATE with
the withdrawn routes, and UPDATEs with the attributes and the new prefixes. Every message
stays within 4,096 bytes, so a long set is split over several messages; a /32 takes 5
bytes, so one UPDATE carries about 800. `plexus bgp` shows what each session announced.

## Restart

A restarted agent's End-of-RIB tells a graceful-restart helper to drop every stale route
the agent did not announce again. If the agent announced before it knew its Services, the
helper would drop their addresses until the next UPDATE. So with `bgp.serviceIPs` set, the
sessions connect only once the first set is known. If the Services are not listed within
30 s (the API server is slow, or the agent lacks the permission), the agent announces its pod
CIDR alone, warns, and adds the Service addresses when they come. Without `bgp.serviceIPs`
the set is the pod CIDR from the start.

## Peers per node

`bgp.peers[].nodeSelector` maps labels to values, with Kubernetes' `matchLabels` meaning:
a node peers with the router when it has every listed label with exactly that value. An
empty or missing selector selects every node. Set-based expressions are left out: equality
covers racks, zones and sites, and the chart rejects anything else before rendering.

The chart passes selectors in `PLEXUS_BGP_PEERS` as `ASN@ADDRESS[:PORT];KEY=VALUE;...`.
Label keys and values never contain `;`, `,`, `=` or `@`, so the format needs no quoting,
and existing values keep their meaning. The agent checks keys and values against the
Kubernetes rules and refuses a peer listed twice, even with different selectors.

The agent follows its Node object through the watch it already runs for routes. On every
change it chooses the peers whose selectors match, starts sessions with new ones and ends
sessions with peers no longer chosen. Each session has a stop signal. A session stopped
while established sends NOTIFICATION 6/3 (cease, peer de-configured) before it closes: the
node leaves that router on purpose, and the router should withdraw its routes at once. The
agent's own restarts still close without a NOTIFICATION, so helpers keep the routes. A
session stopped before it was established just closes. Its row leaves the inventory and its
`plexus_bgp_session_up` series is removed; rows are keyed by a number per session, so a peer
chosen again at once gets a new row that the old task cannot touch.

Until the agent has seen its Node in the watch, it has no peers; that takes a second after
it starts.

## Visibility

`plexus bgp` keeps one row per session. A session announcing many Service addresses would
make the table unreadable, so its ANNOUNCED column shows the first three prefixes and
"+N more"; `-o json` lists all of them. With agents speaking BGP but no session anywhere,
it says "No BGP peer is chosen for any node." rather than that no agent speaks BGP.

## Admission policy

The policy's `matchConstraints` list `nodes` and `nodes/*`. The agent's ClusterRole grants
only `nodes/status`, which `nodes/*` covers, but a later grant of another subresource
(`nodes/proxy`, say) would otherwise bypass the policy.

## Security

- Service addresses are announced only inside `bgp.serviceIPs`; routers should filter the
  same way, and accept from each node its pod CIDR and /32s inside those blocks only.
- A peer chosen by labels depends on who may label nodes: node labels are written by
  administrators and, for some labels, by the kubelet. The NodeRestriction admission plugin
  keeps a kubelet from setting labels under `node-restriction.kubernetes.io/`; selectors on
  such labels cannot be satisfied by a compromised node.
- Nothing peers send is installed, as before.

## Testing

Unit tests cover the settings, the choice of addresses from Services and endpoint slices,
UPDATE and withdrawal messages split at 4,096 bytes, sessions whose prefixes change, the
wait for the first set, a stopped session's Cease and the choice of peers by labels against
peers on loopback. The E2E test uses the FRR router with multipath, a node label for the
peer selector, the solo Service's external IP (one backend, cluster policy) and a
load-balancer Service with a local policy whose status the test sets, as a load-balancer IP
allocator would.
