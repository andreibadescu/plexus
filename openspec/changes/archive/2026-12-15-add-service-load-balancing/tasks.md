<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add Service load balancing in eBPF

## 1. Kernel programs

- [x] 1.1 `bpf/services.bpf.c`: frontend and backend maps, `connect4`, `sendmsg4`, `recvmsg4`, `getpeername4` with reverse and sticky maps, refusal without backends; `from_network` and `to_network` with `NAT_FWD`, `NAT_REV`, checksum updates and the masquerade mark; built by `build.rs`
- [x] 1.2 `datapath.bpf.c`: read the ports of the packet an ICMP error reports only within its own total length

## 2. Agent

- [x] 2.1 `services.rs`: frontends and backends from Services, endpoint slices, the node's name and addresses; backend sets shared by content; gap-free change order; unit tests
- [x] 2.2 `balancer.rs`: load against pinned maps, pin cgroup and interface links and replace their programs atomically, remove pins when off, write changes, read the maps back, flush flows to removed backends
- [x] 2.3 `PLEXUS_SERVICES` setting; caches for Services and endpoint slices without policy; the balancer task with its settle delay and resync; STATUS waits for Services; masquerade rule for marked packets; metrics; unit tests

## 3. Distribution, docs and checks

- [x] 3.1 Chart: `services.enabled`, `apiServer.host` and `apiServer.port` with schema, the cgroup mount, RBAC without policy; manifest rendered again; docs/configuration
- [x] 3.2 Docs: architecture, installation without kube-proxy, network policy, observability, troubleshooting, README
- [x] 3.3 Test cluster without kube-proxy; E2E: spreading, UDP replies, the node, hairpin, refusals, backend changes, traffic policies, NodePorts, external IPs, agents away, turning it off

## Evidence

