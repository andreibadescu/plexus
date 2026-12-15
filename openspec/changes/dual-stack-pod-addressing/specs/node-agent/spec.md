# node-agent delta

## ADDED Requirements

### Requirement: IPv6 routes between nodes

With an IPv6 cluster CIDR, the agent SHALL route every other node's IPv6 pod CIDR along the
routing mode, as for IPv4: via the node's IPv6 `InternalIP`, into the overlay towards its
IPv4 `InternalIP`, or into WireGuard among the peer's allowed IPs. It SHALL mark its own
IPv6 pod CIDR unreachable and skip nodes without the addresses a route needs.

#### Scenario: IPv6 routes follow nodes

- **WHEN** the agents run natively, with Geneve and with WireGuard on a dual-stack cluster
- **THEN** each node routes the other node's IPv6 pod CIDR via its IPv6 address, then into
  `plexus-geneve` with its IPv4 address as tunnel destination, then into `plexus-wg` with
  the CIDR among the peer's allowed IPs, each device holding the first host of the node's own
  IPv6 pod CIDR, and its own IPv6 pod CIDR as unreachable

#### Scenario: Routes are planned per family

- **WHEN** routes are planned for nodes with both families, one without an IPv6 pod CIDR
  and one without an IPv6 `InternalIP`, and with stale routes of both families present
- **THEN** the plan adds an IPv4 and an IPv6 route for the first, the IPv4 route alone for
  the others natively (the IPv6 route too for the last with an overlay), both unreachable
  routes, and removes the stale routes

### Requirement: The agent waits for the node's IPv6 pod CIDR

With an IPv6 cluster CIDR, the agent SHALL serve pods only once its node has an IPv6 pod
CIDR inside it, and SHALL stop when that CIDR changes, as for IPv4.

#### Scenario: A node's pod CIDRs are chosen per family

- **WHEN** a node lists IPv4 and IPv6 pod CIDRs, only an IPv4 one, or an IPv6 one outside
  the IPv6 cluster CIDR
- **THEN** the agent takes one CIDR of each family from the first, and keeps waiting for
  the others, saying it waits for an IPv6 pod CIDR

### Requirement: Durable dual-stack allocations

The agent SHALL save each pod's IPv6 address with its IPv4 address and apply the same trust
rules to both when it loads them.

#### Scenario: Agent restart keeps IPv6 addresses

- **WHEN** a node's agent restarts in a dual-stack cluster
- **THEN** existing pods keep both addresses and their IPv6 connectivity, and the state file
  still holds their IPv6 addresses

#### Scenario: Saved IPv6 leases are checked

- **WHEN** the agent loads a state file without IPv6 fields, one with IPv6 leases outside
  the IPv6 pod CIDR, reserved or held twice, and one whose IPv6 pod CIDR differs from the
  node's while leases hold IPv6 addresses
- **THEN** the first loads with its IPv4 leases; the second drops the bad IPv6 leases and
  reports them; the third stops the agent naming the file

#### Scenario: Deleting a dual-stack pod frees both addresses

- **WHEN** a pod in a dual-stack cluster is deleted
- **THEN** its host-side veth disappears and the agent no longer holds either address

### Requirement: IPv6 masquerade

With masquerade on and an IPv6 cluster CIDR, the agent SHALL masquerade IPv6 pod traffic
leaving the IPv6 cluster CIDR in the `ip6 plexus` table, next to the overlay's IPv6 filter.

#### Scenario: The IPv6 table masquerades and filters

- **WHEN** the rules are built with an IPv6 cluster CIDR, with and without Geneve, and
  without masquerade
- **THEN** the `ip6 plexus` table masquerades traffic from the IPv6 cluster CIDR to
  addresses outside it, keeps the Geneve filter with Geneve, and without masquerade or
  Geneve it is removed
