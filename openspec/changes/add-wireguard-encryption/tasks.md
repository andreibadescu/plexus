<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: encrypt pod traffic between nodes with WireGuard

## 1. Agent

- [ ] 1.1 `config.rs`: `PLEXUS_ROUTING=wireguard` and `PLEXUS_WIREGUARD_PORT`; unit tests
- [ ] 1.2 `wireguard.rs`: the device, the private key file (generate, 0600, atomic, replace corrupt), private key set and public key read back over generic netlink, peers planned from the nodes' keys and applied by difference; unit tests
- [ ] 1.3 `routes.rs`: routes into a device; `main.rs`: device, key annotation (exit at start, repair at sync), peers and routes at every sync, devices of other modes removed, pod MTU, exit when the node's address or interface MTU changes; `balancer.rs`: leave the device out; inventory and `plexus routes` show `wireguard`; `plexus_wireguard_peers`; unit tests
- [ ] 1.4 `masq.rs`: `ip6` table dropping Geneve over IPv6, comment on decapsulated packets; unit tests

## 2. Distribution, docs and checks

- [ ] 2.1 Chart: `routing.mode: wireguard`, `routing.wireguardPort`, `nodes/status` patch only with WireGuard; manifest rendered again; docs/configuration
- [ ] 2.2 Docs: architecture (WireGuard, keys, fail closed, what is encrypted, security notes, comparison), installation (requirements, switching), troubleshooting, observability, README
- [ ] 2.3 E2E: WireGuard manifest; without the permission the agents stop; pods, capture without the marker, MTU, Services, the node, NodePorts, withdrawn key, metrics, device repair with the same key, MTU change, back to native; `frames.py` capture

## Evidence
