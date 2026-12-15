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

### Requirement: Flows from outside end with their backend

The agent SHALL delete flows from outside, TCP and UDP, that lead to a backend no endpoint
slice of a balanced Service lists, and UDP flows and unconnected UDP sockets' choices that
lead to a backend in no backend set. TCP flows to a backend that a slice still lists SHALL
keep it. The check SHALL also run when the agent starts.

#### Scenario: A reused client port reaches a new backend

- **WHEN** a client outside the cluster connects to a NodePort from a fixed source port, the
  Service's only backend is deleted and replaced by a pod on another node, and the client
  connects again from the same port
- **THEN** the new backend answers

#### Scenario: Flows are cleared by protocol and listing

- **WHEN** the agent decides which flow entries to delete for backends that left the backend
  sets, some still listed by a slice and some not
- **THEN** UDP entries for every backend outside the sets go, TCP entries go only for
  backends no slice lists, entries for current backends stay, and the reply entries follow
  the same rule

### Requirement: Ports of masqueraded replies are not served from outside

A frontend for traffic from outside SHALL NOT be written when its address is one of the
node's own and its port is 32768 or above, the ports masqueraded traffic and the node's own
sockets use. Clients on the node SHALL still reach it. The agent SHALL log such frontends
when they change and count them.

#### Scenario: A node address in the masquerade range is not served from outside

- **WHEN** a Service lists plexus-worker's address as an external IP on port 40000
- **THEN** the test VM gets no answer at that address and port, client-a on plexus-worker
  reaches the backend through it, and plexus-worker counts one refused frontend

#### Scenario: Frontends in the masquerade range are left out

- **WHEN** the agent computes frontends for external IPs and NodePorts on the node's
  addresses and elsewhere, below and above port 32768
- **THEN** only the frontends for traffic from outside on a node address at 32768 or above are
  removed and returned; frontends for clients on the node and on other addresses stay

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

### Requirement: Flow scans repeat

Besides scanning when the agent starts and when a backend stops being chosen or listed, the
agent SHALL scan flows from outside when its last scan is five minutes old.

#### Scenario: A scan repeats after five minutes

- **WHEN** the agent decides whether to scan, with the same backends as at the last scan
- **THEN** it does not scan within five minutes of the last scan and does after them, and it
  scans at once when it never scanned or a backend left

### Requirement: Refusals that end are logged

The agent SHALL log when the frontends it refuses from outside change, including when none is
refused any more.

#### Scenario: The end of refusals is logged

- **WHEN** the refused frontends go from none to one, stay, and go back to none
- **THEN** the agent logs the refused frontend, then nothing, then that every frontend is
  served again

### Requirement: Service addresses announced over BGP

With BGP on and `bgp.serviceIPs` set, each node SHALL announce as /32 routes the external
IPs and load-balancer IPs inside those blocks that it serves to traffic from outside with a
backend: any backend with `externalTrafficPolicy: Cluster`, one on the node with `Local`.
It SHALL withdraw an address when that is no longer so, and SHALL never announce addresses
outside the blocks.

#### Scenario: Which Service addresses a node announces

- **WHEN** the announcements are computed for Services with external and load-balancer IPs
  inside and outside the blocks, with cluster and local policies, backends on this node, on
  another node, only terminating or none, `ipMode: Proxy`, `loadBalancerSourceRanges`, a
  NodePort on the node's address, and two Services claiming one address
- **THEN** each node announces the addresses inside the blocks that have a backend on its
  terms, including the one with only a serving terminating backend, and none of the others;
  NodePorts add no address

#### Scenario: Routers reach external IPs through every node

- **WHEN** `bgp.serviceIPs` holds 198.51.100.0/24 and the solo Service, with its only backend
  on plexus-worker2 and the cluster policy, lists the external IP 198.51.100.80
- **THEN** the router has a route to 198.51.100.80/32 with all three nodes as next hops and
  reaches server-b at 198.51.100.80:8080

#### Scenario: Load-balancer IPs with a local policy are announced by their backends' nodes

- **WHEN** a LoadBalancer Service with `externalTrafficPolicy: Local` and its only backend on
  plexus-worker2 gets the load-balancer IP 198.51.100.81 in its status
- **THEN** the router's route to 198.51.100.81/32 goes only via plexus-worker2, and server-b
  sees the router's own address

#### Scenario: Addresses outside the blocks are not announced

- **WHEN** another LoadBalancer Service gets 203.0.113.81, outside `bgp.serviceIPs`
- **THEN** no node announces it and the router has no route to it, while it does have the
  addresses inside the blocks

#### Scenario: A Service address is withdrawn when it is no longer served

- **WHEN** the load-balancer IP is removed from the Service's status
- **THEN** the router's route to it is gone within seconds, the sessions stay established,
  and `plexus bgp` no longer lists it

#### Scenario: Service routes stay while the agent restarts

- **WHEN** plexus-worker2's agent is deleted while the router requests the load-balancer IP
  every 0.5 s for 40 s
- **THEN** every request is answered, and the router's route to it is no longer stale once
  the new agent's session is up
