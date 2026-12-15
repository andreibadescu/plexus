<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add NetworkPolicy in eBPF

## 1. Protocol and settings

- [ ] 1.1 `plexus-api`: `Request::Attach`, `Response::Attached`, `ErrorKind::Unavailable`, `Verdict::Dropped`; wire-format tests
- [ ] 1.2 `PLEXUS_POLICY` setting, chart value `policy.enabled` with its schema, docs/configuration; tests

## 2. Kernel programs

- [ ] 2.1 `bpf/datapath.bpf.c` (from `flow.bpf.c`): one parse per packet, policy maps, conntrack, ICMP errors, source check, drop counters, verdict in events; load-time globals for observing and enforcing

## 3. Agent

- [ ] 3.1 `policy.rs`: selectors, identities, address-block prefixes, port blocks, Service backends and the desired map state; unit tests
- [ ] 3.2 `datapath.rs`: load against pinned maps, pinned links replaced atomically, map writes in gap-free order, cleanup when both features are off; unit test for the write order
- [ ] 3.3 Watches for pods, namespaces, policies, Services and endpoint slices; recompute at most every 200 ms and at each resync; the `attach` request; failing closed; policy metrics
- [ ] 3.4 Flows with verdicts; drop counters read into the metrics

## 4. Plugin and CLI

- [ ] 4.1 `plexus-cni` ADD sends `attach` after wiring and undoes the wiring when refused; `Unavailable` maps to code 11
- [ ] 4.2 `plexus observe`: `VERDICT` column and `--verdict`; tests

## 5. Distribution, docs and checks

- [ ] 5.1 Chart: RBAC for pods, namespaces, network policies, Services and endpoint slices; the `/sys/fs/bpf` mount; manifest rendered again
- [ ] 5.2 Docs: network-policy.md, architecture, observability, CLI, configuration, installation, troubleshooting, README
- [ ] 5.3 E2E: policies, Services, replies and ICMP errors, spoofed sources, new pods, agents away and without `BPF`, policy off; `frames.py` modes for a pod's namespace

## Evidence
