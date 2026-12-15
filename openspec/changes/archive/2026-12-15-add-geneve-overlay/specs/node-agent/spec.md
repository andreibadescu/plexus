# Node agent

## ADDED Requirements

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
