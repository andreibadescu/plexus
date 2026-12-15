# Agent settings

## ADDED Requirements

### Requirement: BGP settings

The agent SHALL speak BGP as AS `PLEXUS_BGP_ASN` (`bgp.asn`) with the peers in
`PLEXUS_BGP_PEERS` (`bgp.peers`, `ASN@ADDRESS[:PORT]`, comma-separated, port 179 by
default), and SHALL stop with an error naming the setting on invalid values. The chart SHALL
pass them only with `bgp.enabled` and reject invalid values before rendering.

#### Scenario: BGP is off by default

- **WHEN** the agent starts without `PLEXUS_BGP_PEERS`, with
  `PLEXUS_BGP_ASN=64513` and `PLEXUS_BGP_PEERS=64512@192.0.2.1,4200000000@192.0.2.2:1179`,
  and with invalid values
- **THEN** BGP is off; then on as AS 64513 with peers 192.0.2.1:179 in AS 64512 and
  192.0.2.2:1179 in AS 4200000000; and peers without `PLEXUS_BGP_ASN`, AS 0 or 23456, a peer
  without an AS, with a bad address or port 0, and a peer listed twice fail naming the
  variable

#### Scenario: The chart sets BGP

- **WHEN** the chart is rendered with its defaults, with `bgp.enabled=true`, `bgp.asn=64513`
  and two peers, one with a port, with `bgp.enabled=true` and no peers, and with `bgp.asn=0`
- **THEN** the defaults set no BGP variable; the second sets `PLEXUS_BGP_ASN` "64513" and
  `PLEXUS_BGP_PEERS` with both peers; the last two fail with schema errors
