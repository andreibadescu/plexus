# cli delta

## ADDED Requirements

### Requirement: IPv6 flows

`plexus observe` SHALL show an IPv6 address without a pod in brackets before its port, name
ICMPv6 messages, and select ICMPv6 flows with `--protocol icmpv6`.

#### Scenario: IPv6 flows are shown and filtered

- **WHEN** IPv6 TCP and ICMPv6 flows are rendered and filtered by protocol
- **THEN** an unnamed IPv6 end reads `[fd00:10:244:1::5]:8080`, a named one `ns/pod:8080`, an
  ICMPv6 echo request reads `echo request` with protocol `ICMPv6`, and `--protocol icmpv6`
  selects only the ICMPv6 flows
