# pod-networking Specification

## Purpose

What pods get from plexus: an address from their node's pod CIDR, connectivity to other pods
on any node without address translation, Services and DNS, egress with the node's address,
and cleanup when they go away.

## Requirements

### Requirement: Pod addresses

Every pod SHALL get one IPv4 address from its node's IPv4 pod CIDR and, when the cluster
CIDR includes an IPv6 CIDR, one IPv6 address from its node's IPv6 pod CIDR, each unique on
that node.

#### Scenario: Pod gets an address from its node's CIDR

- **WHEN** pods start on two different nodes
- **THEN** each pod's address lies in the pod CIDR of the node it runs on

#### Scenario: An exhausted pool refuses new pods

- **WHEN** every usable address of the node's CIDR is taken and another pod starts
- **THEN** the agent refuses with "exhausted" and the plugin reports CNI error code 100

#### Scenario: Dual-stack pods get an address of each family

- **WHEN** pods start on both nodes of a dual-stack cluster
- **THEN** each pod's `status.podIPs` holds an IPv4 address in its node's IPv4 pod CIDR and
  an IPv6 address in its node's IPv6 pod CIDR, and its `eth0` holds the IPv6 address as a
  /128 with a default route via `fe80::1`

#### Scenario: Both families are allocated together

- **WHEN** the agent allocates for attachments with an IPv6 range, asks again for one of
  them, exhausts a small IPv6 range, releases and restarts from saved leases
- **THEN** each attachment holds one IPv4 and one IPv6 address, asking again returns the
  same two, an exhausted IPv6 range refuses with "exhausted" and keeps no IPv4 address for
  the refused attachment, reserved addresses are never handed out, and a freed address is
  not reused straight away

### Requirement: Pod-to-pod connectivity

Pods SHALL reach each other on the same node and across nodes without address translation.

#### Scenario: Same-node pods connect

- **WHEN** a pod connects to another pod on the same node
- **THEN** the connection succeeds

#### Scenario: Pods on different nodes connect

- **WHEN** a pod connects to a pod on another node
- **THEN** the connection succeeds

#### Scenario: The peer sees the real pod address

- **WHEN** a pod connects to a pod on another node
- **THEN** the server sees the client pod's own address as the source

### Requirement: Services and DNS

Pods SHALL reach ClusterIP Services by DNS name, with kube-proxy doing the load balancing.

#### Scenario: Pods reach a service by name

- **WHEN** a pod connects to `<service>.<namespace>.svc.cluster.local`
- **THEN** cluster DNS resolves it and a backend pod answers

### Requirement: Egress

Traffic from pods to addresses outside the cluster CIDR SHALL leave with the node's address.

#### Scenario: Traffic leaving the cluster is masqueraded

- **WHEN** a pod connects to a server outside the cluster on the node network
- **THEN** the server sees the pod's node address as the source

### Requirement: Cleanup

Deleting a pod SHALL remove its interfaces and free its address.

#### Scenario: Deleting a pod frees its interface and address

- **WHEN** a running pod is deleted
- **THEN** its host-side veth disappears and the agent no longer holds its address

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

### Requirement: Pod addresses routed by the network with BGP

With BGP on, routers peering with the nodes SHALL learn every node's pod CIDR with that
node's address as next hop, so machines that route through them reach pods by their
addresses. A peer that supports graceful restart SHALL keep a node's route while that
node's agent restarts.

#### Scenario: Routers learn every node's pod CIDR

- **WHEN** the agents speak BGP to a router that accepts the nodes as passive neighbours
- **THEN** the router has three established sessions and a route for each node's pod CIDR via
  that node's `InternalIP`

#### Scenario: Machines outside the cluster reach pods by their addresses

- **WHEN** the router connects to a pod's address before and after the agents speak BGP
- **THEN** before, it gets no answer; after, the pod answers and sees the router's own
  address

#### Scenario: Routes stay while the agent restarts

- **WHEN** a node's agent pod is deleted while the router keeps connecting to a pod on that
  node
- **THEN** every request is answered, the router's session with that node goes down and comes
  back, and the node's route is no longer stale afterwards

### Requirement: IPv6 between pods

In a dual-stack cluster, pods SHALL reach each other over IPv6 on the same node and across
nodes without address translation, with every routing mode.

#### Scenario: Pods connect over IPv6

- **WHEN** a pod connects over IPv6 to a pod on the same node and to a pod on the other node
- **THEN** both connections succeed and the server on the other node sees the client pod's
  own IPv6 address

#### Scenario: Pods connect over IPv6 through the overlay

- **WHEN** the network between the nodes drops IPv6 pod addresses and `routing.mode` is
  `geneve`
- **THEN** pods on different nodes connect over IPv6, which they could not natively, and the
  server sees the client pod's IPv6 address

#### Scenario: IPv6 between pods is encrypted

- **WHEN** `routing.mode` is `wireguard` and a pod sends a marker over IPv6 to a pod on the
  other node
- **THEN** the pod answers and the marker never appears in the traffic between the nodes

### Requirement: IPv6 Services and egress

In a dual-stack cluster, pods SHALL reach IPv6 Services through kube-proxy, and IPv6 traffic
leaving the IPv6 cluster CIDR SHALL leave with the node's IPv6 address when masquerading.

#### Scenario: Pods reach an IPv6 Service

- **WHEN** a pod connects to an IPv6 Service by its name
- **THEN** cluster DNS resolves it to the IPv6 cluster IP and a backend pod answers

#### Scenario: IPv6 traffic leaving the cluster is masqueraded

- **WHEN** a pod connects over IPv6 to a server outside the cluster on the node network
- **THEN** the server sees the pod's node IPv6 address as the source

### Requirement: Reserved IPv6 addresses

The IPv6 range SHALL never hand out the reserved subnet anycast addresses of RFC 2526: an
address whose last 64 bits lie in `fdff:ffff:ffff:ff80` to `fdff:ffff:ffff:ffff` or in
`ffff:ffff:ffff:ff80` to `ffff:ffff:ffff:ffff`, and SHALL drop a saved IPv6 address among
them while keeping the lease's IPv4 address.

#### Scenario: Subnet anycast addresses are never handed out

- **WHEN** a pool allocates from an IPv6 range that ends at the top of a /64, from one that
  holds the `fdff:ffff:ffff:ff80` block, and restores saved leases holding such addresses
- **THEN** no reserved address is handed out, the range is exhausted once only the reserved
  addresses are left, and the saved reserved addresses are dropped with their IPv4 addresses
  kept

### Requirement: IPv6 needs an MTU of 1280

In a dual-stack cluster, an agent whose Geneve or WireGuard device would get an MTU below
1280, which IPv6 needs, SHALL stop with a message naming the device's MTU and the node
interface's, so its node stays `NotReady`.

#### Scenario: An overlay MTU below 1280 stops a dual-stack agent

- **WHEN** the node interface's MTU leaves the overlay device less than 1280 bytes in a
  dual-stack cluster, and the same in an IPv4 cluster
- **THEN** the dual-stack agent stops naming both MTUs and its node goes `NotReady` until the
  MTU is back; the IPv4 agent sets the device up
