# Encrypt pod traffic between nodes with WireGuard

## Why

Pod traffic between nodes crosses the network in clear, natively or in Geneve. Anyone on the
path between the nodes (a shared data centre network, a cloud provider's fabric, a link
between sites) can read it and, with Geneve, forge it from a node's address. Encrypting it
in the CNI protects every workload without changing them.

## What changes

- **`routing.mode: wireguard`.** Each agent creates one WireGuard device, `plexus-wg`,
  listening on UDP port 51871 (`routing.wireguardPort`), and routes every other node's pod
  CIDR into it. Each other node is a peer: its public key, its `InternalIP` and port as
  endpoint, its pod CIDR as allowed addresses. Like Geneve, this works across networks
  that do not carry pod addresses; unlike it, every packet is encrypted and authenticated,
  and a peer can only send from its own pod CIDR.
- **Keys.** Each agent generates its private key once, keeps it in the state directory
  (mode 0600, never in the API) and publishes the public key as the node annotation
  `plexus.andreibadescu.com/wireguard-public-key`. The kernel derives the public key, so
  plexus needs no cryptography code. With `wireguard`, the chart lets the agent patch
  `nodes/status`, which is how annotations are written without access to node specs.
- **Fail closed.** Routes to every other node go into the device whether or not the node has
  published a key; WireGuard drops packets for a node without a peer, so nothing falls back
  to clear text.
- **The node-side address and MTU** work as with Geneve: the device holds the first host of
  the pod CIDR, and pods get the node's interface MTU minus 60 bytes unless `mtu` is set.
- **Self-repair and switching.** A deleted device is created again with the same key; an
  agent that cannot create the device or publish its key at start exits, so its node stays
  `NotReady`. Switching modes replaces the routes and removes the devices of other modes.
- **Visible.** `plexus routes` and the inventory show `wireguard`; the metric
  `plexus_wireguard_peers` counts the peers with a key.
- **Follow-ups from the Geneve review.** The agent restarts when the node's `InternalIP`
  or its interface MTU changes, so the overlay is set up again from them (they were read
  once at start). Geneve over IPv6 is dropped as well (the device listens on both families;
  nodes talk over IPv4). The input filter's match on decapsulated packets is kept on
  purpose and commented: inner packets to the Geneve port would be decapsulated again.
- **E2E**: with the bridge filter dropping pod addresses, pods, Services, the node and
  NodePorts work through WireGuard; a capture on the bridge sees only WireGuard between the
  nodes and never a marker sent in the request; a node whose key is withdrawn gets no
  traffic, in clear or otherwise, until it publishes again; MTU, device repair, an agent
  without the permission, an MTU change, and native routing again.

## Who benefits

Operators who must not send pod traffic in clear between nodes (compliance, shared or
untrusted networks, links between sites), and readers who want to see node-to-node
encryption built from the kernel's WireGuard and a node annotation.

## Out of scope

Encrypting node-to-node traffic that is not pod traffic (host-network pods, the kubelet,
the API server), key rotation on a schedule, IPv6, WireGuard combined with Geneve, and
protecting against a compromised node, which holds its own key.
