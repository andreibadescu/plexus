# cli delta

## ADDED Requirements

### Requirement: Dual-stack nodes and pods in the CLI

The CLI SHALL show both pod CIDRs of a dual-stack node, both addresses of a dual-stack pod
and the IPv6 routes between nodes, in the table and as JSON.

#### Scenario: The CLI shows both families

- **WHEN** `plexus status`, `plexus endpoints` and `plexus routes` run on a dual-stack
  cluster
- **THEN** status shows each node's IPv4 and IPv6 pod CIDRs, endpoints each pod's IPv4 and
  IPv6 addresses, and routes the IPv6 route to the other node's IPv6 pod CIDR next to the
  IPv4 one
