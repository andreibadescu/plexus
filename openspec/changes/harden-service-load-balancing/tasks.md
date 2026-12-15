<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: harden Service load balancing

## 1. Agent

- [x] 1.1 `services.rs`: every address and port the balanced Services' slices list; `balancer.rs`: clear TCP flows to backends outside the sets that no slice lists, UDP flows and sticky choices to backends outside the sets, scanning after start and when a chosen or listed backend goes; unit test
- [x] 1.2 `services.rs`: `refuse_masqueraded` removes frontends from outside on a node address at port 32768 or above; `balancer.rs` logs them when they change; unit test
- [x] 1.3 `balancer.rs`, `server.rs`: keep the interfaces without the Service programs after each sync; STATUS answers `Unavailable` naming them; unit test
- [x] 1.4 `metrics.rs`: `plexus_service_interfaces`, `plexus_service_interfaces_failed`, `plexus_service_frontends_refused`; unit test

## 2. Docs and checks

- [x] 2.1 Docs: architecture (flows, masquerade range, failed attach), installation (conformance runs), observability, troubleshooting, README check count
- [x] 2.2 E2E: a reused client port after the backend is replaced, an external IP on a node address in the masquerade range, an interface that refuses the programs, the new metrics

## Evidence

- PASS | A reused client port reaches a new backend | scripts/e2e --fresh on 75738e4 (kind, Linux 6.8), frames.py httpfrom from the test VM | from source port 40123 to 172.18.0.3:30084 (plexus-worker): reuse-a (on plexus-worker2, masqueraded); after reuse-a was deleted and reuse-b started on plexus-worker, the same source port reached reuse-b
- PASS | Flows are cleared by protocol and listing | cargo test on 75738e4: flows_are_cleared_by_protocol_and_listing | backend .5 chosen, .6 only listed, .7 gone: forward entries cleared for UDP to .6 and .7 and TCP to .7 only, reply entries the same, sticky choices for .6 and .7; a backend that stops being listed triggers a scan, an unchanged one does not
- PASS | A node address in the masquerade range is not served from outside | scripts/e2e --fresh on 75738e4 | Service high with plexus-worker's address 172.18.0.3 as external IP on port 40000: the test VM got no answer, client-a on plexus-worker got server-b, plexus_service_frontends_refused 1 on plexus-worker
- PASS | Frontends in the masquerade range are left out | cargo test on 75738e4: frontends_in_the_masquerade_range_are_left_out | NodePort 32768 and external IP port 40000 on the node address removed for traffic from outside and returned; their frontends for clients on the node, the external IP 192.0.2.10:40000, NodePort 32767 and port 80 stay
- PASS | STATUS waits for the Service maps | cargo test on 75738e4: status_waits_for_the_service_maps | Unavailable naming Services before the maps are written, Ready after
- PASS | STATUS names interfaces without the Service programs | cargo test on 75738e4: status_names_interfaces_without_the_service_programs | Unavailable with "eth1, eth2" in the message while they are recorded, Ready once the list is empty
- PASS | An interface that refuses the Service programs keeps the node unavailable | scripts/e2e --fresh on 75738e4 | dummy e2e0 with 203.0.113.99/32 on plexus-worker while its link pin directory was read-only: STATUS exit non-zero with "the Service programs are not attached to e2e0", plexus_service_interfaces_failed 1; directory writable again: STATUS exit 0, failed 0, nodes Ready
- PASS | Service metrics are exposed | scripts/e2e --fresh on 75738e4; cargo test: metrics_render_with_the_plexus_prefix | plexus-worker: 22 frontends, 11 backend entries, 11 ok syncs, 1 interface with the programs, 0 failed, 0 refused; the unit test renders plexus_service_interfaces, plexus_service_interfaces_failed and plexus_service_frontends_refused
