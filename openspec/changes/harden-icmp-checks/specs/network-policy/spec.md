# Delta for network-policy

## MODIFIED Requirements

### Requirement: Stateful connections

Replies to an allowed connection, and ICMP errors about it, SHALL pass in both directions
regardless of the other side's isolation. An ICMP or ICMPv6 error SHALL count as about a
connection only when it is addressed to the source of the packet it quotes and that packet's
header carries the error's own IP version; any other error SHALL be judged as a new packet.

#### Scenario: Replies to allowed connections pass

- **WHEN** server-a allows ingress from client-a and no egress at all
- **THEN** client-a's request to server-a gets its answer

#### Scenario: Errors about allowed connections pass

- **WHEN** client-a allows no ingress and sends a UDP datagram to a closed port of server-b
- **THEN** server-b's ICMP port-unreachable error reaches client-a

#### Scenario: Errors reach only the source of the packet they quote

- **WHEN** client-a allows egress only to server-b and has sent it UDP datagrams over IPv4
  and IPv6 in the dual-stack cluster, then sends ICMP and ICMPv6 port-unreachable errors
  quoting server-b's answer to server-a and to server-b
- **THEN** `plexus observe` shows the errors to server-a dropped and those to server-b
  forwarded

#### Scenario: Errors quoting another IP version are judged as new packets

- **WHEN** client-a allows no ingress and has sent UDP datagrams to server-b over IPv4 and
  IPv6 in the dual-stack cluster, and ICMP and ICMPv6 errors reach its interface quoting its
  datagram, quoting it with the other IP version in its header, and quoting server-b's
  answer to it
- **THEN** the errors quoting its datagram pass and the others are dropped at its interface

### Requirement: Pods keep their own address

Packets a pod sends with a source address other than its own, of either family, SHALL be
dropped, and so SHALL IPv6 packets from a pod that holds no IPv6 address.

#### Scenario: A pod cannot send with another pod's address

- **WHEN** a TCP SYN with server-b's address as its source leaves client-a's interface
- **THEN** `plexus observe` shows it dropped on client-a's node

#### Scenario: A pod cannot send with another pod's IPv6 address

- **WHEN** a TCP SYN with server-b's IPv6 address as its source leaves client-a's interface
  in the dual-stack cluster
- **THEN** `plexus observe` shows it dropped on client-a's node, with server-b's name

## ADDED Requirements

### Requirement: Link-local control messages

Neighbour solicitations and advertisements and router solicitations with a hop limit of 255,
and multicast listener queries, reports and done messages with a hop limit of 1, addressed
to a link-local address or a link-local multicast group, SHALL pass untouched and unobserved.
Any other ICMPv6 message of those types SHALL be judged and observed as any other packet.

#### Scenario: Neighbour discovery passes only with its hop limit

- **WHEN** client-a allows no ingress in the dual-stack cluster and a neighbour solicitation
  with hop limit 255, a multicast listener report with hop limit 1, and the same two with
  hop limit 64 reach its interface
- **THEN** the first two pass and the two with hop limit 64 are dropped and counted

### Requirement: Pods send no router messages

With policy on, router advertisements and redirects a pod sends SHALL be dropped and counted
whatever their source and destination; those reaching a pod SHALL be judged as any other
packet.

#### Scenario: A pod cannot send router advertisements or redirects

- **WHEN** no policy isolates client-a in the dual-stack cluster and it sends a router
  advertisement and a redirect with hop limit 255 from its own IPv6 address, which the
  source check lets through
- **THEN** both are counted as egress drops on its node and `plexus observe` shows them
  dropped
