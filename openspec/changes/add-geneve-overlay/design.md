# Design: a Geneve overlay between nodes

## Geneve, as IP over UDP, with the destination on the route

Two kernel tunnels fit: VXLAN and Geneve. Both put the packet in UDP between node addresses.
The usual VXLAN setup (one device, a forwarding database entry and a neighbour entry per
node, a MAC per node published somewhere) needs per-node L2 state and a way to share MACs;
plexus writes nothing to the API, so every node would have to derive the others' MACs.

Geneve needs none of that in this form:

- **Collect-metadata mode** (`external`): one device serves every peer; the tunnel
  destination is not a property of the device.
- **Inner protocol inherit** (Linux 5.18+): the device carries IPv4 itself, with no inner
  Ethernet header. It has no MAC and needs no neighbour resolution, like a WireGuard device.
- **Lightweight tunnel routes**: each route to another node's pod CIDR carries
  `encap ip id 1 src LOCAL dst PEER ttl 64`. The kernel hands that tunnel key to the device
  with each packet, forwarded or locally sent.

So the whole state is one device and one route per node, all of it in the kernel. The agent
already requires Linux 6.6.

```text
10.244.2.0/24 encap ip id 1 src 172.18.0.3 dst 172.18.0.4 ttl 64 dev plexus-geneve proto 112 src 10.244.1.1
```

Overhead: outer IPv4 (20) + UDP (8) + Geneve (8) = 36 bytes, 14 less than VXLAN with its inner
Ethernet. The VNI is fixed at 1; a device in collect-metadata mode accepts every VNI, and
plexus uses Geneve options for nothing.

## The node-side address

A node reaching a pod on another node through the overlay needs a source address the remote
node routes back into the overlay. With the node's `InternalIP` as source, the reply would
leave the remote node natively, which the network this mode is for drops. The device
therefore holds the first host of the node's pod CIDR (`10.244.1.1/32` for `10.244.1.0/24`),
which IPAM keeps for a node-side address and never hands out, and the overlay routes name it
as preferred source. Masquerade picks it too for NodePort traffic sent to a backend on
another node, since it is the outgoing device's address.

Remote pods see the node's own connections (probes from other nodes, API server to webhook
pods, masqueraded NodePort traffic) from that address instead of the node's `InternalIP`.
NetworkPolicy `ipBlock`s that allow node addresses must include the pod CIDR's first hosts;
the docs say so.

## MTU

Unless `mtu` is set, the pod MTU is the MTU of the interface holding the node's `InternalIP`
minus 36; the device gets the same MTU. An explicit `mtu` above that is used as given and
logged as a warning: oversized packets then depend on path MTU discovery. Pods that existed
before a switch keep their MTU until they are recreated; the node answers their oversized
packets with "fragmentation needed", which the policy programs pass as traffic from the node.

## Only nodes send into the overlay

A Geneve device accepts packets from anyone who can reach its port, and those packets enter
the node as if they came from a pod. The agent's nftables table gets an input chain that
drops UDP to the Geneve port from any source other than a node's `InternalIP`; it is applied
with the routes whenever the node list changes, and at every resync. Reverse-path filtering
on the device (`rp_filter`, on in most distributions) additionally drops inner sources that
the overlay would not route back, such as addresses outside the cluster.

This stops packets from outside the cluster, not a peer that forges another node's address
on the underlay or a compromised node. Encryption with WireGuard, the next change,
authenticates peers.

## Where the overlay device is left out

- The Service interface programs translate NodePorts on interfaces with a global address.
  `plexus-geneve` carries traffic between nodes only and has no Ethernet header, so it is left
  out, and its address is no NodePort address.
- Pod interfaces are those named `plx…`; the device name `plexus-geneve` does not match.
- Policy treats every address of the node as the node, the overlay address included.

## Switching and repair

At every sync (node changes and every resync) the agent checks the device, creates it if it is
missing or differs (port, mode), sets its MTU and address, then reconciles routes. Routes are
compared with their tunnel destination, so a switch from native replaces each native route
with an overlay route, and back. With `native`, the agent deletes `plexus-geneve` at start,
which removes its routes with it. Changing the port recreates the device; the routes are added
again in the same sync.

A switch drops packets between nodes for the moment between the old route's removal and the
new one's addition. Nodes switch as the DaemonSet rolls, and native and overlay nodes cannot
reach each other's pods in a network that drops pod addresses, so a switch is done in a
maintenance window; the docs say so.

An agent that cannot create the device at start (no `geneve` module, port taken by another
tunnel) exits, so its node stays `NotReady` instead of starting pods that cannot reach other
nodes. Later failures are logged and retried at the next sync, like route failures.

## Recovery

Nothing new is persisted. The device, its address and the routes stay in the kernel while
the agent restarts or is missing, so traffic between nodes keeps flowing; the next agent
recomputes them from the node list. The nftables filter is part of the `plexus` table, which
stays in place too.

## Follow-ups from the last review

- **Periodic flow scans.** The balancer scans `NAT_FWD`, `NAT_REV` and `SOCK_STICKY` after
  start and when a backend stops being chosen or listed. Iterating a least-recently-used hash
  while the datapath inserts can skip entries, so a stale flow could survive a scan. The
  balancer now also scans when the last scan is five minutes old; reading 200,000 entries
  takes well under a second.
- **Refusals that end.** The agent logs frontends it refuses when the list changes; it now
  also logs when the list becomes empty, so the last warning is not left standing.
