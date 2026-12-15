# Service load balancing

## ADDED Requirements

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
