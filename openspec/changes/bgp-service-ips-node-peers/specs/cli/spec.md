# CLI

## MODIFIED Requirements

### Requirement: BGP sessions

`plexus bgp` SHALL list every node's BGP sessions: the peer, its AS, the state and how long,
the prefixes announced and the last error, at most three prefixes per row in the table and
all of them as JSON. It SHALL exit 1 unless every session is established, SHALL say so when
no agent speaks BGP, and SHALL say so when agents speak BGP but no node has a peer.

#### Scenario: The CLI lists BGP sessions

- **WHEN** `plexus bgp` runs with three established sessions, with a session that is not
  established, and with agents that do not speak BGP or predate it
- **THEN** it lists three rows with the router, AS 64512, `established` and each node's pod
  CIDR and exits 0; then shows the state and last error and exits 1; then says that no agent
  speaks BGP and exits 0

#### Scenario: Long announcements are shortened in the table

- **WHEN** a session announces the pod CIDR and five Service addresses, and when agents speak
  BGP without any session
- **THEN** the table shows the first three prefixes and "+3 more" while `-o json` lists all
  six; then it says that no BGP peer is chosen for any node and exits 0
