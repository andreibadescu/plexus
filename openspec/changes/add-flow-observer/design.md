# Design: add the flow observer

## Where to observe

Every pod's traffic passes the host side of its veth, `plx…`, with the pod's own address
before kube-proxy's NAT on the way out and after it on the way in. Two traffic-control
programs run there: on the ingress hook (packets the pod sends) and on the egress hook
(packets the pod receives). Other places were considered:

- **XDP** runs only on receive, so it would miss what pods receive.
- **The node's uplink** misses traffic between pods on the same node and sees masqueraded
  addresses.
- **Cgroup socket hooks** see sockets, not packets, and miss forwarded traffic.

Cilium also attaches its programs to the host side of each pod's veth; the difference is that
plexus only observes there for now.

## What the programs report

Reporting every packet would flood the agent. The programs keep an LRU hash table of flows in
the kernel, keyed by interface, direction, addresses, ports and protocol, with the last time
seen, packets, bytes and the TCP flags seen. They write an event to a ring buffer only for:

- the first packet of a flow in a direction (or the first after 30 seconds of silence),
- a TCP packet carrying SYN, FIN or RST that the flow has not reported yet, with the
  packets and bytes so far (a SYN after FIN or RST starts a new flow, for reused ports).

Non-first IP fragments are skipped: they carry no ports and belong to a flow already seen.
Packets are counted as the kernel handles them, so a segmentation-offloaded batch counts
once, and bytes include the Ethernet header. The table holds 16,384 flows and the ring
buffer 256 KiB, about 2 MB per node, charged to the agent's memory. When the ring buffer is
full the event is dropped and counted in a per-CPU counter, exported as
`plexus_flow_events_lost_total`. Every program returns "next" (`TCX_NEXT`), so the packet
continues exactly as without it.

## Building the programs

The programs are C (`crates/plexus-agent/bpf/flow.bpf.c`, MIT OR GPL-2.0), compiled by the
agent's build script with clang for the `bpfel` target and embedded in the agent binary.
Writing them in Rust needs a nightly toolchain and `bpf-linker` built against a matching
LLVM. C with clang and libbpf's headers comes from the pinned Debian snapshot in the dev
image and keeps the rest of the build on the pinned stable toolchain. The event layout is
fixed in the C file (a static assertion checks its size) and decoded field by field in
`flows.rs`, with unit tests.

The loader is [aya](https://aya-rs.dev), which is pure Rust, works in the static musl
binary, and needs no `unsafe` in plexus.

## Attaching: links the agent holds

The agent attaches with TCX links (Linux 6.6 and later). A link lives as long as the file
descriptor the agent holds, so when the agent stops, for an upgrade or a crash, the kernel
detaches its programs: nothing is left running that nobody reads, and a new agent never
finds a stale program. The cost is a gap in observation while the agent restarts. Cilium
pins its programs in the BPF filesystem so they outlive the agent, which matters for
enforcement. NetworkPolicy will need that and will revisit it. For observation the gap is
acceptable. Older kernels would need netlink filters on a `clsact` qdisc, which do outlive
the process. plexus reports the observer unavailable there rather than leave filters behind.

The agent finds pod interfaces through netlink link events, and lists all links again at
every resync (30 seconds by default) in case an event was lost. It attaches to each new
`plx…` interface and forgets interfaces that disappear. The kernel removes their links with
them.

## From the kernel to the CLI

The agent reads the ring buffer as it is woken up, turns each event into a flow with the
time it read it (within milliseconds of the packet), labels addresses that belong to its own
pods, keeps the last 1,024 flows and publishes each one to followers.

`Request::Observe` on the agent's socket answers with newline-delimited JSON: the recent
flows, or with `follow` a `following` message and then each new flow as it arrives. A
follower that falls behind gets a `lost` message with the count. An empty line every 15
seconds keeps idle streams alive and ends `plexus-agent observe` processes whose reader went
away. The CLI runs `plexus-agent observe` in each ready agent pod through the exec API, as
for the inventory, so the agents still open no port. It labels the remaining addresses from
the inventories, filters, and prints a table, or one line per flow while following.

## Failure and recovery

The observer starts after the agent serves the plugin and runs in its own task. If it is
turned off, or loading or attaching fails (an old kernel, a missing capability, a verifier
rejection), the agent logs the reason, sets `plexus_flow_observer_up` to 0 and answers flow
requests with the reason. Addresses, routes, masquerade and readiness never depend on it.
Flows are kept only in memory. A restart loses the history, and the next packets of existing
flows show up as new flows.

## Security

The agent gains `CAP_BPF` to load programs and create maps. `CAP_NET_ADMIN`, which it already
has, covers attaching them. The programs read packet headers only up to the transport ports
and the TCP flags. Payloads are never read. The maps are not pinned, so no other process can
open them. Flows are visible to whoever may exec into the agent pods, the same permission the
inventory already needs.
