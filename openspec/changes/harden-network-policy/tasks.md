<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: harden network policy

## 1. Kernel programs

- [ ] 1.1 `datapath.bpf.c`: read transport headers only within the IPv4 total length, into a zeroed buffer, checking every load; mark cut-short TCP, UDP, SCTP and ICMP headers, drop them when enforcing and skip them in the observer; bound the packet inside an ICMP error the same way

## 2. Agent

- [ ] 2.1 `server.rs`: with policy on, refuse `allocate` without the pod's namespace and name; `controller.rs`: answer `attach` only for pods the caches hold; unit test
- [ ] 2.2 `policy.rs`: endpoint slice ports without a name, without a number or numbered 0 give no backends; unit test

## 3. Docs and checks

- [ ] 3.1 Docs: network-policy limits (cut-short headers, fragments, the connection table, pod interfaces per node, interface indexes, endpoint slice ports), architecture, troubleshooting, README
- [ ] 3.2 E2E: cut-short frames and fragments on a pod interface, SCTP under policies, ADD without the pod's name

## Evidence
