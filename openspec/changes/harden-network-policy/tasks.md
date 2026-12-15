<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: harden network policy

## 1. Kernel programs

- [x] 1.1 `datapath.bpf.c`: read transport headers only within the IPv4 total length, into a zeroed buffer, checking every load; mark cut-short TCP, UDP, SCTP and ICMP headers, drop them when enforcing and skip them in the observer; bound the packet inside an ICMP error the same way

## 2. Agent

- [x] 2.1 `server.rs`: with policy on, refuse `allocate` without the pod's namespace and name; `controller.rs`: answer `attach` only for pods the caches hold; unit test
- [x] 2.2 `policy.rs`: endpoint slice ports without a name, without a number or numbered 0 give no backends; unit test

## 3. Docs and checks

- [x] 3.1 Docs: network-policy limits (cut-short headers, fragments, the connection table, pod interfaces per node, interface indexes, endpoint slice ports), architecture, troubleshooting, README
- [x] 3.2 E2E: cut-short frames and fragments on a pod interface, SCTP under policies, ADD without the pod's name

## Evidence

- PASS | A cut-short transport header is dropped | scripts/e2e --fresh on 248f6cc (kind, Linux 6.8), frames.py on client-a's veth | no policy on client-a: the UDP packet ending 2 bytes into its header with the rest of a header after it (192.0.2.1:40004) and the TCP first fragment with 8 header bytes (:40005) failed to send with ENOBUFS, raised plexus-worker's ingress drops 0 -> 2 and showed no flow; the later fragment (:40006) was sent and not counted
- PASS | ADD without the pod's name is refused | scripts/e2e --fresh on 248f6cc; cargo test: an_add_without_the_pods_name_is_refused_with_policy_on | ADD without CNI_ARGS, policy on: CNI error 102 (network policy is on, and CNI_ARGS lacks K8S_POD_NAMESPACE or K8S_POD_NAME to find the pod's policies), no lease or interface left on plexus-worker; the unit test refuses allocate without the namespace, the name or both with policy on and allocates without them with policy off
- PASS | SCTP ports are honoured | scripts/e2e --fresh on 248f6cc | client-a associated with server-a's SCTP 8082 without a policy; under the TCP http-only rule the association failed; under an SCTP 8082-only rule it associated and TCP 8080 got no answer
- PASS | Endpoint slice ports without a number give no backends | cargo test: endpoint_slice_ports_without_a_number_give_no_backends | slice ports without a number, numbered 0 or without a name give no backends, a usable slice next to them gives its own; a client allowed egress to every pod reaches the backend's address but neither Service port
