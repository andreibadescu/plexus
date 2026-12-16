<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: harden ICMP checks

## 1. Kernel programs

- [x] 1.1 `datapath.bpf.c`: pass neighbour discovery untouched only with hop limit 255 and multicast listener messages only with hop limit 1; with policy on drop router advertisements and redirects from pods; count an ICMP or ICMPv6 error as related only when addressed to the quoted packet's source and the quoted header carries the error's version

## 2. Docs and checks

- [x] 2.1 Docs: network policy, architecture (network policy, flow observer), observability, README
- [x] 2.2 E2E: hop limits on a pod interface, router messages from a pod, errors to another peer and with the other version, both families, in the dual-stack cluster; `frames.py` frames for them

## Evidence

- PASS | Replies to allowed connections pass | scripts/e2e --fresh in new kind clusters on 3b45c57 (kind node v1.37.0, 105 of 105 main and 25 of 25 dual-stack checks) | server-a allows ingress from client-a and no egress: client-a's request got 'server-a'
- PASS | Errors about allowed connections pass | scripts/e2e --fresh in new kind clusters on 3b45c57 (kind node v1.37.0, 105 of 105 main and 25 of 25 dual-stack checks) | client-a allows no ingress: its UDP datagram to 10.244.1.5:9 came back refused by server-b's ICMP port-unreachable, an error addressed to the source of the datagram it quotes
- PASS | Errors reach only the source of the packet they quote | scripts/e2e --fresh in new kind clusters on 3b45c57 (kind node v1.37.0, 105 of 105 main and 25 of 25 dual-stack checks) | client-a allows egress to server-b only, after UDP datagrams to 10.244.1.2:40320 and [fd00:10:244:1::2]:40321, its port-unreachable errors quoting server-b's answer, in plexus observe on plexus-dual-control-plane: 10.244.0.6 -> 10.244.0.5 (server-a) dropped, 10.244.0.6 -> 10.244.1.2 (server-b) forwarded, fd00:10:244::6 -> fd00:10:244::5 dropped, fd00:10:244::6 -> fd00:10:244:1::2 forwarded
- PASS | Errors quoting another IP version are judged as new packets | scripts/e2e --fresh in new kind clusters on 3b45c57 (kind node v1.37.0, 105 of 105 main and 25 of 25 dual-stack checks) | client-a allows no ingress: on plxbf5bde206716 (plexus-dual-control-plane) ICMP and ICMPv6 port-unreachable errors from 192.0.2.1 and 2001:db8::1 quoting its datagrams to server-b were sent; the same quoting them with version 6 in the IPv4 header or 4 in the IPv6 header, and those quoting server-b's answer to it, failed to send (ENOBUFS): 011 for each family
- PASS | A pod cannot send with another pod's address | scripts/e2e --fresh in new kind clusters on 3b45c57 (kind node v1.37.0, 105 of 105 main and 25 of 25 dual-stack checks) | a SYN with source 10.244.1.5:40100 sent from client-a's eth0: plexus-worker egress plexus-e2e/server-b:40100 -> plexus-e2e/server-a:8080 dropped
- PASS | A pod cannot send with another pod's IPv6 address | scripts/e2e --fresh in new kind clusters on 3b45c57 (kind node v1.37.0, 105 of 105 main and 25 of 25 dual-stack checks) | a SYN with source [fd00:10:244:1::2]:40110 sent from client-a's eth0: plexus-dual-control-plane egress plexus-e2e/server-b:40110 -> plexus-e2e/server-a:8080 dropped
- PASS | Neighbour discovery passes only with its hop limit | scripts/e2e --fresh in new kind clusters on 3b45c57 (kind node v1.37.0, 105 of 105 main and 25 of 25 dual-stack checks) | client-a allows no ingress: on plxbf5bde206716 (plexus-dual-control-plane) a neighbour solicitation to ff02::1:ff00:2 with hop limit 255 and an MLDv2 report to ff02::16 with hop limit 1 were sent; the same with hop limit 64 failed to send (ENOBUFS), ingress drops 3 -> 5
- PASS | A pod cannot send router advertisements or redirects | scripts/e2e --fresh in new kind clusters on 3b45c57 (kind node v1.37.0, 105 of 105 main and 25 of 25 dual-stack checks) | no policy isolates client-a: its router advertisement to ff02::1 and redirect to fe80::1 from its own fd00:10:244::6 with hop limit 255 raised egress drops on plexus-dual-control-plane 18 -> 20; plexus observe: fd00:10:244::6 -> ff02::1 dropped type 134, fd00:10:244::6 -> fe80::1 dropped type 137
