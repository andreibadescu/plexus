# flow-observer Specification

## Purpose

What plexus shows about pod traffic: eBPF programs on every pod interface report new flows,
TCP handshakes and closes with the policy's verdict. Observing never changes or drops a
packet, and with policy off pod networking never depends on it.

## Requirements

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

### Requirement: Observation follows the agent

With policy on, the agent SHALL pin the programs' links so they stay attached while it
restarts, and SHALL replace the program of each pinned link atomically when it starts. With
policy off, the links SHALL close with the agent, and a starting agent SHALL remove pins an
earlier one left. A restarted agent SHALL observe every existing pod interface again.

#### Scenario: A restarted agent observes existing pods

- **WHEN** a node's agent restarts
- **THEN** every pod interface on that node is observed again and a new connection to a pod
  that was already running there is observed

### Requirement: Observation never blocks networking

With policy off, when the observer is turned off or cannot load, the agent SHALL keep serving
pods, report the reason to flow requests and set its observer metric to 0.

#### Scenario: An observer that cannot load leaves pod networking working

- **WHEN** the agents run without the `BPF` capability and with policy off
- **THEN** nodes stay Ready, pods connect, and `plexus observe` names each node's observer as
  unavailable and exits 1

#### Scenario: A turned-off observer says so

- **WHEN** the observer is turned off and a client asks for flows
- **THEN** the agent answers that the flow observer is off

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

### Requirement: Stalled flow clients are disconnected

The agent SHALL end a flow stream when it cannot write a line to the client within 10
seconds, and SHALL keep serving its other flow clients.

#### Scenario: A stalled follower is disconnected

- **WHEN** one follower stops reading while flows keep arriving and another keeps reading
- **THEN** the agent ends the stalled follower's stream once a write has waited 10 seconds,
  and the other follower still receives new flows
