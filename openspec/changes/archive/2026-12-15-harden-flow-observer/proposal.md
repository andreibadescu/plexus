# Harden the flow observer

## Why

The final review of the flow observer passed it with five gaps. Four of them can mislead an
operator or tie up the agent:

- A TCP segment whose header claims fewer than 20 bytes is reported with flags read from the
  wrong bytes.
- Frames that still carry a VLAN tag when they reach the programs are skipped, and nothing
  says so.
- A `plexus observe --follow` client that stops reading holds its connection and task in the
  agent for as long as it stays connected.
- Events lost to a full ring buffer reach `plexus_flow_events_lost_total` only at the next
  resync, up to 30 seconds later.

## What changes

- **Short TCP headers are skipped.** The programs check the TCP data offset and ignore a
  segment whose header is shorter than 20 bytes, which the receiving kernel drops anyway.
- **The VLAN limit is documented.** Frames that carry an 802.1Q or 802.1ad tag at the pod
  interface are not observed. plexus never tags pod traffic.
- **Stalled flow clients are disconnected.** The agent ends a flow stream when a line cannot
  be written within 10 seconds, so a client that stops reading cannot hold it.
- **Lost events are counted within seconds.** The agent reads the lost-event counter every
  second instead of at each resync, and logs a warning about lost events at most once every
  30 seconds.

## Who benefits

Operators who read flows and the flow metrics, and anyone running the agent next to a slow or
paused `plexus observe --follow`.

## Out of scope

Decoding VLAN tags, IPv6, and reading headers that lie outside a packet's linear data (the
fifth gap): every packet plexus routes has its Ethernet and IP headers there, and no test can
produce one that does not.
