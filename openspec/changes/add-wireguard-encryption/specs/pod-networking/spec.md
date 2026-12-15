# Pod networking

## ADDED Requirements

### Requirement: Encryption between nodes with WireGuard

With `routing.mode: wireguard`, pod traffic between nodes SHALL travel encrypted in
WireGuard between the nodes' `InternalIP`s, with pod addresses unchanged inside, so pods,
Services and the node's own traffic work across a network that does not carry pod
addresses and nothing on that network can read them. Pods SHALL get an MTU that leaves
room for WireGuard unless `mtu` is set, and traffic to a node without a published key SHALL
be dropped rather than sent in clear.

#### Scenario: Pods connect across nodes through WireGuard

- **WHEN** the network between the nodes drops packets with pod addresses and the agents
  use `routing.mode: wireguard`
- **THEN** a pod reaches a pod on another node, which sees the client pod's own address

#### Scenario: Nothing crosses between the nodes in clear

- **WHEN** a pod sends a request carrying a marker to a pod on another node while the
  bridge between the nodes is captured
- **THEN** the answer arrives, the capture holds WireGuard packets between the two nodes'
  addresses on port 51871, and no frame on the bridge holds the marker

#### Scenario: Pod MTU leaves room for WireGuard

- **WHEN** a pod starts on a node with WireGuard and no `mtu` setting, and exchanges 8 KB
  requests and answers with a pod on another node
- **THEN** its interface MTU is the node's interface MTU minus 60 and the full answer arrives

#### Scenario: Services and the node work through WireGuard

- **WHEN** the network between the nodes drops pod addresses and the agents use WireGuard
- **THEN** a pod reaches a Service whose backend runs on another node by name, the node
  reaches a pod on another node from its WireGuard address, and a client outside the cluster
  reaches a NodePort on a node without the backend

#### Scenario: A node without a key gets nothing in clear

- **WHEN** a node's agent is paused and its key annotation removed
- **THEN** the other nodes drop it as a peer, a pod's request to a pod on it gets no answer
  and no frame with a pod address leaves for it, and once its agent runs again it publishes
  its key and the request is answered
