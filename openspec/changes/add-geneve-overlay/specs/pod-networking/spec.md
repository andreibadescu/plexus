# Pod networking

## ADDED Requirements

### Requirement: A Geneve overlay between nodes

With `routing.mode: geneve`, pod traffic between nodes SHALL travel in Geneve between the
nodes' `InternalIP`s, with pod addresses unchanged inside, so pods, Services, network
policies and the node's own traffic work across a network that does not carry pod
addresses. Pods SHALL get an MTU that leaves room for the overlay unless `mtu` is set, and a
node SHALL accept Geneve packets only from other nodes' addresses.

#### Scenario: Pods connect across nodes over the overlay

- **WHEN** the network between the nodes drops packets with pod addresses, and the agents
  switch from native routing to the overlay
- **THEN** a pod's connection to a pod on another node fails with native routing and
  succeeds over the overlay, where the server sees the client pod's own address

#### Scenario: Pod MTU leaves room for the overlay

- **WHEN** a pod starts on a node with the overlay and no `mtu` setting, and exchanges 8 KB
  requests and answers with a pod on another node
- **THEN** its interface MTU is the node's interface MTU minus 36 and the full answer arrives

#### Scenario: Services work over the overlay

- **WHEN** the network between the nodes drops pod addresses and the agents use the overlay
- **THEN** a pod reaches a Service whose backend runs on another node by name, the node
  reaches a pod on another node, and a client outside the cluster reaches a NodePort on a
  node without the backend

#### Scenario: Policies hold over the overlay

- **WHEN** a policy on a pod allows ingress only from pods labelled `role: client`, and pods
  on another node connect over the overlay
- **THEN** the labelled pod connects and an unlabelled pod on the same node gets no answer

#### Scenario: Only nodes send into the overlay

- **WHEN** the same Geneve packet, carrying UDP from an unused address of one node's pod CIDR
  to a pod on another node, is sent once from that node and once from the test VM
- **THEN** the pod's node observes the one from the node and not the one from the test VM
