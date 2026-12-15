# Harden Service load balancing

## Why

The final review of Service load balancing passed it with gaps that can break traffic from
outside the node without anyone noticing:

- `NAT_FWD`, the table of flows from outside, is least recently used and the agent clears
  only UDP flows when a backend goes away. A TCP flow to a deleted pod stays, so a client
  that reuses the same address and port for a new connection is sent to an address nothing
  answers.
- The node masquerades traffic for backends on other nodes to source ports 32768-65535, and
  its own sockets use ephemeral ports in that range. An external IP or load-balancer IP that
  is one of the node's own addresses, served from outside on such a port, takes the replies
  to those connections for new Service traffic.
- When the Service programs cannot be attached to one of the node's interfaces, the agent
  only logs a warning: the node reports ready while NodePorts on that interface drop every
  packet.

Conformance runs also fail some tests with `services.enabled`, and the docs do not say which.

## What changes

- **Flows end with their backend.** At every sync the agent deletes TCP and UDP flows from
  outside that lead to a backend no endpoint slice lists any more, so a reused client port
  reaches a backend that exists. UDP flows to a backend that is no longer chosen are cleared
  as before; TCP connections to a backend that is still listed, such as a terminating pod,
  keep it, as with kube-proxy. The check also runs after an agent restart, so flows left
  while no agent ran are cleared too.
- **Masqueraded ports are not served from outside.** A frontend for traffic from outside on
  one of the node's addresses with a port of 32768 or above is not written. Clients on the
  node still reach it at their sockets. The agent logs the frontends it leaves out when they
  change and counts them in `plexus_service_frontends_refused`.
- **Nodes report interfaces without the Service programs.** STATUS answers that the node is
  not ready, naming the interfaces, while any of the node's interfaces lacks the Service
  programs. The agent retries at every sync and the node becomes ready once they are
  attached. `plexus_service_interfaces` and `plexus_service_interfaces_failed` count them.
- **Docs**: the masquerade port range for external IPs on node addresses, what a failed
  attach does, how flows to removed backends end, and which conformance tests fail with
  `services.enabled` (session affinity, for cluster IPs and NodePorts, which is not
  implemented).

## Who benefits

Operators who expose Services through NodePorts, external IPs or load-balancer IPs on a
cluster without kube-proxy, and those who run conformance tests against it.

## Out of scope

Session affinity, a configurable masquerade range, decoding unknown frontends left in the
maps by a newer agent (they are rewritten at the next sync), IPv6, and the other items under
"Out of scope" in add-service-load-balancing.
