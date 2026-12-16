# Design: dual-stack network policy and flows

## IPv6 maps next to the IPv4 ones

The pinned policy maps are keyed by IPv4 addresses. Rather than widen them, which would
change their layout (a new `MAPS_VERSION` directory, empty connection tables while an
upgrade swaps the programs, and replies to established connections judged again), IPv6
gets maps of its own next to them in the same `v1` directory:

| Map | Key | Value |
| --- | --- | --- |
| `ENDPOINTS6` | interface | the pod's IPv6 address |
| `IDENTITIES6` | IPv6 address | identity |
| `CIDRS6` | IPv6 prefix (LPM trie) | identity |
| `CONNTRACK6` | interface, IPv6 tuple | last seen |

`POLICY` stays shared: identities do not depend on the family, so a rule allowing
`role=client` allows both addresses of every such pod. An `ipBlock` is a prefix in the
trie of its family, so an IPv4 block never matches an IPv6 address and the other way round,
which the Kubernetes API expects, and `::/0` cannot cover IPv4 through mapped addresses.

The existing maps keep their layout, so a new agent reuses them as they are and the loader
creates the IPv6 maps on first start; established connections keep their entries during an
upgrade. An older agent ignores the IPv6 maps, which stay until policy is turned off, when
the agent removes the node's pins as before.

## Parsing IPv6

The programs read an IPv6 header, then up to six extension headers (hop-by-hop, routing,
destination options, fragment, authentication) with `bpf_skb_load_bytes`, each within the
payload length (`0` for a GSO packet above 64 KiB, which then ends with the frame). A later
fragment passes untouched, as for IPv4. A packet whose transport header is not found within
six extension headers, or does not fit within the payload, is cut: it is not observed, and
with policy on it is dropped and counted, as a cut IPv4 packet is. Hiding the ports behind
extension headers therefore never escapes the rules.

Neighbour discovery and multicast listener messages (ICMPv6 types 130 to 137 and 143)
addressed to a link-local address or a link-local multicast group pass untouched and
unobserved, as ARP does: the node never forwards them, so they cannot reach another pod,
and the pods' and the node's neighbour entries for each other are permanent, so no such
message can redirect traffic. Every other IPv6 packet is judged.

## Addresses in the programs

`struct packet` holds both addresses in 16 bytes with the family; an IPv4 address takes the
first 4. Each lookup picks the map of the packet's family. ICMPv6 errors (types 1 to 4)
quote the IPv6 header of the packet they report, and pass when that packet's connection is
known, as ICMP errors do; echo requests and replies are tracked without ports, as for IPv4.

## Source check

With policy on, `from_pod` drops an IPv6 packet whose source is not the pod's IPv6 address
in `ENDPOINTS6`. A pod with a known IPv4 address and no IPv6 address (started before its
node had an IPv6 pod CIDR) sends no IPv6 at all; a pod whose addresses are unknown is not
checked, as for IPv4. The agent writes `ENDPOINTS6` with `ENDPOINTS`, before it attaches.

## Services

With kube-proxy, `from_pod` sees the cluster IP before kube-proxy rewrites it. A Service now
has one identity per family, each allowed for a port when the rules allow every ready
backend of that family, so an IPv4 `ipBlock` that covers the IPv4 backends does not open
the IPv6 cluster IP and the other way round.

## Flows

The flow maps are not pinned, so their layout changes freely: `flow_key` and `flow_event`
carry 16-byte addresses and the family (a 64-byte event). The API's flow endpoint holds an
`IpAddr`; a CLI of an earlier version cannot read IPv6 flows, so the CLI and the agents
should be upgraded together, as for every release. ICMPv6 is a protocol of its own in the
API (`icmpv6`).

## Repairs

- RFC 2526 reserves 128 subnet anycast addresses in every subnet: the interface
  identifiers `fdff:ffff:ffff:ff80` to `fdff:ffff:ffff:ffff` where identifiers are 64 bits
  in modified EUI-64 format, and the 128 highest (`ffff:ffff:ffff:ff80` and up) otherwise.
  The pool never hands out an address whose last 64 bits fall in either range, and drops a
  saved lease holding one, like any reserved address.
- Linux disables IPv6 on a device whose MTU is below 1280. In a dual-stack cluster the agent
  stops when the Geneve or WireGuard device's MTU, the node interface's less the overhead,
  would be below 1280, naming both, so the node stays `NotReady` instead of carrying IPv4
  alone between nodes.

## The dual-stack test cluster

`plexus-dual` keeps kube-proxy until Services cover IPv6, and now runs with policy on, so
the IPv6 policy and flow checks run there. The main cluster's checks stay as they are and
prove the IPv4 path did not change.
