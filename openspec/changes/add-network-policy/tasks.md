<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add NetworkPolicy in eBPF

## 1. Protocol and settings

- [x] 1.1 `plexus-api`: `Request::Attach`, `Response::Attached`, `ErrorKind::Unavailable`, `Verdict::Dropped`; wire-format tests
- [x] 1.2 `PLEXUS_POLICY` setting, chart value `policy.enabled` with its schema, docs/configuration; tests

## 2. Kernel programs

- [x] 2.1 `bpf/datapath.bpf.c` (from `flow.bpf.c`): one parse per packet, policy maps, conntrack, ICMP errors, source check, drop counters, verdict in events; load-time globals for observing and enforcing

## 3. Agent

- [x] 3.1 `policy.rs`: selectors, identities, address-block prefixes, port blocks, Service backends and the desired map state; unit tests
- [x] 3.2 `datapath.rs`: with policy on, load against pinned maps and pin links, replacing their programs atomically; with policy off, remove old pins; map writes in gap-free order; unit test for the write order
- [x] 3.3 Watches for pods, namespaces, policies, Services and endpoint slices; recompute at most every 200 ms and at each resync; the `attach` request; failing closed; policy metrics
- [x] 3.4 Flows with verdicts; drop counters read into the metrics

## 4. Plugin and CLI

- [x] 4.1 `plexus-cni` ADD sends `attach` after wiring and undoes the wiring when refused; `Unavailable` maps to code 11
- [x] 4.2 `plexus observe`: `VERDICT` column and `--verdict`; tests

## 5. Distribution, docs and checks

- [x] 5.1 Chart: RBAC for pods, namespaces, network policies, Services and endpoint slices; the `/sys/fs/bpf` mount; manifest rendered again; kind configurations mount the host's BPF file system
- [x] 5.2 Docs: network-policy.md, architecture, observability, CLI, configuration, installation, troubleshooting, README
- [x] 5.3 E2E: policies, Services, replies and ICMP errors, spoofed sources, new pods, agents away and without `BPF`, policy off; `frames.py` modes for a pod's namespace

## Evidence

