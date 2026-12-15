<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add the flow observer

## 1. Toolchain

- [ ] 1.1 clang and libbpf headers in the dev image from the pinned snapshot; `aya` as a dependency with every new crate at least 7 days old

## 2. Kernel programs

- [ ] 2.1 `bpf/flow.bpf.c`: flow table, ring buffer, lost-event counter, one program per hook, always `TCX_NEXT`; the build script compiles it for `bpfel`

## 3. Agent

- [ ] 3.1 `plexus-api`: `Flow`, `ObserveMessage`, `Request::Observe`
- [ ] 3.2 `flows.rs`: event decoding, recent flows, followers, pod labels; unit tests
- [ ] 3.3 `observer.rs`: load, TCX attach to every `plx…` interface from link events and resyncs, ring buffer reader, lost-event counter; failures reported, never fatal
- [ ] 3.4 `Request::Observe` streams over the socket with keepalives; `plexus-agent observe [--follow]`
- [ ] 3.5 `PLEXUS_FLOWS` setting; metrics `plexus_flow_observer_up`, `plexus_flow_interfaces`, `plexus_flow_events_total`, `plexus_flow_events_lost_total`

## 4. CLI

- [ ] 4.1 `plexus observe [NAMESPACE[/POD]] [--protocol] [--port] [--last] [--follow]`, table and JSON, pure views and filters with unit tests

## 5. Distribution and docs

- [ ] 5.1 Chart: `flows.enabled` in values, schema and docs; the `BPF` capability; manifest rendered again
- [ ] 5.2 Docs: observability, CLI, configuration, architecture (eBPF datapath, security), troubleshooting, README
- [ ] 5.3 E2E checks for flows, following, restarts, metrics and an observer that cannot load

## Evidence