- PASS | Pods reach Services without kube-proxy | scripts/e2e --fresh on 62e9558 (kind v1.37.0, Linux 6.8, 64 of 64 checks) | no kube-proxy DaemonSet and no KUBE-SVC rules on plexus-worker, agents reached the API server at plexus-control-plane, 3 of 3 nodes Ready; client-a resolved server-b.plexus-e2e through the DNS cluster IP 10.96.0.10 and server-b answered
- PASS | Connections are spread over the ready backends | scripts/e2e --fresh on 62e9558 | 20 connections from client-a (plexus-worker) to web's cluster IP 10.96.245.134:80 were answered by web-1 11 times and web-2 9 times
- PASS | Replies come from the Service address | scripts/e2e --fresh on 62e9558 | an unconnected UDP socket in client-a's namespace and plexus-worker's cgroup sent to 10.96.245.134:81 and got its reply from 10.96.245.134:81
- PASS | The node reaches Services | scripts/e2e --fresh on 62e9558 | curl in plexus-worker's own network namespace to 10.96.245.134:80 was answered by web-2
- PASS | A pod reaches itself through its Service | scripts/e2e --fresh on 62e9558 | server-b, the only backend of server-b.plexus-e2e, got 'server-b' through the Service
- PASS | A Service without backends refuses connections | scripts/e2e --fresh on 62e9558 | client-a -> empty (10.96.39.73:80): "Connection refused" after 38 ms, kubectl exec included
- PASS | Backends follow their pods | scripts/e2e --fresh on 62e9558 | web-2 deleted: 10 of 10 following connections from client-a to 10.96.245.134 were answered by web-1
- PASS | A local internal traffic policy uses only the node's backends | scripts/e2e --fresh on 62e9558 | solo-internal (10.96.8.65:8080), its only backend on plexus-worker2: client-b on plexus-worker2 got server-b; client-a on plexus-worker got "Connection refused"
- PASS | Backends are chosen as kube-proxy chooses them | cargo test on 62e9558: backends_are_chosen_as_kube_proxy_chooses_them, services_convert | frontends for the cluster IP, the NodePort on both node addresses (local and external scope), external and load-balancer IPs; none for cluster IPs from outside, headless, ExternalName, IPv6, SCTP ports, ipMode Proxy or loadBalancerSourceRanges; backends are the ready endpoints, the serving terminating one when none is ready, only the node's own for local policies, none (refused) without a local one
- PASS | Backend changes never leave a gap | cargo test on 62e9558: backend_changes_never_leave_a_gap | after every single change every frontend points at a complete set; backend sets are written before frontends point at them, removals come last; equal backends share a set, set numbers are never reused, an unchanged state writes nothing and a set with a missing slot is rewritten
- PASS | NodePorts answer from outside the cluster | scripts/e2e --fresh on 62e9558 | from the test VM (172.18.0.1), solo's NodePort 30082 on plexus-worker2, server-b's node, answered and server-b saw 172.18.0.1; on plexus-worker it answered too and server-b saw 172.18.0.2, plexus-worker's address
- PASS | A local external traffic policy keeps the client's address | scripts/e2e --fresh on 62e9558 | solo-local's NodePort 30083 from the test VM: on plexus-worker2 server-b saw 172.18.0.1, the VM's own address; on plexus-worker, without a backend, no answer
- PASS | External IPs are served | scripts/e2e --fresh on 62e9558 | the test VM routed solo's external IP 198.51.100.80 via plexus-worker; 198.51.100.80:8080 was answered by server-b on plexus-worker2
- PASS | Services keep working while the agent is away | scripts/e2e --fresh on 62e9558 | no agent on any node: client-a -> server-b's cluster IP 10.96.57.147:8080 answered server-b; the test VM -> 172.18.0.2:30082 answered server-b
- PASS | Turning Service load balancing off removes it | scripts/e2e --fresh on 62e9558 | agents started with services.enabled=false removed /sys/fs/bpf/plexus/plexus-worker/services and client-a -> server-b's cluster IP 10.96.57.147:8080 got no answer; with it back on server-b answered
- PASS | Service load balancing is off by default | cargo test on 62e9558: defaults_fill_optional_settings, settings_can_be_changed, invalid_settings_are_errors | only NODE_NAME and the cluster CIDR set: kube-proxy balances; PLEXUS_SERVICES=true: plexus; PLEXUS_SERVICES=maybe: error naming PLEXUS_SERVICES; the default manifest sets PLEXUS_SERVICES "false"
- PASS | Agents reach the API server without kube-proxy | scripts/manifest --stdout on 62e9558 with services.enabled=true, apiServer.host=plexus-control-plane, apiServer.port=6443; scripts/e2e --fresh installs that rendering | PLEXUS_SERVICES "true", KUBERNETES_SERVICE_HOST "plexus-control-plane", KUBERNETES_SERVICE_PORT "6443", /sys/fs/cgroup mounted read-only at /host/sys/fs/cgroup; with policy.enabled=false the ClusterRole still lists and watches services and endpointslices; the e2e agents reached the API server at plexus-control-plane
- PASS | Egress through a Service follows its backends | scripts/e2e --fresh on 62e9558 | client-a allowed egress to DNS and server-b's pods: server-b.plexus-e2e:8080 answered by name; server-a.plexus-e2e:8080 and 10.244.1.5:8080 got no answer
- PASS | Service backends decide the verdict | cargo test on 62e9558: service_backends_decide_the_verdict | egress allowed to app=web on TCP 8080: the Service with every backend allowed passes, one backend outside the rule is refused, the pod as its own only backend passes, no backends and a port the rule does not allow are refused
- PASS | STATUS waits for the Service maps | cargo test on 62e9558: status_waits_for_the_service_maps; scripts/e2e --fresh on 62e9558 | before the maps are written STATUS answers Unavailable with "Services are not in place yet", after it answers Ready; in the e2e 3 of 3 nodes became Ready with services.enabled
- PASS | Service metrics are exposed | scripts/e2e --fresh on 62e9558; cargo test: metrics_render_with_the_plexus_prefix | plexus-worker /metrics: 22 frontends, 11 backend entries, 12 ok syncs; the unit test renders plexus_service_frontends, plexus_service_backends and plexus_service_syncs_total{result="ok"}
- PASS | Nodes wait for a CNI | scripts/cluster up on 62e9558 in a new test VM | plexus-control-plane 10.244.0.0/24, plexus-worker 10.244.2.0/24 and plexus-worker2 10.244.1.0/24 all NotReady with "cni plugin not initialized"; no DaemonSet and no kube-proxy pod in kube-system
- PASS | Repeating up is harmless | scripts/cluster up again on 62e9558 | printed "Cluster plexus already exists." and the node list; node names, creation times and UIDs unchanged
