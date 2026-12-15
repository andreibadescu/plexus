# Agent settings

## MODIFIED Requirements

### Requirement: BGP settings

The agent SHALL speak BGP as AS `PLEXUS_BGP_ASN` (`bgp.asn`) with the peers in
`PLEXUS_BGP_PEERS` (`bgp.peers`, `ASN@ADDRESS[:PORT][;KEY=VALUE...]`, comma-separated, port
179 by default, with the labels a node needs to peer with it), and SHALL stop with an error
naming the setting on invalid values. The chart SHALL pass them only with `bgp.enabled` and
reject invalid values before rendering.

#### Scenario: BGP is off by default

- **WHEN** the agent starts without `PLEXUS_BGP_PEERS`, with
  `PLEXUS_BGP_ASN=64513` and `PLEXUS_BGP_PEERS=64512@192.0.2.1,4200000000@192.0.2.2:1179`,
  with node selectors, and with invalid values
- **THEN** BGP is off; then on as AS 64513 with peers 192.0.2.1:179 in AS 64512 and
  192.0.2.2:1179 in AS 4200000000, for every node; then with each peer's labels; and peers
  without `PLEXUS_BGP_ASN`, AS 0 or 23456, a peer without an AS, with a bad address or port
  0, a peer listed twice, and a malformed label key or value fail naming the variable

#### Scenario: The chart sets BGP

- **WHEN** the chart is rendered with its defaults, with `bgp.enabled=true`, `bgp.asn=64513`
  and two peers, one with a port and a node selector of two labels, with `bgp.enabled=true`
  and no peers, with `bgp.asn=0`, and with a malformed label key
- **THEN** the defaults set no BGP variable; the second sets `PLEXUS_BGP_ASN` "64513" and
  `PLEXUS_BGP_PEERS` with both peers and the selector; the last three fail with schema
  errors

### Requirement: Admission policy setting

The chart and the manifest SHALL install a ValidatingAdmissionPolicy and its binding that
apply only to the agent's service account, for Nodes and every Node subresource, unless
`admissionPolicy.enabled` is false.

#### Scenario: The chart ships the admission policy

- **WHEN** the chart is rendered with its defaults, in another namespace, with
  `admissionPolicy.enabled=false` and with `admissionPolicy.enabled=yes`
- **THEN** the defaults render the policy, matching `nodes` and `nodes/*`, and its binding
  matching `system:serviceaccount:kube-system:plexus`, the second matches that namespace's
  service account, the third renders neither, and the last fails with a schema error

## ADDED Requirements

### Requirement: BGP Service address blocks

The agent SHALL announce Service addresses only inside the blocks of
`PLEXUS_BGP_SERVICE_IPS` (`bgp.serviceIPs`, IPv4 CIDRs, comma-separated, none by default),
and SHALL refuse blocks with host bits, blocks overlapping the cluster CIDR and blocks
without peers. The chart SHALL pass them with `bgp.enabled` and let the agent list and
watch Services and endpoint slices when they are set.

#### Scenario: Service address blocks are checked

- **WHEN** the agent starts with peers and no blocks, with
  `PLEXUS_BGP_SERVICE_IPS=198.51.100.0/24,203.0.113.0/28`, and with invalid blocks
- **THEN** it announces no Service address; then the two blocks; and a block that is not a
  CIDR, one with host bits, one overlapping the cluster CIDR, and blocks without
  `PLEXUS_BGP_PEERS` fail naming the variable

#### Scenario: The chart sets the Service address blocks

- **WHEN** the chart is rendered with `bgp.enabled=true`, a peer, `bgp.serviceIPs` of two
  blocks and `services.enabled=false`, with the same and `policy.enabled=false`, and with a
  block that is not a CIDR
- **THEN** the first sets `PLEXUS_BGP_SERVICE_IPS` to both blocks; the second still lets the
  ClusterRole list and watch Services and endpoint slices; the last fails with a schema
  error
