# Design: dual-stack pod addressing

## One lease, two addresses

A lease stays one per attachment and gains an optional IPv6 address (`ip6`). The pool
hands out both in one step: the IPv4 address, then the IPv6 one, and gives the IPv4 address
back if the IPv6 range is exhausted, so a pod never holds half a lease. Keeping one record
per attachment keeps the agent's single lock, its atomic save and the plugin's single
request as they are, and every reader of the leases (the datapath, the CLI) still finds a
pod by its attachment.

The IPv6 range is the node's IPv6 pod CIDR, usually a /64. The network address (the
subnet-router anycast address) and the first host are never handed out; the first host is
the overlay and WireGuard devices' IPv6 address, as the first IPv4 host is theirs. The
search continues after the last address handed out, as for IPv4, so a freed address is not
reused straight away; with a /64 that means never in practice.

## State file and compatibility

The state file gains `pod_cidr6` next to `pod_cidr` and `ip6` in each lease, both left out
when absent. An older file loads as before. An older agent reading a newer file ignores the
new fields and keeps the IPv4 leases, so a rollback keeps every pod's IPv4 address. The same
trust rules apply per family: a saved lease whose IPv6 address lies outside the node's IPv6
pod CIDR, is reserved or is held twice is dropped and logged; a node whose IPv6 pod CIDR
changed while leases hold addresses from the old one stops the agent with the file named,
like an IPv4 change. A node that gains an IPv6 pod CIDR (the cluster turned dual stack)
keeps its IPv4 leases; new pods get both families.

The plugin protocol and the inventory gain optional fields (`ip6`, `gateway6`,
`pod_cidr6`), and the route list holds both families: an IPv4 route serializes as before, so
the CLI and older agents read each other.

## Pod wiring

The pod's `eth0` gets the IPv6 address as a /128 with duplicate address detection off (the
agent alone hands it out), a default route via `fe80::1` and a permanent neighbour entry for
`fe80::1` with the host side's MAC, exactly as for IPv4's `169.254.1.1`. The host routes the
/128 into the veth (protocol 113) and holds a permanent neighbour entry for the pod's
address with the pod side's MAC, so neither side waits for neighbour discovery or for the
host side's link-local address to finish its detection. No address is added on the host
side.

IPv6 forwarding (`net.ipv6.conf.all.forwarding`) must be on, as dual-stack Kubernetes
requires; the agent warns when it is off, as it does for IPv4. Turning it on is left to the
node's configuration because it changes how the node treats router advertisements.

## Routes between nodes

Routes become per family. Natively, each other node's IPv6 pod CIDR goes via its IPv6
`InternalIP`; a node without one, or without an IPv6 pod CIDR, is skipped until it has
both, and logged. With Geneve the device carries IPv6 too (it inherits the inner protocol),
so the IPv6 route takes the same tunnel destination, the node's IPv4 address, and the device
holds the first host of the node's IPv6 pod CIDR as its IPv6 source. The overhead is
unchanged because the outer header stays IPv4. With WireGuard, each peer's allowed IPs
gain its IPv6 pod CIDR and the device the first IPv6 host; WireGuard's per-peer source
check now covers IPv6 too. The node's own IPv6 pod CIDR gets an `unreachable` route.

## Masquerade

The `ip6 plexus` table gains a postrouting chain masquerading pod traffic from the IPv6
cluster CIDR to anything outside it, next to the Geneve input filter it already holds.

## Why policy and Services must be off

The eBPF programs pass IPv6 untouched today. With pods holding IPv6 addresses, a network
policy would hold for IPv4 and not for IPv6, and plexus' Service balancing would leave IPv6
cluster IPs unserved. Refusing these settings with an IPv6 cluster CIDR keeps every promise
plexus makes true until the next two changes extend the programs; kube-proxy balances both
families meanwhile. The flow observer stays available and shows IPv4 flows only, which the
docs say.

## The dual-stack test cluster

Policy and plexus' Services are on in the main e2e cluster, so the dual-stack checks run in
a second kind cluster, `plexus-dual`: two nodes, dual stack, kube-proxy in iptables mode,
created once the main checks pass and deleted after its own, while the main cluster stays
for the next run. Two nodes are enough for every cross-node check and keep the test VM
within its 6 GiB. Once policy and Services cover IPv6, the main cluster becomes dual stack
and this one goes.
