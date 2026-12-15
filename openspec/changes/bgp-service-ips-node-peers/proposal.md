# Announce Service addresses over BGP, and choose peers per node

## Why

With BGP on, routers learn every node's pod CIDR, but the Service addresses meant for
clients outside the cluster, external IPs and load-balancer IPs, still need something else
to bring them to the nodes: a static route to one node, an L2 announcer or a cloud load
balancer. Every node already serves those addresses on its interfaces; only the network does
not know. And every node peers with every listed router, which suits one flat network but
not racks or sites where each node should speak to its own top-of-rack routers.

## What changes

- **`bgp.serviceIPs`**: the blocks (IPv4 CIDRs) of Service addresses the nodes announce. A
  Service's external IPs and load-balancer IPs inside a block are announced as /32 routes by
  every node that can deliver their traffic: with `externalTrafficPolicy: Cluster` every
  node while a port of the Service has a backend anywhere, with `Local` only the nodes with a
  backend of their own. Routers with multipath spread clients over those nodes. An address is
  withdrawn when that stops: the Service or the address is removed, the last backend goes, or
  a local backend moves to another node. The addresses are those plexus serves: not
  load-balancer IPs with `ipMode: Proxy`, nor those of Services with
  `loadBalancerSourceRanges`. It works with plexus balancing Services and with kube-proxy.
- **Off by default.** Anyone who may create a Service may set its external IPs, so no
  Service address is announced unless the operator names the blocks. Blocks that overlap
  the cluster CIDR are refused.
- **Peers per node**: `bgp.peers[].nodeSelector`, a map of labels and values. A node peers
  with a router when it carries every listed label with that value; a peer without a
  selector peers with every node, as before. The agent follows its node's labels: a session
  starts when the node gains the labels and ends when it loses them, with a NOTIFICATION
  Cease "peer de-configured", so the router withdraws the node's routes at once instead of
  keeping them for the graceful restart time. The agent reads them as
  `ASN@ADDRESS[:PORT][;KEY=VALUE...]`.
- **Announcements change within a session.** UPDATEs announce new prefixes and withdraw
  removed ones without resetting the session, split over several messages when they exceed
  4,096 bytes. A restarted agent waits for the Service list, at most 30 s, before its first
  UPDATE and End-of-RIB, so routers that keep its routes during a graceful restart keep the
  Service addresses too.
- **Visible.** `plexus bgp` shows the Service addresses each session announces, the first
  three prefixes and a count of the others in the table and all of them with `-o json`, and
  says when agents speak BGP but no node has a peer chosen. The
  `plexus_bgp_session_up{peer}` series of a peer no longer chosen is removed.
- **Folded in from the last review.** The admission policy matches `nodes` and every node
  subresource (`nodes/*`), so it still applies should the agent ever be granted another
  subresource.
- **E2E.** With the FRR router: peers chosen by a node label, one node losing the label
  (its session ends with Cease, its route goes at once, its metric series goes) and gaining
  it again; an external IP routed to all three nodes and reached from the router; a
  load-balancer IP with a local policy routed only to its backend's node, keeping the
  router's address; an address outside the blocks never announced; an address withdrawn when
  the Service stops listing it; the Service routes kept while an agent restarts.

## Who benefits

Operators on bare metal and in data centres who expose Services on external or
load-balancer IPs and want their routers to carry them to the nodes, spread over the nodes
that can serve them, and those whose nodes sit in racks or sites with routers of their own.

## Out of scope

Allocating load-balancer IPs from a pool (writing `status.loadBalancer`): plexus announces
the addresses something else assigned, a load-balancer IP allocator or an operator.
Announcing cluster IPs, route policy (communities, MED, per-Service or per-peer choices of
what to announce), aggregating addresses, set-based node selectors (`In`, `NotIn`), IPv6,
and learning routes from peers.
