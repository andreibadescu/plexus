# pod-networking Specification

## Purpose

What pods get from plexus: an address from their node's pod CIDR, connectivity to other pods
on any node without address translation, Services and DNS, egress with the node's address,
and cleanup when they go away.

## Requirements

### Requirement: Pod addresses

Every pod SHALL get one IPv4 address from its node's pod CIDR, unique on that node.

#### Scenario: Pod gets an address from its node's CIDR

- **WHEN** pods start on two different nodes
- **THEN** each pod's address lies in the pod CIDR of the node it runs on

#### Scenario: An exhausted pool refuses new pods

- **WHEN** every usable address of the node's CIDR is taken and another pod starts
- **THEN** the agent refuses with "exhausted" and the plugin reports CNI error code 100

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
