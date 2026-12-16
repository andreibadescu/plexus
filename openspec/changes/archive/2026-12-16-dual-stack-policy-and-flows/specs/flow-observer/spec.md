# flow-observer delta

## MODIFIED Requirements

### Requirement: Flows on pod interfaces

Every agent SHALL observe IPv4 and IPv6 traffic on both hooks of the host side of every
pod's veth, including pods started after it, and SHALL report the first packet of each flow
in each direction and every TCP SYN, FIN or RST not yet reported for that flow, with the
node, the direction seen from the pod, addresses, ports, protocol, packets and bytes so far,
and the verdict: `forwarded`, or `dropped` when NetworkPolicy refused it. Observing SHALL
never change or drop a packet.

#### Scenario: A connection between pods on different nodes is observed on both nodes

- **WHEN** client-a connects to server-b's port 8080 on another node
- **THEN** `plexus observe` shows the SYN as egress on client-a's node and as ingress on
  server-b's node, with both pods' names and port 8080

#### Scenario: The end of a connection is reported

- **WHEN** a connection between two pods closes
- **THEN** a FIN event reports the packets and bytes the flow carried

#### Scenario: Pods connect while observed

- **WHEN** the observer is attached to every pod interface
- **THEN** pods connect on the same node, across nodes, through a service and out of the
  cluster

#### Scenario: Dropped connections show in flows

- **WHEN** a policy refuses client-a's connection to server-a
- **THEN** `plexus observe --verdict dropped` shows the SYN as dropped ingress on server-a's
  node

#### Scenario: IPv6 connections are observed on both nodes

- **WHEN** client-a connects to server-b's port 8080 over IPv6 in the dual-stack cluster,
  and a policy then refuses its IPv6 connection to server-a
- **THEN** `plexus observe` shows the SYN as egress on client-a's node and as ingress on
  server-b's node with both pods' names, and the SYN to server-a as dropped ingress

### Requirement: Headers the observer reads

The programs SHALL read untagged Ethernet frames carrying IPv4 or IPv6. They SHALL skip a
frame that still carries an 802.1Q or 802.1ad tag when it reaches them, and a TCP segment
whose data offset gives a header shorter than 20 bytes, without reporting either.

#### Scenario: A TCP header shorter than 20 bytes is not reported

- **WHEN** a TCP SYN whose data offset is 4 and a well-formed TCP SYN reach a pod interface
- **THEN** `plexus observe` shows the well-formed SYN and nothing for the short one

#### Scenario: Tagged frames are not reported

- **WHEN** a TCP SYN behind an 802.1Q tag reaches a pod interface
- **THEN** `plexus observe` shows nothing for it

#### Scenario: Kernel events of both families decode

- **WHEN** 64-byte flow events carrying an IPv4 and an IPv6 flow are decoded, and records of
  the wrong size, family or values
- **THEN** both give their addresses, ports, counts and verdicts, and the others are ignored
