# Node agent

## ADDED Requirements

### Requirement: BGP sessions

With BGP on, the agent SHALL keep a BGP-4 session with every peer, which it connects to,
and announce the node's pod CIDR with the connection's local address as next hop, offering
graceful restart. It SHALL install nothing its peers send, answer errors with the
NOTIFICATION that names them, retry failed sessions with a growing delay and report each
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

### Requirement: WireGuard key file mode

The agent SHALL restrict an existing WireGuard key file readable or writable by group or
others to mode 0600 when it loads it, keep the key and warn. It SHALL remove a leftover
temporary key file before writing a new key.

#### Scenario: A readable key file is restricted

- **WHEN** the agent loads a valid key file with mode 0644, and writes a new key while a
  temporary file with mode 0644 is left over
- **THEN** the key is kept and reported as restricted, the file's mode is 0600, and the new
  key file has mode 0600 with no temporary file left
