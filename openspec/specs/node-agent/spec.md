# node-agent Specification

## Purpose

What the plexus agent on each node guarantees: the node becomes Ready only when pods can be
wired, routes follow the cluster's nodes, allocations survive restarts, and pods wait while
the agent is down.

## Requirements

### Requirement: Node readiness

The agent SHALL install the plugin and the CNI configuration only once it can serve the
plugin, which makes the node `Ready`.

#### Scenario: Nodes become Ready after install

- **WHEN** plexus is installed on the cluster without a CNI
- **THEN** all three nodes become `Ready`

### Requirement: Routes between nodes

The agent SHALL route every other node's pod CIDR via that node's `InternalIP`, mark its own
CIDR unreachable, and remove routes with its protocol (112) that it does not want.

#### Scenario: Routes follow nodes

- **WHEN** the agents run on all nodes
- **THEN** each node routes the other nodes' pod CIDRs via their addresses and its own CIDR as unreachable

#### Scenario: Stale routes are removed

- **WHEN** a protocol 112 route that no node needs appears
- **THEN** the agent removes it within a minute

### Requirement: Durable allocations

The agent SHALL keep allocations across restarts and SHALL refuse to start on state it cannot
trust.

#### Scenario: Agent restart keeps pod addresses

- **WHEN** a node's agent restarts
- **THEN** existing pods keep their addresses and connectivity and new pods get other addresses

#### Scenario: A corrupt state file stops the agent

- **WHEN** the state file cannot be decoded
- **THEN** loading fails with an error naming the file instead of starting with an empty pool

### Requirement: Agent outages

While a node's agent is down, new pods on it SHALL wait rather than start without networking.

#### Scenario: Pods wait for the agent

- **WHEN** the agent is removed from a node and a pod is scheduled there
- **THEN** the pod does not run, and once the agent returns the pod starts

### Requirement: Inventory

The agent SHALL answer a read-only inventory request with its node, version, pod CIDR,
capacity, leases, routes, last route sync and settings.

#### Scenario: The inventory reports leases, routes and settings

- **WHEN** the agent holds one lease and has synced one route
- **THEN** its inventory lists the lease, the route with the sync result, the capacity and the
  masquerade setting

### Requirement: Nodes wait for their Services

With `services.enabled`, STATUS SHALL answer that the node is not ready until the agent has
written the Service maps from complete caches, and while any of the node's interfaces lacks
the Service programs after the last sync, naming those interfaces.

#### Scenario: STATUS waits for the Service maps

- **WHEN** the plugin asks for STATUS before the Service maps are written, and again after
- **THEN** the first answer is `Unavailable` naming Services and the second is ready

#### Scenario: STATUS names interfaces without the Service programs

- **WHEN** the plugin asks for STATUS while the last sync could not attach the Service
  programs to an interface, and again after a sync attached them
- **THEN** the first answer is `Unavailable` naming the interface and the second is ready

#### Scenario: An interface that refuses the Service programs keeps the node unavailable

- **WHEN** an interface with an address appears on plexus-worker while the agent cannot pin
  new links, and the agent can again
- **THEN** STATUS on plexus-worker fails naming the interface, the failure count is one, and
  STATUS succeeds once the agent can pin links again

### Requirement: Overlay routes

With `routing.mode: geneve`, the agent SHALL keep one Geneve device with the first host of
its pod CIDR as address, route every other node's pod CIDR into it with that node's
`InternalIP` as tunnel destination, create the device again when it is missing, exit when it
cannot create it at start, and remove it with `routing.mode: native`. The inventory SHALL
report the routing mode.

#### Scenario: Overlay routes are planned per node

- **WHEN** the agent plans routes for the overlay, with native routes and stale overlay
  routes present
- **THEN** it wants one overlay route per other node with that node's address as tunnel
  destination and the unreachable route for its own CIDR, and removes the native and stale
  ones

#### Scenario: Routes go through the overlay

- **WHEN** the agents run with the overlay
- **THEN** each node routes the other nodes' pod CIDRs into `plexus-geneve` with their
  addresses as tunnel destinations, the device holds the first host of the node's CIDR, and
  `plexus routes` shows the routing mode `geneve`

