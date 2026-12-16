# network-policy delta

## MODIFIED Requirements

### Requirement: Isolation follows the policies that select a pod

With `policy.enabled`, every agent SHALL enforce `networking.k8s.io/v1` NetworkPolicy for
IPv4 and, in a dual-stack cluster, for IPv6 on its node's pods: a pod selected by a policy
with `Ingress` (or `Egress`) in its `policyTypes` SHALL accept (or open) only the
connections some such policy allows, and a pod no policy selects for a direction SHALL be
unrestricted in it. Traffic between a pod and its own node SHALL always be allowed.

#### Scenario: Pods no policy selects accept every connection

- **WHEN** a policy denies all ingress to server-a
- **THEN** client-a still connects to server-b, which no policy selects

#### Scenario: A default-deny policy refuses new connections

- **WHEN** a policy selects server-a for ingress and allows nothing
- **THEN** client-a's connection to server-a times out

#### Scenario: The pod's node can always reach it

- **WHEN** a policy denies all ingress to server-a
- **THEN** a connection from server-a's node to server-a succeeds

#### Scenario: A default-deny policy refuses IPv6 connections

- **WHEN** a policy denies all ingress to server-a in the dual-stack cluster
- **THEN** client-a's connections to server-a over IPv6 and IPv4 time out, server-a's node
  still reaches it over IPv6, and client-a still reaches server-b over IPv6

### Requirement: Pods keep their own address

Packets a pod sends with a source address other than its own, of either family, SHALL be
dropped, and so SHALL IPv6 packets from a pod that holds no IPv6 address. Neighbour
discovery and multicast listener messages addressed within the link SHALL pass.

#### Scenario: A pod cannot send with another pod's address

- **WHEN** a TCP SYN with server-b's address as its source leaves client-a's interface
- **THEN** `plexus observe` shows it dropped on client-a's node

#### Scenario: A pod cannot send with another pod's IPv6 address

- **WHEN** a TCP SYN with server-b's IPv6 address as its source leaves client-a's interface
  in the dual-stack cluster
- **THEN** `plexus observe` shows it dropped on client-a's node, with server-b's name

### Requirement: Cut-short transport headers

The programs SHALL read transport headers only within the IP packet: the IPv4 total length,
or the IPv6 payload length after at most six extension headers. They SHALL not report as a
flow a TCP, UDP, SCTP, ICMP or ICMPv6 packet whose header (20, 8, 12, 8 or 8 bytes) does not
fit within it, nor an IPv6 packet whose transport header is not found within six extension
headers, and with policy on SHALL drop both, whatever the pod's isolation, and count them
among the drops.

#### Scenario: A cut-short transport header is dropped

- **WHEN** a UDP packet whose total length ends after 2 bytes of its header, followed in the
  frame by the rest of a header, and a TCP first fragment holding 8 bytes of its header reach
  a pod interface no policy isolates
- **THEN** both are dropped and counted as ingress drops on the pod's node, neither shows in
  `plexus observe`, and a later fragment, which carries no header, passes uncounted

#### Scenario: A cut-short IPv6 transport header is dropped

- **WHEN** an IPv6 UDP packet whose payload length ends 2 bytes into its header, and an IPv6
  TCP SYN behind seven destination options headers, reach a pod interface no policy isolates
  in the dual-stack cluster
- **THEN** both are dropped and counted as ingress drops, neither shows in `plexus observe`,
  and a later IPv6 fragment passes uncounted

## ADDED Requirements

### Requirement: Network policy over IPv6

Rules SHALL apply to IPv6 as to IPv4: pod and namespace selectors match both addresses of a
pod, an address block matches addresses of its own family only, a Service's cluster IP of
each family is allowed when the rules allow every ready backend of that family, replies and
ICMPv6 errors about allowed connections pass, and extension headers SHALL not keep a
packet's ports from the rules. The node's IPv6 addresses SHALL count as the node.

#### Scenario: IPv6 ingress is allowed by pod labels

- **WHEN** server-b allows ingress only from pods labelled `role=client` in the dual-stack
  cluster
- **THEN** client-a, labelled and on the other node, connects over IPv6, and a pod without
  the label does not

#### Scenario: IPv6 address blocks with exceptions are honoured

- **WHEN** client-a allows egress only to the IPv6 cluster CIDR except server-a's IPv6
  address
- **THEN** client-a reaches server-b over IPv6, and neither server-a over IPv6 nor server-b
  over IPv4

#### Scenario: Egress through an IPv6 Service follows its backends

- **WHEN** client-a allows egress to the cluster DNS pods on port 53 and to server-b's pods
  on TCP 8080
- **THEN** client-a reaches server-b's IPv6 Service by name, and not server-a's IPv6 Service

#### Scenario: Replies and ICMPv6 errors about allowed connections pass

- **WHEN** client-a allows no ingress and connects to server-b over IPv6, then sends a UDP
  datagram to a closed port of server-b over IPv6
- **THEN** the connection gets its answer and server-b's ICMPv6 port-unreachable error
  reaches client-a

#### Scenario: Extension headers do not hide the ports

- **WHEN** client-a allows ingress only on TCP 8080 and IPv6 TCP SYNs behind hop-by-hop and
  destination options headers reach its interface, to port 9 and to port 8080
- **THEN** the SYN to port 9 is dropped and counted, and the SYN to port 8080 passes

#### Scenario: IPv6 policy holds while the agent is away

- **WHEN** no agent runs in the dual-stack cluster and a deny-all ingress policy selects
  server-a
- **THEN** client-a still cannot reach server-a over IPv6 and still reaches server-b over
  IPv6

#### Scenario: Peers of both families get their identities

- **WHEN** policy state is computed for dual-stack pods, IPv4 and IPv6 address blocks, a
  dual-stack Service and the node's addresses of both families
- **THEN** both addresses of a pod carry its label identity, each block matches only
  addresses of its family, each cluster IP of the Service follows its own family's backends,
  the node's addresses are the host, and the IPv6 entries read back as written
