# Harden network policy

## Why

The final review of NetworkPolicy passed it with eight gaps. Two concern what the datapath
decides:

- A TCP, UDP, SCTP or ICMP packet whose transport header is cut short is still judged and
  recorded in the connection table: by ports read as zero when the header ends with the
  frame, or by the bytes after the end of the IPv4 packet, such as padding a pod chose, when
  the frame is longer than the packet. No receiver accepts such a packet, so the policy
  decides on ports that do not exist.
- An ADD without the pod's namespace and name attaches a pod no policy can select, so it
  runs unrestricted.

The others are limits the docs leave out or state too strongly (later fragments, the size of
the connection table, the number of pod interfaces per node, reused interface indexes),
endpoint slice ports without a number, and SCTP, which only unit tests cover.

## What changes

- **Cut-short transport headers are dropped.** With policy on, the programs drop a TCP, UDP,
  SCTP or ICMP packet whose header (20, 8, 12 or 8 bytes) does not fit within its IPv4 total
  length, including a first fragment too short to hold it. They count it as a drop and do not
  report it as a flow. Headers, and the packet inside an ICMP error, are read only within the
  IPv4 packet, into a buffer the programs zero themselves.
- **ADD needs the pod's name.** With policy on, the agent refuses to allocate an address for
  an ADD without `K8S_POD_NAMESPACE` and `K8S_POD_NAME`, and answers `attach` only for pods
  its caches hold.
- **Endpoint slice ports follow kube-proxy.** A slice port without a name, without a number
  or numbered 0 gives its Service port no backends, as kube-proxy ignores it.
- **SCTP is tested end to end** under policies that refuse and allow it.
- **The limits are documented**: later fragments pass unjudged; an allowed connection stays
  allowed while its connection-table entry lasts, and the table holds 65,536 per node, least
  recently used evicted first; 1,024 pod interfaces per node; interface indexes.

## Who benefits

Operators who rely on policies against pods that craft their own packets, and readers who
need the datapath's limits stated exactly.

## Out of scope

Judging later fragments (it needs reassembly state), larger maps (a new pinned layout and a
migration), IPv6, and the other items under "Out of scope" in add-network-policy.
