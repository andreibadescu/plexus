# Design: add pod networking

## The datapath

```text
 pod netns                     node (host netns)                         other node
 eth0 10.244.1.5/32            plx3fa9c2e81d04 (no address)
 default via 169.254.1.1  ───► route 10.244.1.5/32 dev plx… proto 113
 neigh 169.254.1.1 =           route 10.244.2.0/24 via 172.18.0.4 proto 112 ──► 172.18.0.4
   MAC of plx…                 unreachable 10.244.1.0/24 proto 112
                               nft: saddr 10.244/16 daddr != 10.244/16 masquerade
```

- **Routed veth, no bridge.** The host side of each veth has no address. The pod's default
  gateway is the link-local 169.254.1.1, and a permanent neighbour entry maps it to the host
  side's MAC, so the pod's packets enter the host's routing table directly. Calico uses the
  same idea with proxy ARP. Cilium also routes rather than bridges, and its eBPF programs
  later attach to exactly this host-side veth.
- **Native routing between nodes.** The agent installs one route per other node, its pod
  CIDR via its `InternalIP`. This is Cilium's `routingMode: native` with
  `autoDirectNodeRoutes`, and it needs the nodes on one L2 network, which kind provides.
  Overlays come later.
- **Own CIDR unreachable.** Addresses in the node's CIDR that no pod holds are dropped
  instead of leaving through the default route.
- **Masquerade** in an nftables table `ip plexus` that the agent owns, replaced atomically
  on every resync. Traffic inside the cluster CIDR keeps pod addresses.
- **Route protocols** 112 (agent, node routes) and 113 (plugin, pod routes) mark what plexus
  owns. The agent deletes stray protocol 112 routes and never touches anything else.

## Agent and plugin

The plugin is short-lived and stateless. It derives interface names from the attachment
(`plx` + 48 bits of FNV-1a of container ID and interface name), so DEL finds what ADD made
without stored state. The agent owns the addresses. One JSON request and response per
connection on `/var/run/plexus/plexus.sock` (mode 0600, in a 0700 directory). It saves
the pool after every change, writing to a temp file and renaming it, and rolls back if
the save fails, so memory never runs ahead of disk.

If the state file is corrupt, or holds leases for a different CIDR, the agent refuses to
start. Starting empty could hand out addresses that running pods still hold. An operator
moves the file aside once those pods are gone.

Error codes: 11 (try again) when the agent is down, so the runtime retries; 50 from STATUS;
100 to 102 for plexus failures (pool exhausted, datapath, agent). A failed ADD undoes its
interfaces and address. DEL and GC succeed for unknown attachments.

## Readiness and order

The agent writes the CNI configuration last: after it knows the pod CIDR, has applied the
masquerade rules, is listening and has installed the plugin. Nodes become `Ready` only when
pods can actually be wired. Routes then follow the node watch and a 30-second resync.

## Privileges

The agent runs as root (it writes host directories) with every capability dropped except
`NET_ADMIN`, a read-only root filesystem, no privilege escalation and the default seccomp
profile. It does not set `ip_forward`: that would need write access to `/proc/sys`. It
warns if forwarding is off. RBAC is read-only on Nodes.

## Testing

Unit tests cover IPAM, the state file, the protocol, route planning, the nftables rules,
installation and the CNI result format. Binary tests cover the CNI error paths. `scripts/e2e`
builds the image from the files Git tracks, records its SHA-256, loads it through the
checked path, streams only the test inputs into the VM and runs `tests/e2e/run.sh` there.
