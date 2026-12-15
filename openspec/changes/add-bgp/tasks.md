<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: announce each node's pod CIDR to routers with BGP

## 1. Agent

- [ ] 1.1 `config.rs`: `PLEXUS_BGP_ASN` and `PLEXUS_BGP_PEERS`; unit tests
- [ ] 1.2 `bgp.rs`: messages (OPEN with capabilities, UPDATE with AS4 handling, End-of-RIB, KEEPALIVE, NOTIFICATION), checks on the peer's messages, the session (active only, timers, buffered reads, retries with backoff, graceful restart), status per peer; unit tests with a peer on loopback
- [ ] 1.3 `main.rs`: sessions started with the node's `InternalIP` as router ID; `plexus-api` inventory; `plexus_bgp_session_up`; unit tests
- [ ] 1.4 `wireguard.rs`: key file restricted to 0600 on load, leftover temporary file removed; unit test

## 2. CLI

- [ ] 2.1 `plexus bgp`; unit tests

## 3. Distribution, docs and checks

- [ ] 3.1 Chart: `bgp.enabled`, `bgp.asn`, `bgp.peers` with schema; manifest rendered again; docs/configuration
- [ ] 3.2 Docs: architecture (BGP, security notes with `nodes/status` cluster-wide and ideas to narrow it, comparison), installation, troubleshooting, observability, CLI, README
- [ ] 3.3 E2E: FRR router on the kind network; no route before BGP; routes learned; pods reached by address; agent restart; refused session; `plexus bgp`; metric

## Evidence
