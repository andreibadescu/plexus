# Add a Geneve overlay between nodes

## Why

plexus routes each node's pod CIDR via that node's address, so the network between the nodes
must carry pod addresses: the nodes share one L2 segment, or the routers know every pod
CIDR. Nodes in different subnets, clouds that drop packets with addresses they did not
assign, and networks an operator does not control cannot run plexus today.

## What changes

- **`routing.mode: geneve`.** Each agent creates one Geneve device, `plexus-geneve`, and
  routes every other node's pod CIDR into it with that node's `InternalIP` as the tunnel
  destination. Packets between nodes travel as UDP between node addresses (port 6081 by
  default, `routing.genevePort`); inside, pods keep their own addresses, so policies, flows
  and Services work as before. `native` stays the default.
- **No MACs, no neighbour tables.** The device carries IPv4 directly (no inner Ethernet) and
  the tunnel destination sits on each route, so one route per node is all the state.
- **A node-side address.** The overlay device holds the first host of the node's pod CIDR,
  which IPAM keeps for a node-side address and never hands out, so replies to the node's own
  traffic to remote pods and to masqueraded NodePort traffic come back through the overlay.
- **MTU.** Unless `mtu` is set, pods get the MTU of the node's interface minus the 36 bytes
  the overlay adds.
- **Only nodes may send into the overlay.** The agent's nftables table drops Geneve packets
  whose source is not a node's `InternalIP`.
- **Self-repair and switching.** A deleted device is created again at the next sync; an
  agent that cannot create it exits, so its node stays `NotReady`. Switching between modes
  replaces the routes and removes the device when back on `native`.
- **Visible.** `plexus routes` and the inventory show the routing mode.
- **Follow-ups from the last review**: the agent scans Service flows from outside every five
  minutes as well, since iterating a least-recently-used table can skip entries while it
  changes, and logs when no frontend is refused any more.
- **E2E**: a bridge filter in the test VM drops unencapsulated pod addresses between the
  nodes; native routing then fails and the overlay carries pods, Services, policies and the
  node's own traffic; spoofed Geneve from outside is dropped; the device comes back; native
  routing returns.

## Who benefits

Operators whose nodes are not on one L2 network or whose network drops pod addresses, and
readers who want to see an overlay built from kernel routes alone.

## Out of scope

VXLAN, a mixed mode that encapsulates only between subnets, encryption (WireGuard is the
next change), Geneve options, IPv6 and authenticating the sending node beyond its address.
