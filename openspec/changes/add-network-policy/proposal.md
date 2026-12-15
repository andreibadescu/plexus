# Add NetworkPolicy in eBPF

## Why

plexus connects every pod to every other pod and to the outside world, and Kubernetes
NetworkPolicy objects have no effect on it. Clusters that rely on policies to separate
tenants, protect databases or restrict egress get no protection, and nothing tells them so.

## What changes

- **NetworkPolicy is enforced** (`networking.k8s.io/v1`): pod and namespace selectors, address
  blocks with exceptions, protocols (TCP, UDP, SCTP), numbered and named ports, port ranges,
  ingress and egress, with the API's defaults for `policyTypes`. Traffic to and from the
  pod's own node is always allowed, as Kubernetes requires.
- **In eBPF, by label identities.** The programs on each pod interface, which already observe
  flows, now also decide. Every distinct set of labels (the pod's, its namespace's and the
  namespace name) is one identity. The agent turns the policies into map entries keyed by
  identity, protocol and port, and maps every pod address to its identity, so the programs
  decide with a few map lookups, the same for every pod.
- **Stateful.** Replies to allowed connections, and ICMP errors about them, pass. Connections
  that were allowed stay allowed when policies change.
- **Egress through Services.** A connection to a Service's cluster IP is allowed when every
  backend of that port is allowed, so egress rules work with Service names.
- **No gaps.** A new pod is isolated before its containers start: the plugin waits until the
  agent has attached the programs and written the pod's rules. The programs and their maps
  stay attached while the agent restarts or is missing, and a new agent replaces the programs
  atomically. An agent that cannot enforce policy refuses to start, so its node goes
  `NotReady` instead of starting unprotected pods.
- **Pods keep their own address.** Packets a pod sends with another source address are
  dropped, so an identity cannot be borrowed.
- **Visible.** Flows carry a verdict, `forwarded` or `dropped`; `plexus observe --verdict
  dropped` shows what policies refused. Metrics count drops, isolated pods and policy syncs.
- **A setting**, `policy.enabled` (on by default). The agent reads pods, namespaces, network
  policies, services and endpoint slices, and mounts the BPF file system.

## Who benefits

Operators who separate workloads with NetworkPolicy, and readers who want to see how an eBPF
datapath enforces it.

## Out of scope

IPv6, policies for host-network pods (their traffic counts as their node's), the newer
AdminNetworkPolicy and BaselineAdminNetworkPolicy APIs, layer-7 rules, deny rules and
logging every allowed connection. Egress to NodePorts, external IPs and load-balancer
addresses is decided on the address the pod connects to, before kube-proxy translates it.
