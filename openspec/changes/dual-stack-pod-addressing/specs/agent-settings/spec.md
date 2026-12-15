# agent-settings delta

## ADDED Requirements

### Requirement: Dual-stack cluster CIDR

`PLEXUS_CLUSTER_CIDR` (`clusterCIDR`) SHALL take an IPv4 CIDR and optionally an IPv6 CIDR,
comma-separated in either order. The agent SHALL refuse a second CIDR of one family, an IPv6
CIDR alone, host bits, an IPv6 prefix longer than /112, and, with an IPv6 CIDR,
`PLEXUS_POLICY=true`, `PLEXUS_SERVICES=true` or an MTU below 1280, naming the setting.

#### Scenario: Dual-stack cluster CIDRs are checked

- **WHEN** the agent starts with `10.244.0.0/16,fd00:10:244::/56`, with
  `fd00:10:244::/56, 10.244.0.0/16`, and with invalid combinations
- **THEN** both give the IPv4 and IPv6 cluster CIDRs; two IPv4 or two IPv6 CIDRs, an IPv6
  CIDR alone, `fd00:10:244::1/56`, `fd00::/120`, policy or Services on, and an MTU of 1200
  with an IPv6 CIDR fail naming the variable

#### Scenario: The chart sets a dual-stack cluster CIDR

- **WHEN** the chart is rendered with `clusterCIDR=10.244.0.0/16,fd00:10:244::/56`,
  `policy.enabled=false`, and with `clusterCIDR=10.244.0.0/16;fd00::/56`
- **THEN** the first sets `PLEXUS_CLUSTER_CIDR` to both CIDRs; the second fails with a
  schema error
