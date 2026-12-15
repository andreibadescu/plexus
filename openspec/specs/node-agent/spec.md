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
