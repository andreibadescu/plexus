# Observability

## ADDED Requirements

### Requirement: BGP metrics

With BGP on, the agent SHALL export for each peer whether its session is established.

#### Scenario: BGP metrics are exposed

- **WHEN** the agents' sessions with the router are established, and then refused
- **THEN** `/metrics` on a node shows `plexus_bgp_session_up{peer="ROUTER:179"}` 1, then 0
