<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add Service load balancing in eBPF

## 1. Kernel programs

- [ ] 1.1 `bpf/services.bpf.c`: frontend and backend maps, `connect4`, `sendmsg4`, `recvmsg4`, `getpeername4` with reverse and sticky maps, refusal without backends; `from_network` and `to_network` with `NAT_FWD`, `NAT_REV`, checksum updates and the masquerade mark; built by `build.rs`
- [ ] 1.2 `datapath.bpf.c`: read the ports of the packet an ICMP error reports only within its own total length

## 2. Agent

- [ ] 2.1 `services.rs`: frontends and backends from Services, endpoint slices, the node's name and addresses; backend sets shared by content; gap-free change order; unit tests
- [ ] 2.2 `balancer.rs`: load against pinned maps, pin cgroup and interface links and replace their programs atomically, remove pins when off, write changes, read the maps back, flush flows to removed backends
- [ ] 2.3 `PLEXUS_SERVICES` setting; caches for Services and endpoint slices without policy; the balancer task with its settle delay and resync; STATUS waits for Services; masquerade rule for marked packets; metrics; unit tests

## 3. Distribution, docs and checks

- [ ] 3.1 Chart: `services.enabled`, `apiServer.host` and `apiServer.port` with schema, the cgroup mount, RBAC without policy; manifest rendered again; docs/configuration
- [ ] 3.2 Docs: architecture, installation without kube-proxy, network policy, observability, troubleshooting, README
- [ ] 3.3 Test cluster without kube-proxy; E2E: spreading, UDP replies, the node, hairpin, refusals, backend changes, traffic policies, NodePorts, external IPs, agents away, turning it off

## Evidence
