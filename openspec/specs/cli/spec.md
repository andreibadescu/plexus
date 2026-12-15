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
