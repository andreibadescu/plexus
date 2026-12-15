# Pod networking

## ADDED Requirements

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
