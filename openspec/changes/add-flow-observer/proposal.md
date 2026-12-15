# Add the flow observer

## Why

plexus connects pods, but nothing shows which connections they make. When a request fails or
a pod talks to something unexpected, an operator needs to see the traffic: who connected to
whom, on which port, whether the connection opened and how it ended.

## What changes

- **eBPF programs on every pod interface.** The agent attaches two small programs to the host
  side of each pod's veth, one on each hook. They keep a table of flows in the kernel and
  report a flow's first packet in each direction, every TCP SYN, FIN or RST not yet reported
  for it, and the first packet after 30 seconds of silence. They never change or drop a
  packet.
- **The agent keeps recent flows** (the last 1,024 per node), labels the addresses of its own
  pods, and streams flows to `plexus-agent observe` over its socket.
- **`plexus observe`** shows recent flows from every node, newest last, with pod names, or
  follows new ones with `--follow`. Filters select a namespace or pod, a protocol and a port.
- **Metrics:** whether the observer runs, the interfaces it observes, the events it reported
  and the events lost to a full buffer.
- **A setting**, `flows.enabled` (on by default). The agent gains the `BPF` capability.
- The observer needs Linux 6.6 or later. When it is off or cannot load, the agent keeps
  serving pods and says why.

## Who benefits

Operators debugging connectivity, and readers who want to see what the cluster's pods do.

## Out of scope

Verdicts other than "forwarded" (they arrive with NetworkPolicy), IPv6, host-network pods,
layer-7 parsing, flow export to external systems and keeping flows across agent restarts.
