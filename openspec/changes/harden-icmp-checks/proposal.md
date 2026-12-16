# Harden ICMP checks

## Why

The final review of dual-stack network policy passed it with three risks. Two concern what
the datapath lets through without judging it:

- Neighbour discovery and multicast listener messages to a link-local address or group pass
  untouched whatever their hop limit, and so do router advertisements and redirects a pod
  sends. A receiver drops neighbour discovery with a hop limit other than 255, which proves
  the sender is on the link, and multicast listener messages are sent with a hop limit of 1;
  a pod is never a router.
- An ICMP or ICMPv6 error counts as about an allowed connection when the packet it quotes
  matches one, wherever the error is addressed. An egress-isolated pod can then send errors
  to a destination its policies refuse, by quoting a connection they allow. The version of
  the quoted IPv6 header is not checked either.

## What changes

- **Link-local control messages need their hop limit.** Neighbour solicitations and
  advertisements and router solicitations pass untouched only with a hop limit of 255, and
  multicast listener queries, reports and done messages only with a hop limit of 1, both
  addressed within the link as before. Any other message of those types is judged and
  observed as any other ICMPv6 packet.
- **Pods send no router messages.** With policy on, router advertisements and redirects a
  pod sends are dropped and counted whatever their source and destination, and shown as
  dropped flows. Those reaching a pod are judged as any other ICMPv6 packet.
- **Errors go to the source of what they quote.** An ICMP or ICMPv6 error counts as about an
  allowed connection only when it is addressed to the source of the packet it quotes and
  that packet's header carries the error's own IP version. Any other error is judged as a
  new packet.
- Docs and dual-stack e2e checks for each.

## Who benefits

Operators who rely on egress policies against pods that craft their own packets, and nodes,
which no longer see router messages from pods.

## Out of scope

A pod whose IPv4 address is unknown and that holds no IPv6 address stays unchecked for its
source, as documented. Names for neighbour discovery messages in `plexus observe` (they show
as `type N code M`). Rate limits on errors.
