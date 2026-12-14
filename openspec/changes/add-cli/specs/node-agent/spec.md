# Node agent

## ADDED Requirements

### Requirement: Inventory

The agent SHALL answer a read-only inventory request with its node, version, pod CIDR,
capacity, leases, routes, last route sync and settings.

#### Scenario: The inventory reports leases, routes and settings

- **WHEN** the agent holds one lease and has synced one route
- **THEN** its inventory lists the lease, the route with the sync result, the capacity and the
  masquerade setting
