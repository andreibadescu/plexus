# Observability

## ADDED Requirements

### Requirement: WireGuard metrics

With `routing.mode: wireguard`, the agent SHALL export the number of WireGuard peers it has
configured, which are the other nodes that published a key.

#### Scenario: WireGuard metrics are exposed

- **WHEN** the agents use WireGuard on three nodes, and one node's key is withdrawn
- **THEN** `/metrics` on another node shows `plexus_wireguard_peers` 2, then 1
