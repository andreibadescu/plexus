# Dual-stack network policy and flows: policies, source checks and flows for IPv6

## Why

Dual-stack clusters give every pod an IPv6 address next to its IPv4 one, but plexus'
eBPF programs pass IPv6 untouched. An agent with an IPv6 cluster CIDR therefore refuses
`policy.enabled`, since a policy would hold for IPv4 and not for IPv6, and `plexus observe`
shows IPv4 flows only. Operators of dual-stack clusters must choose between IPv6 and
network policy. This is the second of the four dual-stack changes planned in
`dual-stack-pod-addressing`; Services (3) and BGP (4) stay IPv4 for now.

## What changes

- **Network policy over IPv6.** The datapath reads IPv6 packets through their extension
  headers, judges them by the same rules as IPv4, keeps their connections and lets replies
  and ICMPv6 errors about allowed connections through. Pods are matched by both of their
  addresses; an `ipBlock` matches addresses of its own family only; a Service's IPv6 cluster
  IP is allowed when the rules allow every ready IPv6 backend of the port, as kube-proxy
  balances IPv6 Services in a dual-stack cluster. The node's IPv6 addresses are the node.
- **Pods keep their own IPv6 address.** With policy on, a pod's IPv6 packets with another
  source are dropped, and IPv6 from a pod without an IPv6 address too. Neighbour discovery
  and multicast listener messages addressed within the link pass, as ARP does.
- **Cut-short IPv6 headers** are dropped like IPv4 ones: a transport header beyond the IPv6
  payload length, or not found within six extension headers. Later fragments pass, as for
  IPv4.
- **Flows over IPv6.** The flow observer reports IPv6 flows with the same events and
  verdicts; `plexus observe` shows IPv6 addresses in brackets with their port, names ICMPv6
  messages and filters them with `--protocol icmpv6`.
- **Policy with an IPv6 cluster CIDR.** The agent no longer refuses `policy.enabled` with an
  IPv6 cluster CIDR, and the chart's schema no longer requires `policy.enabled=false` there.
  `services.enabled` stays refused.
- **Repairs to dual-stack addressing.** The IPv6 range never hands out the reserved subnet
  anycast addresses at the top of each /64 (RFC 2526), and a dual-stack agent stops with a
  message naming both MTUs when its Geneve or WireGuard device would get an MTU below 1280,
  which IPv6 needs. The security notes say when the source check applies.
- **E2E**: the `plexus-dual` cluster runs with policy on and adds IPv6 checks: deny-all,
  labels across nodes, IPv6 address blocks, egress through an IPv6 Service, replies and
  ICMPv6 errors, spoofed IPv6 sources, cut-short and hidden transport headers, flows on both
  nodes, policy while the agent is away, and an overlay MTU too small for IPv6.

## Who benefits

Operators of dual-stack clusters, who get network policy and flow visibility for both
families on any routing mode, without turning policy off.

## Out of scope

Service balancing over IPv6 and IPv6 BGP (the next two changes, so the `plexus-dual`
cluster keeps kube-proxy); IPv6-only clusters; policies for host-network pods; ICMPv6 rules
by type.
