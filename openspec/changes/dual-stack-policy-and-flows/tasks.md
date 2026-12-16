<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: dual-stack network policy and flows

## 1. Datapath

- [ ] 1.1 `datapath.bpf.c`: IPv6 parsing through extension headers, cut and later-fragment handling, neighbour discovery and listener messages within the link, `ENDPOINTS6`, `IDENTITIES6`, `CIDRS6`, `CONNTRACK6`, the IPv6 source check, ICMPv6 errors and echo, 16-byte addresses in flow keys and 64-byte events
- [ ] 1.2 `datapath.rs`: the IPv6 maps pinned with the others, written and read back; `flows.rs`: 64-byte events of both families; unit tests

## 2. Policy

- [ ] 2.1 `policy.rs`: both addresses per pod and local endpoint, address blocks of both families, a Service identity per family with that family's backends, IPv6 endpoint entries and changes; `controller.rs`: the node's IPv6 addresses and IPv6 leases; unit tests

## 3. Settings and repairs

- [ ] 3.1 `config.rs`: policy allowed with an IPv6 cluster CIDR; `main.rs`: a dual-stack overlay MTU below 1280 stops the agent; `ipam.rs`: RFC 2526 addresses never handed out and dropped on restore; unit tests

## 4. API and CLI

- [ ] 4.1 `plexus-api`: flow endpoints with an IP of either family, `icmpv6`; `plexus observe`: bracketed IPv6 ends, ICMPv6 names, `--protocol icmpv6`; unit tests

## 5. Chart and docs

- [ ] 5.1 Chart: schema without the policy requirement for IPv6, values comment; manifest rendered again
- [ ] 5.2 Docs: network policy, architecture (dual stack, network policy, flow observer, security's source check, Cilium table), observability, configuration, installation, CLI, troubleshooting, README

## 6. Checks

- [ ] 6.1 E2E: `plexus-dual` with policy on; IPv6 policy, source, cut-short and extension-header, flow, agent-away and overlay MTU checks; `frames.py` IPv6 frames

## Evidence