- PASS | Pods no policy selects accept every connection | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | deny-all ingress on server-a; client-a -> server-b (no policy selects it) answered server-b
- PASS | A default-deny policy refuses new connections | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | deny-all ingress on server-a: client-a's request to 10.244.1.2:8080 got no answer in 3 s
- PASS | The pod's node can always reach it | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | under deny-all, plexus-worker itself got 'server-a' from server-a
- PASS | Ingress is allowed by pod and namespace labels | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | from role=client in namespaces labelled team=e2e: client-a answered; client-b (no role) and plexus-e2e-other/outsider (role=client, namespace unlabelled) got no answer
- PASS | Named ports and protocols are honoured | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | only TCP port named http: client-a reached TCP 8080; UDP 8081 timed out, though it answered before the policy
- PASS | Port ranges are honoured | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | TCP 8000-8100: client-a reached 8080; TCP 8081-8100: no answer
- PASS | Address blocks with exceptions are honoured | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | client-a egress to 10.244.0.0/16 except 10.244.1.2/32: server-b answered, server-a did not
- PASS | Egress through a Service follows its backends | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | client-a egress to DNS pods on 53 and server-b's pods on TCP 8080: server-b.plexus-e2e:8080 answered by name; server-a.plexus-e2e:8080 and 10.244.1.2:8080 got no answer
- PASS | Service backends decide the verdict | cargo test: service_backends_decide_the_verdict | every backend allowed: allowed; one refused, no backends or a port the rule lacks: refused; the pod itself as backend: allowed
- PASS | Replies to allowed connections pass | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | server-a allows ingress from client-a and no egress at all: client-a's request got 'server-a'
- PASS | Errors about allowed connections pass | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | client-a allows no ingress: its UDP datagram to server-b 10.244.2.2:9 came back refused by the ICMP port-unreachable error
- PASS | A new pod is isolated before it starts | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | agnhost connect 10.244.2.2:8080 as the first action: the pod under egress deny-all Failed (TIMEOUT), the same pod unlabelled Succeeded
- PASS | Policy holds while the agent is away | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | no agent on any node: client-a -> server-a still refused by the pinned programs, client-a -> server-b answered
- PASS | An agent that cannot enforce policy keeps its node NotReady | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | without BPF, policy on: 0 of 3 nodes Ready, 0 agents ready (network policies cannot be enforced on this node); client-a -> server-a still refused, -> server-b answered
- PASS | Turning policy off removes enforcement | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | agents started with policy.enabled=false removed the pinned datapath: client-a -> server-a answered despite deny-server-a; with policy back on it was refused again
- PASS | A pod cannot send with another pod's address | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | a SYN with source 10.244.2.2:40100 (server-b) sent from client-a's eth0 showed as egress dropped on plexus-worker
- PASS | A policy update never refuses what both states allow | cargo test: a_policy_update_never_refuses_what_both_states_allow | changes come as rules and prefixes added, then identities and endpoints set, then removals; a shared rule is never removed
- PASS | Selectors follow Kubernetes rules | cargo test: selectors_follow_kubernetes_rules | empty, matchLabels, In, NotIn, Exists, DoesNotExist and combined selectors select as Kubernetes does; invalid operators and empty In match nothing
- PASS | Pods with the same labels share an identity | cargo test: pods_with_the_same_labels_share_an_identity | two pods with equal labels share a number, a third differs; after its labels change its old number is never handed out again; a new agent numbers above 900 from 901
- PASS | A connection between pods on different nodes is observed on both nodes | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | plexus-e2e/client-a:36988 -> plexus-e2e/server-b:8080: SYN egress on plexus-worker and ingress on plexus-worker2, verdict forwarded
- PASS | The end of a connection is reported | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | client-a:36988 -> server-b:8080 on plexus-worker: FIN,ACK (5 packets, 437 bytes)
- PASS | Pods connect while observed | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | every pod interface observed on all 3 nodes while same-node, cross-node, service and egress checks passed with policy enforcement on
- PASS | Dropped connections show in flows | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | plexus observe --verdict dropped: plexus-worker ingress plexus-e2e/client-a:44122 -> plexus-e2e/server-a:8080 dropped SYN
- PASS | A restarted agent observes existing pods | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | after restarting plexus-worker2's agent (pinned links given its programs) it observed all 3 pod interfaces again and a new connection to server-b
- PASS | An observer that cannot load leaves pod networking working | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | without BPF and with policy off: nodes Ready, client-a -> server-b answered; plexus observe exit 1 with 3 nodes unavailable (failed to create map CONNTRACK)
- PASS | A turned-off observer says so | cargo test: a_turned_off_observer_says_so | one error line "the flow observer is off (flows.enabled=false)", then the stream ends
- PASS | Following shows new flows | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | plexus observe --follow printed client-a -> server-a:8080 SYN on plexus-worker while running
- PASS | Filters select flows | cargo test: filters_select_flows_by_pod_protocol_port_and_verdict | namespace, pod at either end, protocol, port and verdict each narrow the sample flows as expected
- PASS | NetworkPolicy is enforced by default | cargo test: defaults_fill_optional_settings, settings_can_be_changed, invalid_settings_are_errors | on by default, PLEXUS_POLICY=false turns it off, PLEXUS_POLICY=maybe fails naming the variable
- PASS | Policy metrics are exposed | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8) | plexus-worker /metrics: 28 ok syncs, 1 pod isolated for ingress, 1 rule, ingress drops 3 -> 11
- PASS | ADD fails until the datapath is attached | scripts/e2e --fresh on a0144d8, docs-only changes uncommitted (kind, Linux 6.8); cargo test: an_agent_that_cannot_attach_yet_asks_to_retry | ADD for plexus-e2e/ghost, unknown to the API: CNI error 11 after the agent's 10 s wait, no lease or interface left on plexus-worker
