# Agent settings

## MODIFIED Requirements

### Requirement: Routing setting

Pod CIDRs of other nodes SHALL be routed natively unless `routing.mode` (`PLEXUS_ROUTING`)
is `geneve` or `wireguard`. The Geneve overlay SHALL use UDP port `routing.genevePort`
(`PLEXUS_GENEVE_PORT`, default 6081) and WireGuard SHALL listen on `routing.wireguardPort`
(`PLEXUS_WIREGUARD_PORT`, default 51871). Any other mode, or a port outside 1-65535, SHALL
stop the agent with an error naming the setting, and the chart SHALL reject them before
rendering.

#### Scenario: Native routing is the default

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** routing is native, `PLEXUS_ROUTING=geneve` selects Geneve on 6081 and with
  `PLEXUS_GENEVE_PORT=7081` on 7081, `PLEXUS_ROUTING=wireguard` selects WireGuard on 51871
  and with `PLEXUS_WIREGUARD_PORT=51000` on 51000, and `PLEXUS_ROUTING=vxlan`,
  `PLEXUS_GENEVE_PORT=0` or `PLEXUS_WIREGUARD_PORT=65536` fail naming the variable

#### Scenario: The chart sets the routing mode

- **WHEN** the chart is rendered with `routing.mode=geneve` and `routing.genevePort=7081`,
  with `routing.mode=wireguard` and `routing.wireguardPort=51000`, and with
  `routing.mode=vxlan`
- **THEN** the first sets `PLEXUS_ROUTING` "geneve" and `PLEXUS_GENEVE_PORT` "7081", the
  second `PLEXUS_ROUTING` "wireguard" and `PLEXUS_WIREGUARD_PORT` "51000" on the agent, and
  the third fails with a schema error for `routing.mode`

## ADDED Requirements

### Requirement: Key publishing permission

The chart SHALL let the agent patch `nodes/status` only with `routing.mode: wireguard`.

#### Scenario: Only WireGuard may patch nodes

- **WHEN** the chart is rendered with its defaults, with `routing.mode=geneve` and with
  `routing.mode=wireguard`
- **THEN** only the last ClusterRole has `patch` on `nodes/status`, and none has any verb
  beyond `get`, `list` and `watch` on `nodes`
