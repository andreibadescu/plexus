<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add a Geneve overlay between nodes

## 1. Agent

- [ ] 1.1 `config.rs`: `PLEXUS_ROUTING` (native, geneve) and `PLEXUS_GENEVE_PORT`; unit tests
- [ ] 1.2 `overlay.rs`: the device in collect-metadata mode with IPv4 inside, its address (first host of the pod CIDR), MTU from the `InternalIP`'s interface, recreate on difference, removal; `routes.rs`: overlay routes with tunnel destination, source and preferred source, read back from the kernel; unit tests
- [ ] 1.3 `main.rs`: device and routes at every node sync, exit when the device cannot be created at start, pod MTU; `masq.rs`: input chain dropping Geneve from non-nodes, applied when nodes change; `balancer.rs`: leave the device out; inventory and `plexus routes` show the routing mode; unit tests
- [ ] 1.4 `balancer.rs`: scan flows when the last scan is five minutes old; log when refusals end; unit tests

## 2. Distribution, docs and checks

- [ ] 2.1 Chart: `routing.mode` and `routing.genevePort` with schema; manifest rendered again; docs/configuration
- [ ] 2.2 Docs: architecture (overlay, node-side address, MTU, filter, comparison), installation (requirements, switching), network policy (node traffic from the overlay address), troubleshooting, README
- [ ] 2.3 E2E: bridge filter for pod addresses in the test VM, native fails, overlay for pods, MTU, Services, the node, NodePorts, policy, spoofed Geneve, device repair, back to native; `frames.py` Geneve sender

## Evidence
