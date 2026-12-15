# service-load-balancing Specification

## Purpose

How plexus balances Kubernetes Services without kube-proxy: cluster IPs translated where
sockets connect, NodePorts, external and load-balancer IPs translated on the node's
interfaces, backends chosen as kube-proxy chooses them, and Services kept working while the
agent is away.

## Requirements

### Requirement: Cluster IPs are balanced where connections are made

With `services.enabled`, a TCP connection or UDP datagram from a pod or from the node to a
Service's cluster IP and port SHALL go to one of that port's backends, chosen when the socket
connects or sends, and replies SHALL show the cluster IP and port as their source.

#### Scenario: Pods reach Services without kube-proxy

- **WHEN** plexus balances Services in a cluster without kube-proxy
- **THEN** the nodes become `Ready`, the cluster DNS answers through its cluster IP and
  client-a reaches server-b's Service by name

#### Scenario: Connections are spread over the ready backends

- **WHEN** a Service has two ready backends on different nodes and a client makes 20
  connections to its cluster IP
- **THEN** both backends answer

#### Scenario: Replies come from the Service address

- **WHEN** a pod sends a UDP datagram to a Service's cluster IP from an unconnected socket
- **THEN** the reply it receives names the cluster IP and port as its source

#### Scenario: The node reaches Services

- **WHEN** a process in a node's own network namespace connects to a cluster IP
- **THEN** a backend answers

#### Scenario: A pod reaches itself through its Service

- **WHEN** the only backend of a Service connects to that Service's cluster IP
- **THEN** it answers itself

### Requirement: Backends as kube-proxy chooses them

A Service port's backends SHALL be its ready endpoints, or its serving terminating endpoints
when none is ready; for `internalTrafficPolicy: Local` only those on the client's node. A port
without backends SHALL refuse connections at once.

#### Scenario: A Service without backends refuses connections

- **WHEN** a Service selects no ready pod
- **THEN** a connection to its cluster IP fails at once with "connection refused"

#### Scenario: Backends follow their pods

- **WHEN** one of a Service's two backends is deleted
- **THEN** every following connection goes to the remaining backend

#### Scenario: A local internal traffic policy uses only the node's backends

- **WHEN** a Service with `internalTrafficPolicy: Local` has its only backend on
  plexus-worker2
- **THEN** a client on plexus-worker2 reaches it and a client on plexus-worker is refused

#### Scenario: Backends are chosen as kube-proxy chooses them

- **WHEN** the agent computes frontends from Services and endpoint slices
- **THEN** cluster IPs, NodePorts on each node address, external IPs and load-balancer IPs get
  frontends; headless, ExternalName and SCTP ports, load-balancer IPs with `ipMode: Proxy` or
  with `loadBalancerSourceRanges` get none; backends are the ready endpoints, the serving
  terminating ones when none is ready, and the node's own for local traffic policies

#### Scenario: Backend changes never leave a gap

- **WHEN** the backends of frontends change, frontends appear and frontends go away
- **THEN** the changes write new backend sets first, then point frontends at them, then
  remove frontends and the sets nothing points to; frontends with equal backends share a set
  and set numbers are never reused

### Requirement: Traffic from outside the node

With `services.enabled`, TCP and UDP traffic arriving from outside the node at a NodePort on
one of the node's addresses, an external IP or a load-balancer IP SHALL go to a backend, and
the replies SHALL come from the address and port the client used. A backend on the node SHALL
see the client's address; with `externalTrafficPolicy: Local` only the node's backends SHALL
be used and traffic for a node without one SHALL be dropped.

#### Scenario: NodePorts answer from outside the cluster

- **WHEN** a client outside the cluster connects to a NodePort on the node of the only
  backend and on another node
- **THEN** both answer, and the backend sees the client's own address on its node

#### Scenario: A local external traffic policy keeps the client's address

- **WHEN** a NodePort Service with `externalTrafficPolicy: Local` has its only backend on
  plexus-worker2
- **THEN** its NodePort on plexus-worker2 answers a client outside the cluster with the
  client's address and its NodePort on plexus-worker does not answer

#### Scenario: External IPs are served

- **WHEN** a Service lists an external IP that the client outside the cluster routes to a node
- **THEN** the client reaches the Service's backend through that address

### Requirement: Services survive the agent

The translation SHALL stay in force while the agent restarts or is missing, and an agent with
`services.enabled=false` SHALL remove it.

#### Scenario: Services keep working while the agent is away

- **WHEN** no agent runs on any node
- **THEN** pods still reach Services by cluster IP and clients outside the cluster still
  reach NodePorts

#### Scenario: Turning Service load balancing off removes it

- **WHEN** the agents start with `services.enabled=false`
- **THEN** the pinned Service programs and maps are gone and cluster IPs no longer answer;
  with it back on they answer again
