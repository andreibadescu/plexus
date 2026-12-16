# cli Specification

## Purpose

What the plexus CLI shows operators: every node's agent and its health, the pods' addresses
and the routes between nodes, read through the Kubernetes API.

## Requirements

### Requirement: Cluster status

`plexus status` SHALL list every node with its agent's readiness, version, pod CIDR, address
usage, routes and last route sync, and SHALL exit 1 unless every node is fully served.

#### Scenario: The CLI reports every node

- **WHEN** `plexus status` runs against the three-node cluster with plexus installed
- **THEN** every node shows a ready agent, its pod CIDR, its address usage and two routes, and it
  exits 0

#### Scenario: The CLI reports missing agents

- **WHEN** `plexus status` runs while no agent runs
- **THEN** every node shows its agent as missing and it exits 1

### Requirement: Endpoints and routes

`plexus endpoints` SHALL list pods with their address, node and host interface; `plexus
routes` SHALL list each node's routes to the other nodes.

#### Scenario: The CLI lists endpoints

- **WHEN** `plexus endpoints plexus-e2e` runs
- **THEN** server-a appears with its pod address, its node and a host interface that exists on
  that node

#### Scenario: The CLI lists routes

- **WHEN** `plexus routes` runs
- **THEN** it lists six routes, and each node reaches another node's pod CIDR via that node's
  address

#### Scenario: The endpoint filter is not the install namespace

- **WHEN** `plexus endpoints web --namespace plexus` is parsed
- **THEN** pods are filtered to `web` and agents are looked up in `plexus`

### Requirement: Flows

`plexus observe` SHALL show recent flows from every node, newest last, with pod names for
the addresses plexus assigned and each flow's verdict, and SHALL exit 1 if a node's flows
could not be read. `--follow` SHALL print new flows as they arrive until interrupted.
Filters SHALL select flows by a namespace or pod at either end, a protocol, a port and a
verdict.

#### Scenario: Following shows new flows

- **WHEN** `plexus observe --follow` runs and a pod then connects to another pod
- **THEN** the new flow is printed while the command runs

#### Scenario: Filters select flows

- **WHEN** flows are filtered by a pod, a protocol, a port and a verdict
- **THEN** only flows with that pod at either end, that protocol, that port at either end and
  that verdict are shown

### Requirement: BGP sessions

`plexus bgp` SHALL list every node's BGP sessions: the peer, its AS, the state and how long,
the prefixes announced and the last error, at most three prefixes per row in the table and
all of them as JSON. It SHALL exit 1 unless every session is established, SHALL say so when
no agent speaks BGP, and SHALL say so when agents speak BGP but no node has a peer.

#### Scenario: The CLI lists BGP sessions

- **WHEN** `plexus bgp` runs with three established sessions, with a session that is not
  established, and with agents that do not speak BGP or predate it
- **THEN** it lists three rows with the router, AS 64512, `established` and each node's pod
  CIDR and exits 0; then shows the state and last error and exits 1; then says that no agent
  speaks BGP and exits 0

#### Scenario: Long announcements are shortened in the table

- **WHEN** a session announces the pod CIDR and five Service addresses, and when agents speak
  BGP without any session
- **THEN** the table shows the first three prefixes and "+3 more" while `-o json` lists all
  six; then it says that no BGP peer is chosen for any node and exits 0

### Requirement: Dual-stack nodes and pods in the CLI

The CLI SHALL show both pod CIDRs of a dual-stack node, both addresses of a dual-stack pod
and the IPv6 routes between nodes, in the table and as JSON.

#### Scenario: The CLI shows both families

- **WHEN** `plexus status`, `plexus endpoints` and `plexus routes` run on a dual-stack
  cluster
- **THEN** status shows each node's IPv4 and IPv6 pod CIDRs, endpoints each pod's IPv4 and
  IPv6 addresses, and routes the IPv6 route to the other node's IPv6 pod CIDR next to the
  IPv4 one

### Requirement: IPv6 flows

`plexus observe` SHALL show an IPv6 address without a pod in brackets before its port, name
ICMPv6 messages, and select ICMPv6 flows with `--protocol icmpv6`.

#### Scenario: IPv6 flows are shown and filtered

- **WHEN** IPv6 TCP and ICMPv6 flows are rendered and filtered by protocol
- **THEN** an unnamed IPv6 end reads `[fd00:10:244:1::5]:8080`, a named one `ns/pod:8080`, an
  ICMPv6 echo request reads `echo request` with protocol `ICMPv6`, and `--protocol icmpv6`
  selects only the ICMPv6 flows
