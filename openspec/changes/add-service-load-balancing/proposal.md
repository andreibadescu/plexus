# Add Service load balancing in eBPF

## Why

Services in a plexus cluster still need kube-proxy: thousands of iptables rules on every
node, rewritten on every endpoint change, and a second component between a pod and its
backend that policies and flows cannot see past. plexus already watches Services and endpoint
slices for NetworkPolicy and runs eBPF programs on every node, so it can balance Services
itself and the cluster can run without kube-proxy.

## What changes

- **Cluster IPs are balanced where connections are made.** Programs on the node's root cgroup
  translate a TCP connection or UDP datagram to a Service's cluster IP and port into one of
  its backends when the socket connects or sends, for pods and for the node's own processes.
  Replies and `getpeername` show the cluster IP. No packet is rewritten and no connection
  table is kept for traffic inside the cluster.
- **NodePorts and external addresses.** Programs on the node's own interfaces translate TCP
  and UDP traffic from outside the node to a NodePort on any of the node's addresses, an
  external IP or a load-balancer IP, and translate the replies back. A backend on the node
  sees the client's own address; traffic for a backend on another node leaves with the node's
  address, masqueraded by the node's nftables table.
- **Backends as kube-proxy chooses them**: ready endpoints, or serving terminating ones when
  none is ready; only the node's own endpoints for `internalTrafficPolicy: Local` and, from
  outside, `externalTrafficPolicy: Local`. A Service port without backends refuses
  connections at once. Changes are written without a moment where a Service has no backends
  or a mix of old and new.
- **Without kube-proxy.** The programs and maps are pinned, so Services keep working while
  the agent restarts or is missing. A node stays `NotReady` until its Services are written,
  and an agent that cannot balance them exits. Settings `services.enabled` (off by default)
  and `apiServer.host`/`apiServer.port`, so agents reach the API server without a Service.
- **Visible.** Metrics count Service frontends, backends and syncs.
- **The e2e cluster runs without kube-proxy**, so every existing check also proves the
  replacement, and new checks cover spreading, refusals, the node, NodePorts, traffic
  policies, external IPs and agents away.
- **ICMP errors**: the ports of the packet an ICMP error reports are read only within that
  packet's own total length.

## Who benefits

Operators who want one component for pod networking, policies and Services, and readers who
want to see how an eBPF datapath replaces kube-proxy.

## Out of scope

SCTP Services (the kernel has no connect hook for SCTP sockets), session affinity, topology
hints, `loadBalancerSourceRanges` (load-balancer addresses of such Services are not served,
rather than served to everyone), health-check node ports, NodePorts on loopback addresses,
fragmented datagrams and ICMP errors for traffic from outside, direct server return, and IPv6.
