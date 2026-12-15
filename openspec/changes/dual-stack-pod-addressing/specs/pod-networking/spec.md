# pod-networking delta

## MODIFIED Requirements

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

## ADDED Requirements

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
