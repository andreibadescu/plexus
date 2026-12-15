# Observability

## MODIFIED Requirements

### Requirement: BGP metrics

With BGP on, the agent SHALL export for each peer chosen for its node whether its session is
established, and SHALL remove the series of a peer it no longer peers with.

#### Scenario: BGP metrics are exposed

- **WHEN** the agents' sessions with the router are established, and then refused
- **THEN** `/metrics` on a node shows `plexus_bgp_session_up{peer="ROUTER:179"}` 1, then 0

#### Scenario: Metrics of peers no longer chosen are removed

- **WHEN** the control plane loses the label its peer selects
- **THEN** its `/metrics` no longer has a `plexus_bgp_session_up` series for the router, and
  has it again, at 1, once the label is back
