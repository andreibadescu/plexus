<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add pod networking

## 1. Protocol and agent

- [x] 1.1 `plexus-api`: request and response types, sync client, wire-format tests
- [x] 1.2 Agent IPAM pool, state file with atomic saves and refusal of untrusted state
- [x] 1.3 Agent socket server with rollback on failed saves; route planning and reconciliation; nftables masquerade; plugin and conflist installation; `health` command
- [x] 1.4 Agent main loop: wait for the pod CIDR, install last, watch nodes with readiness from `InitDone`, 30-second resync

## 2. Plugin

- [x] 2.1 CNI environment and configuration parsing, interface names from the attachment
- [x] 2.2 Datapath: veth pair, namespace thread, address, gateway neighbour and routes, teardown, check
- [x] 2.3 ADD, DEL, CHECK, STATUS, GC with error codes 11, 50, 100-102 and rollback of a failed ADD; binary tests including a fake agent

## 3. Packaging and tests

- [x] 3.1 Image from prebuilt static binaries on Alpine (`deploy/image/Dockerfile`, `scripts/image`), manifest with dropped capabilities and probes
- [x] 3.2 `scripts/e2e` and `tests/e2e/run.sh`; kube-linter, kubeconform, Trivy exceptions with reasons; licences and path dependencies in `deny.toml`
- [x] 3.3 Disk guards (`scripts/disk-check`), removal of older plexus images, no `target/` in image layers
- [x] 3.4 Bootstrap review follow-ups: single remote shell with `mktemp` for image loading, `/Users` check, binary test for code 1

## 4. Docs

- [x] 4.1 README (how it works, try it, checks), AGENTS.md notes

## Evidence

- PASS | Pod gets an address from its node's CIDR | scripts/e2e --fresh | server-a, client-a in 10.244.2.0/24 (plexus-worker), server-b in 10.244.1.0/24 (plexus-worker2)
- PASS | An exhausted pool refuses new pods | cargo test: exhausted_pool_refuses_and_release_frees, exhausted_pool_is_reported, exhausted_pool_is_code_100 | agent answers exhausted; plugin binary prints code 100
- PASS | Same-node pods connect | scripts/e2e --fresh | client-a -> server-a on plexus-worker answered server-a
- PASS | Pods on different nodes connect | scripts/e2e --fresh | client-a on plexus-worker -> server-b on plexus-worker2 answered server-b
- PASS | The peer sees the real pod address | scripts/e2e --fresh | server-b saw 10.244.2.6, client-a's address
- PASS | Pods reach a service by name | scripts/e2e --fresh | server-b.plexus-e2e.svc.cluster.local answered server-b
- PASS | Traffic leaving the cluster is masqueraded | scripts/e2e --fresh | server outside the cluster saw 172.18.0.2, plexus-worker's address
- PASS | Deleting a pod frees its interface and address | scripts/e2e --fresh | 10.244.1.3 released and its veth removed on plexus-worker2
- PASS | Nodes become Ready after install | scripts/e2e --fresh | 3 of 3 nodes Ready
- PASS | Routes follow nodes | scripts/e2e --fresh | plexus-worker routes 10.244.0.0/24 and 10.244.1.0/24 via their nodes; own CIDR unreachable
- PASS | Stale routes are removed | scripts/e2e --fresh | a stray proto 112 route on plexus-worker was removed by the agent
- PASS | Agent restart keeps pod addresses | scripts/e2e --fresh | after restarting plexus-worker2's agent server-b kept 10.244.1.2; a new pod got 10.244.1.3
- PASS | A corrupt state file stops the agent | cargo test: corrupt_file_is_an_error, changed_cidr_with_leases_is_an_error | load fails naming the file
- PASS | Pods wait for the agent | scripts/e2e --fresh | without an agent the pod stays Pending and the node reports "the plexus agent is not available"; Running once the agent returns
- PASS | DEL is idempotent and STATUS reports ready | scripts/e2e --fresh | DEL twice for an unknown container and STATUS exit 0 on plexus-worker
- PASS | STATUS without the agent is code 50 | cargo test: status_without_agent_is_code_50 | code 50, non-zero exit
- PASS | ADD and DEL without the agent ask to retry | cargo test: add_without_agent_asks_to_retry, del_without_agent_asks_to_retry | code 11, non-zero exit
- PASS | ADD result follows the CNI format | cargo test: add_result_matches_the_cni_format | both interfaces with MACs, sandbox, 10.244.1.5/32 with gateway, default route
- PASS | The e2e test passes on a fresh cluster | scripts/e2e --fresh | All 13 checks passed, exit 0 (image sha256 b946d92c4bd5...)
- PASS | The e2e test can be repeated | scripts/e2e on the same cluster | All 13 checks passed, exit 0
