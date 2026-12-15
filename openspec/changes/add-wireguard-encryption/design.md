# Design: WireGuard encryption between nodes

## A third routing mode

WireGuard is itself an overlay: it puts each IP packet, encrypted, in UDP between node
addresses. So it is a routing mode beside `native` and `geneve` rather than a switch on top
of them; Geneve inside WireGuard would add 36 bytes and nothing else, and native routing
cannot be encrypted. The shape follows the Geneve overlay:

- One device, `plexus-wg`, carrying IPv4 with no Ethernet header and no neighbour state.
- One route per other node: `10.244.2.0/24 dev plexus-wg scope link src 10.244.1.1`. The
  device picks the peer from the destination address (WireGuard's allowed addresses), so
  the route needs no tunnel destination.
- The device holds the node-side address, the first host of the pod CIDR, for the node's own
  traffic and masqueraded NodePort traffic, as with Geneve.

Overhead: outer IPv4 (20) + UDP (8) + WireGuard (16 header, 16 authentication tag) = 60
bytes. Pods get the underlay MTU minus 60 unless `mtu` is set; nodes reach each other over
IPv4, so the 80 bytes an IPv6 underlay needs do not apply.

Port 51871 by default: not WireGuard's customary 51820, so an operator's own tunnel on the
node does not collide with the CNI's. A taken port makes the agent exit at start.

## Keys

Each peer needs the other's public key. plexus writes nothing else to the API, so the
smallest place for it is the Node itself: the annotation
`plexus.andreibadescu.com/wireguard-public-key` (a domain the project's owner controls),
deleted with the node.

- **Private key**: 32 bytes from `/dev/urandom`, clamped as X25519 requires, kept as base64
  in `wireguard.key` in the state directory (`/var/lib/plexus`, a host path), mode 0600,
  written atomically. It never reaches the API, logs or metrics. A file that does not
  decode to 32 bytes is replaced by a new key with a warning: peers learn the new public key
  from the annotation, and the alternative, refusing to start, would leave a node without
  pod networking over a file that holds nothing else.
- **Public key**: the kernel derives it when the private key is set; the agent reads it back
  from the device. No X25519 code in plexus.
- **Publishing**: a merge patch of the annotation through `nodes/status`. The status
  subresource accepts metadata changes but not the spec, so the agent cannot change taints,
  `unschedulable` or pod CIDRs. It can change other nodes' labels, annotations and status,
  which a compromised agent could use to point peers at a key it holds; the agent is
  privileged on its node anyway, and this is stated in the security notes. The agent
  publishes at start (failure: exit, the node stays `NotReady`) and repairs the annotation at
  every sync if it differs.

The key survives agent restarts and node reboots, so peers keep their configuration and
sessions. Rotation is manual: delete the file and the device, and the restarted agent
publishes the new key.

## Peers

At every sync (node changes, every resync) the agent builds the wanted peers from the node
list: each other node with a pod CIDR, an `InternalIP` and a valid key becomes a peer with
endpoint `InternalIP:port` and its pod CIDR as allowed addresses. It reads the device's
peers from the kernel and changes only what differs:

- a missing peer is added; one whose endpoint or allowed addresses differ is updated with
  its allowed addresses replaced; a peer no node wants is removed;
- unchanged peers are not touched, so their sessions stay up. Replacing the whole peer list
  at once would reset every session at every resync.

A node publishing this node's own key or a key another node already uses is skipped with a
warning; WireGuard has one peer per key, and two nodes sharing a key (a cloned disk) would
otherwise take turns.

WireGuard checks every decrypted packet's source against the sending peer's allowed
addresses, so a node can only send from its own pod CIDR; with Geneve, any address a node
chose was accepted. Packets from anyone without a peer key are dropped by WireGuard, so no
input filter is needed.

## Fail closed

Routes to every other node with a pod CIDR and an address go into `plexus-wg`, with or
without a key. A packet for a node without a peer is dropped by WireGuard (the sender gets
"no route to host"). The alternatives, no route or a native route until the key appears,
would send that node's traffic in clear through the default route or the underlay. A new
node therefore reaches others once they have read its key from the API, usually within a
second.

## What is encrypted

Pod traffic between nodes, and the node's own traffic to pods on other nodes (it leaves
from the device's address). Not encrypted: traffic between node addresses (host-network
pods, kubelet, API server) and pod traffic to a node's address, which leaves masqueraded
natively. The docs say so.

## Where the device is left out

As with `plexus-geneve`: the Service programs skip it (no Ethernet header, no NodePort
address), pod interface matching never sees it (`plx…`), and policy counts its address as
the node's.

## Switching and repair

At start the agent removes the devices of other modes (`plexus-geneve` unless `geneve`,
`plexus-wg` unless `wireguard`), which removes their routes with them. Routes are compared
with their output device, so a switch replaces each route, and back. At every sync the
device is checked and created again if missing or made for another port; its private key is
set when it differs. The annotation stays on the node after a switch away from `wireguard`;
it is harmless, as nodes using WireGuard then reach that node only once it uses WireGuard
again, which is the same maintenance window a switch already needs.

## The overlay follows the node

The overlay was set up from the node's `InternalIP` (Geneve's outer source) and the MTU of
the interface holding it, read once at start. At every node sync the agent compares the
node's `InternalIP` with the one it started with, and at every resync it reads the
interface MTU again; when either differs it exits with both values, and the restarted agent
sets the overlay up from the new ones. Traffic keeps flowing on the kernel's state while it
restarts. Pods keep their MTU until they are recreated, as after a switch.

## The Geneve filter

- **IPv6**: a Geneve device in collect-metadata mode listens on IPv6 too. Nodes talk over
  IPv4, so a separate `ip6 plexus` table drops UDP to the Geneve port arriving over IPv6.
  The tables are replaced and removed together.
- **Decapsulated packets**: the input filter also matches packets that arrive decapsulated
  on `plexus-geneve`. That is deliberate: such a packet to the Geneve port would reach the
  same Geneve socket and be decapsulated again, letting a pod on another node smuggle a
  packet with any source address inside. Its source is a pod address, never a node's, so the
  filter drops it. The rule says so in a comment.

## Recovery

The private key is the only new state; losing it costs a new key and a short interruption
until peers read the new annotation. The device, its peers and the routes stay in the
kernel while the agent restarts or is missing, so traffic between nodes keeps flowing.
