# Agent settings

## ADDED Requirements

### Requirement: Routing setting

Pod CIDRs of other nodes SHALL be routed natively unless `routing.mode` (`PLEXUS_ROUTING`)
is `geneve`, and the overlay SHALL use UDP port `routing.genevePort` (`PLEXUS_GENEVE_PORT`,
default 6081). Any other mode, or a port outside 1-65535, SHALL stop the agent with an error
naming the setting, and the chart SHALL reject them before rendering.

#### Scenario: Native routing is the default

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** routing is native with Geneve port 6081, `PLEXUS_ROUTING=geneve` and
  `PLEXUS_GENEVE_PORT=7081` select the overlay on port 7081, and `PLEXUS_ROUTING=vxlan` or
  `PLEXUS_GENEVE_PORT=0` fail naming the variable

#### Scenario: The chart sets the routing mode

- **WHEN** the chart is rendered with `routing.mode=geneve` and `routing.genevePort=7081`,
  and again with `routing.mode=vxlan`
- **THEN** the first sets `PLEXUS_ROUTING` "geneve" and `PLEXUS_GENEVE_PORT` "7081" on the
  agent, and the second fails with a schema error for `routing.mode`
