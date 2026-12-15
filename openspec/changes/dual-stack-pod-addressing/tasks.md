<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: dual-stack pod addressing

## 1. Settings and protocol

- [ ] 1.1 `config.rs`: `PLEXUS_CLUSTER_CIDR` with an optional IPv6 CIDR, its checks and the refused combinations; unit tests
- [ ] 1.2 `plexus-api`: `ip6` in leases, `ip6`/`gateway6` in `Allocated`, `ip6` in `Found`, `pod_cidr6` in `Ready` and the inventory, routes of both families, `GATEWAY6`; wire-format tests

## 2. Agent

- [ ] 2.1 `ipam.rs` and `state.rs`: the IPv6 range, both families in one lease, restore and load checks per family; unit tests
- [ ] 2.2 `routes.rs`, `overlay.rs`, `wireguard.rs`: pod CIDRs and `InternalIP`s per family, routes planned and reconciled for both, device addresses of both families, IPv6 allowed IPs; unit tests
- [ ] 2.3 `masq.rs`: IPv6 masquerade in `ip6 plexus`; unit tests
- [ ] 2.4 `main.rs` and `server.rs`: wait for the node's IPv6 pod CIDR, stop when it changes, IPv6 forwarding warning, inventory and answers with IPv6; unit tests

## 3. Plugin

- [ ] 3.1 `plexus-cni`: the pod's IPv6 address, gateway route and neighbour, the host's /128 route and neighbour, CHECK of both addresses, the result with both families; unit tests

## 4. CLI

- [ ] 4.1 `plexus status`, `endpoints` and `routes` with both families; unit tests

## 5. Chart and docs

- [ ] 5.1 Chart: `clusterCIDR` schema and notes; manifest rendered again
- [ ] 5.2 Docs: configuration, installation (dual stack), architecture, troubleshooting, CLI, README

## 6. Checks

- [ ] 6.1 E2E: the `plexus-dual` cluster and its checks: addresses, IPv6 between pods natively, over Geneve and in WireGuard, IPv6 Service, IPv6 masquerade, restart, deletion, CLI

## Evidence
