<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add the flow observer

## 1. Toolchain

- [x] 1.1 clang and libbpf headers in the dev image from the pinned snapshot; `aya` as a dependency with every new crate at least 7 days old

## 2. Kernel programs

- [x] 2.1 `bpf/flow.bpf.c`: flow table, ring buffer, lost-event counter, one program per hook, always `TCX_NEXT`; the build script compiles it for `bpfel`

## 3. Agent

- [x] 3.1 `plexus-api`: `Flow`, `ObserveMessage`, `Request::Observe`
- [x] 3.2 `flows.rs`: event decoding, recent flows, followers, pod labels; unit tests
- [x] 3.3 `observer.rs`: load, TCX attach to every `plx…` interface from link events and resyncs, ring buffer reader, lost-event counter; failures reported, never fatal
- [x] 3.4 `Request::Observe` streams over the socket with keepalives; `plexus-agent observe [--follow]`
- [x] 3.5 `PLEXUS_FLOWS` setting; metrics `plexus_flow_observer_up`, `plexus_flow_interfaces`, `plexus_flow_events_total`, `plexus_flow_events_lost_total`

## 4. CLI

- [x] 4.1 `plexus observe [NAMESPACE[/POD]] [--protocol] [--port] [--last] [--follow]`, table and JSON, pure views and filters with unit tests

## 5. Distribution and docs

- [x] 5.1 Chart: `flows.enabled` in values, schema and docs; the `BPF` capability; manifest rendered again
- [x] 5.2 Docs: observability, CLI, configuration, architecture (eBPF datapath, security), troubleshooting, README
- [x] 5.3 E2E checks for flows, following, restarts, metrics and an observer that cannot load

## Evidence

- PASS | A connection between pods on different nodes is observed on both nodes | scripts/e2e on the code of 3c871eb (kind, Linux 6.8) | plexus-e2e/client-a:33814 -> plexus-e2e/server-b:8080: SYN egress on plexus-worker and ingress on plexus-worker2
- PASS | The end of a connection is reported | scripts/e2e on the code of 3c871eb | client-a:33814 -> server-b:8080 on plexus-worker: FIN,ACK (5 packets, 437 bytes)
- PASS | Pods connect while observed | scripts/e2e on the code of 3c871eb | every pod interface observed on all 3 nodes (plexus_flow_interfaces = plx links) while same-node, cross-node, service and egress checks passed
- PASS | A restarted agent observes existing pods | scripts/e2e on the code of 3c871eb | after restarting plexus-worker2's agent it observed all 2 pod interfaces again and a new connection to server-b
- PASS | An observer that cannot load leaves pod networking working | scripts/e2e on the code of 3c871eb (BPF capability removed) | nodes Ready, client-a -> server-b answered; plexus observe exit 1 with 3 nodes unavailable: failed to create map EVENTS
- PASS | A turned-off observer says so | cargo test: a_turned_off_observer_says_so | one error line "the flow observer is off (flows.enabled=false)", then the stream ends
- PASS | Following shows new flows | scripts/e2e on the code of 3c871eb | plexus observe --follow announced 3 nodes and printed client-a -> server-a:8080 SYN on plexus-worker while running
- PASS | Filters select flows | cargo test: filters_select_flows_by_pod_protocol_and_port | namespace, pod at either end, protocol and port each narrow the three sample flows as expected
- PASS | Flow metrics are exposed | scripts/e2e on the code of 3c871eb | plexus-worker /metrics: observer up, 2 of 2 pod interfaces observed, 48 events
- PASS | The flow observer is on by default | cargo test: defaults_fill_optional_settings, settings_can_be_changed, invalid_settings_are_errors | on by default, PLEXUS_FLOWS=false turns it off, PLEXUS_FLOWS=maybe fails naming the variable
