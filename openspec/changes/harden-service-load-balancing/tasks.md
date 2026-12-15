<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: harden Service load balancing

## 1. Agent

- [ ] 1.1 `services.rs`: every address and port the balanced Services' slices list; `balancer.rs`: clear TCP flows to backends outside the sets that no slice lists, UDP flows and sticky choices to backends outside the sets, scanning after start and when a chosen or listed backend goes; unit test
- [ ] 1.2 `services.rs`: `refuse_masqueraded` removes frontends from outside on a node address at port 32768 or above; `balancer.rs` logs them when they change; unit test
- [ ] 1.3 `balancer.rs`, `server.rs`: keep the interfaces without the Service programs after each sync; STATUS answers `Unavailable` naming them; unit test
- [ ] 1.4 `metrics.rs`: `plexus_service_interfaces`, `plexus_service_interfaces_failed`, `plexus_service_frontends_refused`; unit test

## 2. Docs and checks

- [ ] 2.1 Docs: architecture (flows, masquerade range, failed attach), installation (conformance runs), observability, troubleshooting, README check count
- [ ] 2.2 E2E: a reused client port after the backend is replaced, an external IP on a node address in the masquerade range, an interface that refuses the programs, the new metrics

## Evidence

- FAIL | A reused client port reaches a new backend | not run | pending
- FAIL | Flows are cleared by protocol and listing | not run | pending
- FAIL | A node address in the masquerade range is not served from outside | not run | pending
- FAIL | Frontends in the masquerade range are left out | not run | pending
- FAIL | STATUS waits for the Service maps | not run | pending
- FAIL | STATUS names interfaces without the Service programs | not run | pending
- FAIL | An interface that refuses the Service programs keeps the node unavailable | not run | pending
- FAIL | Service metrics are exposed | not run | pending
