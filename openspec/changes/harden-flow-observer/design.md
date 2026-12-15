# Design: harden the flow observer

## Short TCP headers

The TCP program already copies the first 14 bytes of the TCP header (ports, data offset and
flags) with `bpf_skb_load_bytes`. A data offset below 5 means a header shorter than the
20-byte minimum: the flags byte may then not be a flags byte, and the receiving kernel drops
the segment (`tcp_v4_rcv`). The program now skips such a segment entirely, before it touches
the flow table, so it neither reports flags nor creates or refreshes a flow. Reporting it
without flags was the alternative. It would show a flow for a packet no socket ever sees.

Options beyond 20 bytes need no check: the program reads nothing past byte 13.

## VLAN tags

The programs compare the Ethernet type with IPv4 and return otherwise, so a frame that still
carries an 802.1Q or 802.1ad tag at the hook is not observed. plexus creates untagged veths
and never tags pod traffic, so this only affects pods that tag their own frames. This change
documents the limit (the C file, observability and architecture docs) and pins it with an
end-to-end check rather than decoding tags, which no plexus datapath needs.

## Stalled flow clients

Every write on a flow stream, recent flows or following, now has a 10-second deadline. The
socket buffer absorbs bursts, so a write waits only when the client has stopped taking data.
When the deadline passes the agent ends that stream with a `TimedOut` error and logs it.
Other streams are separate tasks with their own broadcast receivers, so they carry on.

10 seconds sits below the keepalive (15 seconds) and well below the 60-second read timeout of
`plexus-agent observe`, so a healthy client never meets it. A client paused longer, for
example a CLI suspended with Ctrl-Z until the exec stream backs up, loses that node's stream,
and the CLI says so when it resumes.

## Lost events

The agent read the per-CPU lost-event counter at each resync (30 seconds by default). It now
reads it every second on its own timer: one map lookup per second, summed over CPUs. The
metric takes every increase at once. The warning in the log is limited: the first loss is
logged immediately, then losses are summed and logged at most once every 30 seconds, so a
sustained overload writes two lines a minute, not sixty.

## Verifying in the cluster

The end-to-end test writes crafted frames with an `AF_PACKET` socket (`tests/e2e/frames.py`)
onto the host side of a pod's veth, in the kind node's network namespace. They leave through
the egress hook, where `flow_to_pod` sees them, and the pod drops them because they are not
addressed to it. Source port and addresses from TEST-NET-1 (192.0.2.0/24) identify them in
`plexus observe`.

To overflow the ring buffer without racing the reader, the test pauses the node's agent with
`SIGSTOP`, writes 8,000 new flows (the ring buffer holds about 5,400 events), resumes it and
times how long the metric takes to rise. The programs keep running while the agent is paused,
because the links stay open.

## Not changed

Reading headers outside a packet's linear data. The kernel's stack and GRO put the Ethernet
and IP headers in the linear part of every packet plexus routes, and an `AF_PACKET` socket
builds frames below a page size as linear data, so the end-to-end test cannot produce one.
If it is ever needed, `bpf_skb_load_bytes` reads those headers too, at the cost of a copy per
packet.
