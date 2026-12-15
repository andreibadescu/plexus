# Node agent

## ADDED Requirements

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
