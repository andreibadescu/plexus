# Service load balancing

## ADDED Requirements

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
- **THEN** the node announces the addresses inside the blocks that have a backend on its
  terms, including the one with only a serving terminating backend, and none of the others,
  and the node's own addresses never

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
