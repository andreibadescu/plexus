# observability Specification

## Purpose

What plexus tells operators about itself: Prometheus metrics for requests, address pools,
routes, syncs and the flow observer, and its logs.

## Requirements

### Requirement: Prometheus metrics

Every agent SHALL serve Prometheus metrics for plugin requests, request latency, address
pool capacity and usage, routes to other nodes, sync results and its version.

#### Scenario: Metrics are exposed

- **WHEN** a node runs pods and its agent serves metrics
- **THEN** its `/metrics` shows the routes to the other nodes, the pool capacity, the
  allocated addresses and request counters

#### Scenario: Requests and pool usage are counted

- **WHEN** the agent answers an allocation and a status request
- **THEN** the request counters for both increase and the allocated-address gauge is 1

### Requirement: Flow observer metrics

Every agent SHALL export whether its flow observer runs, how many interfaces it observes, the
flow events it reported and the events lost because the ring buffer was full.

#### Scenario: Flow metrics are exposed

- **WHEN** the observer runs on a node with pods
- **THEN** its `/metrics` shows the observer up, one observed interface per pod interface and
  a non-zero event count

### Requirement: Lost flow events are counted promptly

The agent SHALL add flow events lost to a full ring buffer to
`plexus_flow_events_lost_total` within 2 seconds, and SHALL log a warning about lost events
at most once every 30 seconds.

#### Scenario: Lost events reach the metric within seconds

- **WHEN** the ring buffer overflows while the agent is paused, and the agent then resumes
- **THEN** `plexus_flow_events_lost_total` rises within 2 seconds

#### Scenario: Warnings about lost events are limited

- **WHEN** events are lost in several consecutive seconds
- **THEN** the metric counts every loss when it is read, the first loss is logged at once,
  and the losses of the following 30 seconds are logged together in one later warning

### Requirement: Policy metrics

Every agent enforcing policy SHALL export its policy syncs by result, the pods isolated for
each direction, the rules in its map and the packets dropped in each direction.

#### Scenario: Policy metrics are exposed

- **WHEN** a policy isolates server-a for ingress and refuses a connection to it
- **THEN** its node's `/metrics` shows successful policy syncs, one pod isolated for ingress,
  a non-zero rule count and a rise in ingress drops

### Requirement: Service metrics

With `services.enabled`, the agent SHALL export the number of Service frontends and backend
entries in its maps, count its Service syncs by result, the node interfaces with and without
the Service programs, and the frontends from outside it refuses.

#### Scenario: Service metrics are exposed

- **WHEN** Services exist and plexus balances them
- **THEN** `/metrics` has `plexus_service_frontends`, `plexus_service_backends` and
  `plexus_service_interfaces` above zero, `plexus_service_interfaces_failed` and
  `plexus_service_frontends_refused` at zero, and `plexus_service_syncs_total{result="ok"}`

### Requirement: WireGuard metrics

With `routing.mode: wireguard`, the agent SHALL export the number of WireGuard peers it has
configured, which are the other nodes that published a key.

#### Scenario: WireGuard metrics are exposed

- **WHEN** the agents use WireGuard on three nodes, and one node's key is withdrawn
- **THEN** `/metrics` on another node shows `plexus_wireguard_peers` 2, then 1

### Requirement: BGP metrics

With BGP on, the agent SHALL export for each peer chosen for its node whether its session is
established, and SHALL remove the series of a peer it no longer peers with.

#### Scenario: BGP metrics are exposed

- **WHEN** the agents' sessions with the router are established, and then refused
- **THEN** `/metrics` on a node shows `plexus_bgp_session_up{peer="ROUTER:179"}` 1, then 0

#### Scenario: Metrics of peers no longer chosen are removed

- **WHEN** the control plane loses the label its peer selects
- **THEN** its `/metrics` no longer has a `plexus_bgp_session_up` series for the router, and
  has it again, at 1, once the label is back
