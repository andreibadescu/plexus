# Node agent

## MODIFIED Requirements

### Requirement: BGP sessions

With BGP on, the agent SHALL keep a BGP-4 session with every peer chosen for its node, which
it connects to, and announce the node's prefixes with the connection's local address as next
hop, offering graceful restart. It SHALL install nothing its peers send, answer errors with
the NOTIFICATION that names them, retry failed sessions with a growing delay and report each
session's state and last error. BGP SHALL NOT affect the node's readiness.

#### Scenario: A BGP session announces the pod CIDR

- **WHEN** the agent opens sessions with a peer on loopback, once in another AS and once in
  its own, with a 4-octet AS and with a peer without the 4-octet capability
- **THEN** it sends an OPEN with its AS, hold time 90, router ID and the three capabilities;
  after the peer's OPEN and KEEPALIVE it reports established and sends one UPDATE (ORIGIN
  IGP, the AS_PATH, NEXT_HOP the local address, LOCAL_PREF 100 only for iBGP, the pod CIDR)
  and End-of-RIB; the AS_PATH holds the AS as 4 octets, or as 2 octets with AS_TRANS and an
  AS4_PATH for a peer without the capability; and keepalives follow at a third of the
  negotiated hold time

#### Scenario: The peer's OPEN is checked

- **WHEN** the peer's OPEN has another AS, version 3, hold time 1, router ID 0, for iBGP the
  node's own router ID, or an optional parameter that is not capabilities
- **THEN** the agent sends NOTIFICATION 2/2, 2/1, 2/6, 2/3, 2/3 and 2/4, closes, and reports
  the error

#### Scenario: A lost session is retried

- **WHEN** an established peer sends a NOTIFICATION, closes the connection, or stops sending
  for the hold time, and when the peer refuses connections
- **THEN** the agent reports the error ("received NOTIFICATION 6/2 cease: administrative
  shutdown", "the peer closed the connection", "hold timer expired" with NOTIFICATION 4
  sent, "connection refused") and connects again, after 1 s and then after longer delays
  while it keeps failing

#### Scenario: A refused session is reported and the node stays Ready

- **WHEN** the agents speak BGP with an AS the router does not expect
- **THEN** `plexus bgp` shows every session not established, with the router's NOTIFICATION
  as last error, `plexus_bgp_session_up` is 0, and every node stays Ready

## ADDED Requirements

### Requirement: BGP peers chosen per node

The agent SHALL keep sessions only with the peers without a node selector and those whose
selector's labels its Node carries with the same values, following the Node's labels while
it runs. A session with a peer no longer chosen SHALL end, with NOTIFICATION 6/3 (cease,
peer de-configured) when it was established, and its row SHALL leave the inventory.

#### Scenario: Peers follow the node's labels

- **WHEN** the agent's peers on loopback are one without a selector, one selecting
  `rack=a` and one selecting `rack=b`, and the node's labels go from none to `rack=a`, then
  to `rack=b`, then to `rack=a` again within the same second
- **THEN** only the first peer has a session at first; then the second too; then the second
  receives NOTIFICATION 6/3, its row goes and the third gets a session; and at the end the
  inventory holds one row per chosen peer, each with its own state

#### Scenario: Peers are chosen per node

- **WHEN** the router's only peer entry selects `plexus.dev/e2e-bgp=on`, all three nodes
  carry that label, and then the control plane loses it and gains it again
- **THEN** the router has three sessions; then the control plane's session ends with a
  NOTIFICATION cease that the router reports, its pod CIDR route is gone within seconds
  rather than kept stale, and `plexus bgp` lists two sessions; then the session and the
  route come back

### Requirement: Announcements change within a session

The agent SHALL announce the node's whole prefix set when a session is established and then,
without resetting the session, withdraw the prefixes that leave the set and announce those
that join it, in messages of at most 4,096 bytes. With Service addresses to announce, it
SHALL connect only once it knows the first set, or after 30 s with the pod CIDR alone.

#### Scenario: Changed prefixes are announced and withdrawn

- **WHEN** an established session's prefix set gains two /32s, then loses one
- **THEN** the peer receives an UPDATE announcing the two, then an UPDATE withdrawing the
  one with no path attributes, the session stays up, and the inventory lists the pod CIDR
  and the remaining /32

#### Scenario: Large announcements are split

- **WHEN** a session is established with the pod CIDR and 2,000 /32s, and all 2,000 are then
  withdrawn
- **THEN** every message is at most 4,096 bytes, the UPDATEs together announce every prefix
  once and End-of-RIB comes after the last of them, and the withdrawals together name each
  /32 once

#### Scenario: The first announcement waits for the Services

- **WHEN** the agent starts with Service addresses to announce and the first set is not yet
  known, and when it is not known after the wait
- **THEN** it does not connect until the set is published and then announces it whole; and
  after the wait it announces the pod CIDR alone and adds the Service addresses when they come
