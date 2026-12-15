# Design: harden network policy

## Cut-short transport headers

`parse` copies the transport header with `bpf_skb_load_bytes` and ignored its result for UDP,
SCTP and ICMP, and for the second, 4-byte attempt for TCP. The helper zeroes its buffer when
it fails (`err_clear` in `bpf_skb_load_bytes`, net/core/filter.c, long before Linux 6.6), as
the old comment said, so such a packet was judged as ports 0, not random bytes. Two gaps
remain:

- Port 0 matches every rule that allows all ports of a protocol, and the connection table
  records a tuple that no receiver accepts.
- The helper reads the frame, not the IPv4 packet. A frame can be longer than its packet:
  Ethernet padding, or bytes a pod with `CAP_NET_RAW` appends. A UDP packet whose total
  length ends after 2 bytes of its header is then judged by ports read from those bytes.
  The node's IP stack trims the frame to the packet before it routes it, so the receiver
  gets a datagram with a cut-short header, and drops it.

The programs now compute the end of the IPv4 packet, the Ethernet header plus the total
length, and require the protocol's minimum header within it: TCP 20 bytes, UDP 8, SCTP 12,
ICMP 8. A GSO packet above 64 KiB (BIG TCP) has a total length of 0 and ends with the frame.
The buffer is zeroed in the program, the result of every load is checked, and the packet
inside an ICMP error must lie within the packet too.

A packet that fails the check is marked `cut`. With policy on it is dropped whatever the
pod's isolation and counted in `DROPS`, so it shows in `plexus_policy_drops_total`. It
never reaches the policy lookups, the connection table or the flow table. Passing it for pods
no policy selects was the alternative. Receivers discard such packets, so dropping them takes
nothing from a pod. A pod isolated for egress could otherwise still send a few bytes beyond
its rules, and the node routes them because it does not check transport headers. With policy
off the programs only observe: the packet passes and is not reported.

The same check covers a first fragment too short to hold its transport header, a classic way
to hide the TCP flags or ports from a filter (RFC 1858). At the IPv4 minimum MTU of 68 bytes
a first fragment without IP options still holds 48 bytes of its payload, so only crafted
fragments fall short.

TCP segments with all 20 bytes but a data offset below 5 keep their existing handling: judged
by their ports, not observed.

## Pods without names

containerd and CRI-O pass `K8S_POD_NAMESPACE` and `K8S_POD_NAME` in `CNI_ARGS` for every
pod. Without them the agent cannot find the pod's labels, so no policy can select it.
`answer_pending` accepted such an `attach` at once. Now, with policy on, the agent refuses
the `allocate` request that starts ADD, before any interface exists, with an `invalid` error
naming the missing arguments; the plugin reports CNI error 102 and the runtime does not start
the pod. `answer_pending` also stops accepting leases without a name, so an `attach` for one,
such as a lease made while policy was off, waits for its deadline and is refused.

## Endpoint slice ports

kube-proxy ignores an endpoint slice port that has no name or whose number is missing or 0
(`endpointInfoByServicePort`, pkg/proxy/endpointslicecache.go). plexus treated a missing name
as the empty name. It now skips all three, so a Service port's backends are exactly the ones
kube-proxy can choose. A port without backends is refused, as before, and kube-proxy has no
backend for it either.

## SCTP

The servers in the end-to-end test also listen on SCTP port 8082 (`agnhost netexec
--sctp-port`), and clients connect with `agnhost connect --protocol=sctp`. The kernel loads
the `sctp` module when the server opens its socket. The test checks the association first
without a policy, so a kernel without SCTP fails at a check that says so.

## Limits, documented

- **Later fragments** carry no ports. The programs pass them and judge a fragmented packet by
  its first fragment, without which the receiver cannot reassemble it.
- **The connection table** is an LRU hash of 65,536 entries per node, shared by every pod
  interface. An entry lasts while packets keep coming (6 hours of silence for TCP, 2 minutes
  otherwise) unless newer entries push it out. A connection whose entry is gone is judged
  again at its next packet, under the policies then in force.
- **Pod interfaces**: `ENDPOINTS` holds 1,024 per node, far above the kubelet's default of
  110 pods. An interface without an entry has all its traffic dropped, and the sync reports
  an error.
- **Interface indexes** key the rules, the connection table and the flows. The kernel hands
  them out cyclically per network namespace, so an index returns only after about two billion
  new interfaces. The agent writes a new interface's entries before its pod starts, so only a
  connection-table entry could outlive its interface, until it expires.

## Recovery

No key or value layout changes, so the pinned maps stay at `v1` and a new agent replaces the
programs atomically as before. Rolling back restores the old programs on the same maps.
