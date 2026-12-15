<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: Service addresses over BGP, and peers per node

## 1. Settings

- [ ] 1.1 `config.rs`: peer node selectors (`;KEY=VALUE`), `PLEXUS_BGP_SERVICE_IPS` with its checks; unit tests

## 2. Agent

- [ ] 2.1 `services.rs`: the Service addresses a node announces, from `compute`; unit tests
- [ ] 2.2 `bgp.rs`: the prefix set in a watch channel; UPDATEs and withdrawals split at 4,096 bytes; changes sent within a session; sessions wait for the first set; a stop signal with Cease 6/3 when established; `Peers` chooses sessions by labels, rows keyed per session, metric series removed; unit tests
- [ ] 2.3 `cluster.rs` and `main.rs`: caches with BGP Service addresses, the announcing task (settle, resync, the balancer's first sync, the 30 s fallback), peers chosen from the node watch

## 3. CLI

- [ ] 3.1 `plexus bgp`: three prefixes and "+N more" in the table, the message when no peer is chosen; unit tests

## 4. Chart

- [ ] 4.1 `bgp.peers[].nodeSelector` and `bgp.serviceIPs` in values, schema, helpers and the DaemonSet; RBAC for Services with Service addresses; the admission policy on `nodes/*`; manifest rendered again

## 5. Docs and checks

- [ ] 5.1 Docs: architecture (BGP, security, comparison), installation (Service addresses, peers per rack, router filters), configuration, CLI, observability, troubleshooting, README
- [ ] 5.2 E2E: peers chosen by a node label, one node losing and gaining it; external IP over ECMP; local-policy load-balancer IP; an address outside the blocks; withdrawal; Service routes kept while an agent restarts

## Evidence
