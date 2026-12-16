# Dual-stack pod addressing: an IPv6 address for every pod

## Why

plexus gives pods IPv4 addresses only. Clusters that need IPv6, because their clients,
upstream services or address plans are IPv6, cannot use it: a dual-stack Kubernetes cluster
assigns every node an IPv6 pod CIDR next to the IPv4 one, and expects the CNI to give every
pod an address from each. IPv6 and dual stack is the next roadmap item and the largest one.
It touches every part of plexus, so it comes in four changes, each complete and reviewed on
its own:

1. **This change**: IPv6 pod addresses, IPv6 between pods on every routing mode, IPv6
   masquerade, the CLI. Network policy and plexus' Service balancing stay IPv4, so an IPv6
   cluster CIDR requires both off (kube-proxy balances the Services).
2. Network policy and the flow observer for IPv6, in eBPF.
3. Service balancing for IPv6, in eBPF.
4. BGP for IPv6 (multiprotocol BGP, IPv6 peers, IPv6 Service addresses).

## What changes

- **`clusterCIDR` takes an IPv6 CIDR too**, comma-separated as the controller manager's
  `--cluster-cidr`: `10.244.0.0/16,fd00:10:244::/56`, in either order. IPv4 stays required;
  at most one CIDR per family. `PLEXUS_CLUSTER_CIDR` reads the same.
- **Every pod gets an IPv6 address** from its node's IPv6 pod CIDR (the node's
  `spec.podCIDRs`), next to its IPv4 address, both from one request to the agent and saved
  together in its state file. The pod's `eth0` holds it as a /128 with a default route via
  the link-local gateway `fe80::1`, answered, as for IPv4, by a permanent neighbour entry
  pointing at the host side of the veth; the host routes the /128 into the veth. The agent
  waits for the node's IPv6 pod CIDR as it waits for the IPv4 one.
- **IPv6 between pods on every routing mode.** Natively, each node routes every other
  node's IPv6 pod CIDR via that node's IPv6 `InternalIP`. With Geneve, the IPv6 routes go
  into the same overlay device, with the node's IPv4 address as tunnel destination. With
  WireGuard, the IPv6 pod CIDRs join each peer's allowed IPs. The node's own IPv6 pod CIDR
  is unreachable outside its pods, as the IPv4 one is.
- **IPv6 masquerade**: pod traffic leaving the IPv6 cluster CIDR leaves with the node's IPv6
  address, with `masquerade` (on by default).
- **Refused combinations**: an IPv6 cluster CIDR with `policy.enabled` or
  `services.enabled` stops the agent with a message naming the setting, since policies and
  plexus' Services would not cover IPv6 traffic; an MTU below 1280, which IPv6 cannot use,
  too. BGP announces only the IPv4 prefixes for now.
- **The CLI** shows both pod CIDRs per node in `plexus status`, both addresses per pod in
  `plexus endpoints`, and the IPv6 routes in `plexus routes`.
- **E2E**: after the existing checks, `scripts/e2e` runs dual-stack checks in a second,
  two-node dual-stack kind cluster with kube-proxy: both addresses per pod, IPv6 between
  pods on one node and across nodes natively, over Geneve on a network that drops pod
  addresses, and in WireGuard with nothing readable on the wire; an IPv6 Service by name;
  IPv6 masquerade; addresses kept across an agent restart and freed with the pod; the CLI.

## Who benefits

Operators who run dual-stack clusters, or plan to, and want plexus to address and connect
their pods over both families, on any of its routing modes.

## Out of scope

IPv6 network policy, flows, Service balancing and BGP (the next three changes);
IPv6-only clusters, which also need IPv6 between the nodes for Geneve, WireGuard and BGP;
IPv6 pod CIDRs announced over BGP; changing a running cluster from single to dual stack in
place (pods started before keep their IPv4 address alone until they are recreated, as
Kubernetes requires).
