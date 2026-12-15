# flow-observer Specification

## Purpose

What plexus shows about pod traffic: eBPF programs on every pod interface report new flows,
TCP handshakes and closes without changing or dropping a packet, and pod networking never
depends on them.

## Requirements

### Requirement: Flows on pod interfaces

Every agent SHALL observe IPv4 traffic on both hooks of the host side of every pod's veth,
including pods started after it, and SHALL report the first packet of each flow in each
direction and every TCP SYN, FIN or RST not yet reported for that flow, with the node, the
direction seen from the pod, addresses, ports, protocol, and packets and bytes so far. The
programs SHALL never change or drop a packet.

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

### Requirement: Observation follows the agent

The agent SHALL attach the programs through links it holds, so they detach when it stops, and
a restarted agent SHALL observe every existing pod interface again.

#### Scenario: A restarted agent observes existing pods

- **WHEN** a node's agent restarts
- **THEN** every pod interface on that node is observed again and a new connection to a pod
  that was already running there is observed

### Requirement: Observation never blocks networking

When the observer is turned off or cannot load, the agent SHALL keep serving pods, report
the reason to flow requests and set its observer metric to 0.

#### Scenario: An observer that cannot load leaves pod networking working

- **WHEN** the agents run without the `BPF` capability
- **THEN** nodes stay Ready, pods connect, and `plexus observe` names each node's observer as
  unavailable and exits 1

#### Scenario: A turned-off observer says so

- **WHEN** the observer is turned off and a client asks for flows
- **THEN** the agent answers that the flow observer is off
