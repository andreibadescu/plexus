# cli

## ADDED Requirements

### Requirement: BGP sessions

`plexus bgp` SHALL list every node's BGP sessions: the peer, its AS, the state and how long,
the prefixes announced and the last error. It SHALL exit 1 unless every session is
established, and SHALL say so when no agent speaks BGP.

#### Scenario: The CLI lists BGP sessions

- **WHEN** `plexus bgp` runs with three established sessions, with a session that is not
  established, and with agents that do not speak BGP or predate it
- **THEN** it lists three rows with the router, AS 64512, `established` and each node's pod
  CIDR and exits 0; then shows the state and last error and exits 1; then says that no agent
  speaks BGP and exits 0