#### Scenario: The overlay device is created again

- **WHEN** `plexus-geneve` is deleted on a node
- **THEN** the agent creates it again within a resync and pods on other nodes reach that
  node's pods again

#### Scenario: Switching back to native routing removes the overlay

- **WHEN** the agents start again with `routing.mode: native` and the network carries pod
  addresses again
- **THEN** `plexus-geneve` is gone, the routes go via the nodes' addresses and pods on
  different nodes connect

### Requirement: WireGuard device and key

With `routing.mode: wireguard`, the agent SHALL keep one WireGuard device with a private
key it generates once and keeps in its state directory, publish the public key as the node
annotation `plexus.andreibadescu.com/wireguard-public-key`, create the device again with
the same key when it is missing, exit when it cannot create the device or publish the key
at start, and remove the device with any other mode.

#### Scenario: The private key is kept

- **WHEN** the agent loads its key with no key file, with a valid one and with a corrupt one
- **THEN** it writes a new key with mode 0600 the first time, returns the same key the second
  time, and replaces the corrupt one with a new key, saying so

#### Scenario: The WireGuard device is created again

- **WHEN** `plexus-wg` is deleted on a node
- **THEN** the agent creates it again with the same public key within a resync and pods on
  other nodes reach that node's pods again

#### Scenario: Without permission to publish its key the agent stops

- **WHEN** the agents switch to `wireguard` without permission to patch `nodes/status`
- **THEN** an agent started that way exits saying it cannot publish its WireGuard key, and
  with the permission the agents start

#### Scenario: Switching back to native routing removes WireGuard

- **WHEN** the agents start again with `routing.mode: native` and the network carries pod
  addresses again
- **THEN** `plexus-wg` is gone, the routes go via the nodes' addresses and pods on different
  nodes connect

### Requirement: WireGuard peers and routes

With `routing.mode: wireguard`, the agent SHALL configure every other node that published a
key as a peer with its `InternalIP` as endpoint and its pod CIDR as allowed addresses, and
route every other node's pod CIDR into the device whether or not it has a key.

#### Scenario: WireGuard peers are planned from the nodes' keys

- **WHEN** the agent plans peers with nodes that published keys, a node without a key, a
  node with this node's own key, two nodes with the same key, and peers in the kernel that
  are current, moved or gone
- **THEN** it adds the missing peers, updates the moved one's endpoint and allowed
  addresses, removes the gone ones and the one whose node lost its key, keeps the current
  ones untouched, and skips its own and the duplicated key

#### Scenario: Routes go through WireGuard

- **WHEN** the agents run with `routing.mode: wireguard`
- **THEN** each node routes the other nodes' pod CIDRs into `plexus-wg` with the first host
  of its own CIDR as source, the device holds that address and listens on 51871, each node
  carries its public key as annotation, and `plexus routes` shows `wireguard`

### Requirement: The overlay follows the node

With `geneve` or `wireguard`, the agent SHALL exit when the node's `InternalIP` or the MTU
of the interface holding it differs from what the overlay was set up with, so that the
restarted agent sets it up again.

#### Scenario: A changed address or MTU sets the overlay up again

- **WHEN** the agent compares the node's address and interface MTU with the overlay's, the
  same, with another address and with another MTU
- **THEN** it continues when they are the same and stops naming the old and new value
  otherwise

#### Scenario: A changed interface MTU restarts the agent

- **WHEN** the MTU of a node's interface changes while the agents use WireGuard
- **THEN** the agent on that node restarts and the device's MTU becomes the new MTU minus 60

### Requirement: The overlay filter covers IPv6

With `geneve`, the agent SHALL drop UDP to the Geneve port arriving over IPv6, and SHALL
keep dropping packets to the Geneve port from other sources than the nodes' addresses even
when they arrive decapsulated from the overlay.

#### Scenario: Geneve over IPv6 is dropped

- **WHEN** the rules are built for the overlay, with and without known nodes, and without
  the overlay
- **THEN** an `ip6` table drops UDP to the Geneve port whenever the overlay is on, the `ip`
  table drops it from other sources than the nodes on any interface, and without the
  overlay both tables are removed
