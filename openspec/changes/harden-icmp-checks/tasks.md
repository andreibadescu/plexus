<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: harden ICMP checks

## 1. Kernel programs

- [ ] 1.1 `datapath.bpf.c`: pass neighbour discovery untouched only with hop limit 255 and multicast listener messages only with hop limit 1; with policy on drop router advertisements and redirects from pods; count an ICMP or ICMPv6 error as related only when addressed to the quoted packet's source and the quoted header carries the error's version

## 2. Docs and checks

- [ ] 2.1 Docs: network policy, architecture (network policy, flow observer), observability, README
- [ ] 2.2 E2E: hop limits on a pod interface, router messages from a pod, errors to another peer and with the other version, both families, in the dual-stack cluster; `frames.py` frames for them

## Evidence
