# node-agent Specification

## Purpose

What the plexus agent on each node guarantees: the node becomes Ready only when pods can be
wired, routes follow the cluster's nodes, allocations survive restarts, and pods wait while
the agent is down.

## Requirements

### Requirement: Node readiness

The agent SHALL install the plugin and the CNI configuration only once it can serve the
plugin, which makes the node `Ready`.

#### Scenario: Nodes become Ready after install

- **WHEN** plexus is installed on the cluster without a CNI
- **THEN** all three nodes become `Ready`

### Requirement: Routes between nodes

The agent SHALL route every other node's pod CIDR via that node's `InternalIP`, mark its own
CIDR unreachable, and remove routes with its protocol (112) that it does not want.

#### Scenario: Routes follow nodes

- **WHEN** the agents run on all nodes
- **THEN** each node routes the other nodes' pod CIDRs via their addresses and its own CIDR as unreachable

#### Scenario: Stale routes are removed

- **WHEN** a protocol 112 route that no node needs appears
- **THEN** the agent removes it within a minute

### Requirement: Durable allocations

The agent SHALL keep allocations across restarts and SHALL refuse to start on state it cannot
trust.

#### Scenario: Agent restart keeps pod addresses

- **WHEN** a node's agent restarts
- **THEN** existing pods keep their addresses and connectivity and new pods get other addresses

#### Scenario: A corrupt state file stops the agent

- **WHEN** the state file cannot be decoded
- **THEN** loading fails with an error naming the file instead of starting with an empty pool

### Requirement: Agent outages

While a node's agent is down, new pods on it SHALL wait rather than start without networking.

#### Scenario: Pods wait for the agent

- **WHEN** the agent is removed from a node and a pod is scheduled there
- **THEN** the pod does not run, and once the agent returns the pod starts

### Requirement: Inventory

The agent SHALL answer a read-only inventory request with its node, version, pod CIDR,
capacity, leases, routes, last route sync and settings.

#### Scenario: The inventory reports leases, routes and settings

- **WHEN** the agent holds one lease and has synced one route
- **THEN** its inventory lists the lease, the route with the sync result, the capacity and the
  masquerade setting

### Requirement: Nodes wait for their Services

With `services.enabled`, STATUS SHALL answer that the node is not ready until the agent has
written the Service maps from complete caches, and while any of the node's interfaces lacks
the Service programs after the last sync, naming those interfaces.

#### Scenario: STATUS waits for the Service maps

- **WHEN** the plugin asks for STATUS before the Service maps are written, and again after
- **THEN** the first answer is `Unavailable` naming Services and the second is ready

#### Scenario: STATUS names interfaces without the Service programs

- **WHEN** the plugin asks for STATUS while the last sync could not attach the Service
  programs to an interface, and again after a sync attached them
- **THEN** the first answer is `Unavailable` naming the interface and the second is ready

#### Scenario: An interface that refuses the Service programs keeps the node unavailable

- **WHEN** an interface with an address appears on plexus-worker while the agent cannot pin
  new links, and the agent can again
- **THEN** STATUS on plexus-worker fails naming the interface, the failure count is one, and
  STATUS succeeds once the agent can pin links again

### Requirement: Overlay routes

With `routing.mode: geneve`, the agent SHALL keep one Geneve device with the first host of
its pod CIDR as address, route every other node's pod CIDR into it with that node's
`InternalIP` as tunnel destination, create the device again when it is missing, exit when it
cannot create it at start, and remove it with `routing.mode: native`. The inventory SHALL
report the routing mode.

#### Scenario: Overlay routes are planned per node

- **WHEN** the agent plans routes for the overlay, with native routes and stale overlay
  routes present
- **THEN** it wants one overlay route per other node with that node's address as tunnel
  destination and the unreachable route for its own CIDR, and removes the native and stale
  ones

#### Scenario: Routes go through the overlay

- **WHEN** the agents run with the overlay
- **THEN** each node routes the other nodes' pod CIDRs into `plexus-geneve` with their
  addresses as tunnel destinations, the device holds the first host of the node's CIDR, and
  `plexus routes` shows the routing mode `geneve`

#### Scenario: The overlay device is created again

- **WHEN** `plexus-geneve` is deleted on a node
- **THEN** the agent creates it again within a resync and pods on other nodes reach that
  node's pods again

#### Scenario: Switching back to native routing removes the overlay

- **WHEN** the agents start again with `routing.mode: native` and the network carries pod
  addresses again
- **THEN** `plexus-geneve` is gone, the routes go via the nodes' addresses and pods on
  different nodes connect

### Requirement: WireGuard device and key

With `routing.mode: wireguard`, the agent SHALL keep one WireGuard device with a private
key it generates once and keeps in its state directory, publish the public key as the node
annotation `plexus.andreibadescu.com/wireguard-public-key`, create the device again with
the same key when it is missing, exit when it cannot create the device or publish the key
at start, and remove the device with any other mode.

#### Scenario: The private key is kept

- **WHEN** the agent loads its key with no key file, with a valid one and with a corrupt one
- **THEN** it writes a new key with mode 0600 the first time, returns the same key the second
  time, and replaces the corrupt one with a new key, saying so

#### Scenario: The WireGuard device is created again

- **WHEN** `plexus-wg` is deleted on a node
- **THEN** the agent creates it again with the same public key within a resync and pods on
  other nodes reach that node's pods again

#### Scenario: Without permission to publish its key the agent stops

- **WHEN** the agents switch to `wireguard` without permission to patch `nodes/status`
- **THEN** an agent started that way exits saying it cannot publish its WireGuard key, and
  with the permission the agents start

#### Scenario: Switching back to native routing removes WireGuard

- **WHEN** the agents start again with `routing.mode: native` and the network carries pod
  addresses again
- **THEN** `plexus-wg` is gone, the routes go via the nodes' addresses and pods on different
  nodes connect

### Requirement: WireGuard peers and routes

With `routing.mode: wireguard`, the agent SHALL configure every other node that published a
key as a peer with its `InternalIP` as endpoint and its pod CIDR as allowed addresses, and
route every other node's pod CIDR into the device whether or not it has a key.

#### Scenario: WireGuard peers are planned from the nodes' keys

- **WHEN** the agent plans peers with nodes that published keys, a node without a key, a
  node with this node's own key, two nodes with the same key, and peers in the kernel that
  are current, moved or gone
- **THEN** it adds the missing peers, updates the moved one's endpoint and allowed
  addresses, removes the gone ones and the one whose node lost its key, keeps the current
  ones untouched, and skips its own and the duplicated key

#### Scenario: Routes go through WireGuard

- **WHEN** the agents run with `routing.mode: wireguard`
- **THEN** each node routes the other nodes' pod CIDRs into `plexus-wg` with the first host
  of its own CIDR as source, the device holds that address and listens on 51871, each node
  carries its public key as annotation, and `plexus routes` shows `wireguard`

### Requirement: The overlay follows the node

With `geneve` or `wireguard`, the agent SHALL exit when the node's `InternalIP` or the MTU
of the interface holding it differs from what the overlay was set up with, so that the
restarted agent sets it up again.

#### Scenario: A changed address or MTU sets the overlay up again

- **WHEN** the agent compares the node's address and interface MTU with the overlay's, the
  same, with another address and with another MTU
- **THEN** it continues when they are the same and stops naming the old and new value
  otherwise

#### Scenario: A changed interface MTU restarts the agent

- **WHEN** the MTU of a node's interface changes while the agents use WireGuard
- **THEN** the agent on that node restarts and the device's MTU becomes the new MTU minus 60

### Requirement: The overlay filter covers IPv6

With `geneve`, the agent SHALL drop UDP to the Geneve port arriving over IPv6, and SHALL
keep dropping packets to the Geneve port from other sources than the nodes' addresses even
when they arrive decapsulated from the overlay.

#### Scenario: Geneve over IPv6 is dropped

- **WHEN** the rules are built for the overlay, with and without known nodes, and without
  the overlay
- **THEN** an `ip6` table drops UDP to the Geneve port whenever the overlay is on, the `ip`
  table drops it from other sources than the nodes on any interface, and without the
  overlay both tables are removed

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

### Requirement: WireGuard key file mode

The agent SHALL restrict an existing WireGuard key file readable or writable by group or
others to mode 0600 when it loads it, keep the key and warn. It SHALL remove a leftover
temporary key file before writing a new key.

#### Scenario: A readable key file is restricted

- **WHEN** the agent loads a valid key file with mode 0644, and writes a new key while a
  temporary file with mode 0644 is left over
- **THEN** the key is kept and reported as restricted, the file's mode is 0600, and the new
  key file has mode 0600 with no temporary file left

### Requirement: BGP retries are spread

The agent SHALL wait a random time between half of the current retry step and the whole
step before connecting to a BGP peer again, with steps of 1, 2, 4, 8, 16 and then 30
seconds, so that agents that lost their sessions at the same time do not reconnect
together.

#### Scenario: Retry delays are spread

- **WHEN** the wait is computed for each step with the smallest and largest random values,
  and drawn many times for the 30 s step
- **THEN** each wait lies between half the step and the step, the extremes give exactly
  those bounds, and the draws differ from each other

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

### Requirement: IPv6 routes between nodes

With an IPv6 cluster CIDR, the agent SHALL route every other node's IPv6 pod CIDR along the
routing mode, as for IPv4: via the node's IPv6 `InternalIP`, into the overlay towards its
IPv4 `InternalIP`, or into WireGuard among the peer's allowed IPs. It SHALL mark its own
IPv6 pod CIDR unreachable and skip nodes without the addresses a route needs.

#### Scenario: IPv6 routes follow nodes

- **WHEN** the agents run natively, with Geneve and with WireGuard on a dual-stack cluster
- **THEN** each node routes the other node's IPv6 pod CIDR via its IPv6 address, then into
  `plexus-geneve` with its IPv4 address as tunnel destination, then into `plexus-wg` with
  the CIDR among the peer's allowed IPs, each device holding the first host of the node's own
  IPv6 pod CIDR, and its own IPv6 pod CIDR as unreachable

#### Scenario: Routes are planned per family

- **WHEN** routes are planned for nodes with both families, one without an IPv6 pod CIDR
  and one without an IPv6 `InternalIP`, and with stale routes of both families present
- **THEN** the plan adds an IPv4 and an IPv6 route for the first, the IPv4 route alone for
  the others natively (the IPv6 route too for the last with an overlay), both unreachable
  routes, and removes the stale routes

### Requirement: The agent waits for the node's IPv6 pod CIDR

With an IPv6 cluster CIDR, the agent SHALL serve pods only once its node has an IPv6 pod
CIDR inside it, as it waits for the IPv4 one.

#### Scenario: A node's pod CIDRs are chosen per family

- **WHEN** a node lists IPv4 and IPv6 pod CIDRs, only an IPv4 one, or an IPv6 one outside
  the IPv6 cluster CIDR
- **THEN** the agent takes one CIDR of each family from the first, and keeps waiting for
  the others, saying it waits for an IPv6 pod CIDR

### Requirement: Durable dual-stack allocations

The agent SHALL save each pod's IPv6 address with its IPv4 address and apply the same trust
rules to both when it loads them.

#### Scenario: Agent restart keeps IPv6 addresses

- **WHEN** a node's agent restarts in a dual-stack cluster
- **THEN** existing pods keep both addresses and their IPv6 connectivity, and the state file
  still holds their IPv6 addresses

#### Scenario: Saved IPv6 leases are checked

- **WHEN** the agent loads a state file without IPv6 fields, one with IPv6 leases outside
  the IPv6 pod CIDR, reserved or held twice, and one whose IPv6 pod CIDR differs from the
  node's while leases hold IPv6 addresses
- **THEN** the first loads with its IPv4 leases; the second drops the bad IPv6 leases and
  reports them; the third stops the agent naming the file

#### Scenario: Deleting a dual-stack pod frees both addresses

- **WHEN** a pod in a dual-stack cluster is deleted
- **THEN** its host-side veth disappears and the agent no longer holds either address

### Requirement: IPv6 masquerade

With masquerade on and an IPv6 cluster CIDR, the agent SHALL masquerade IPv6 pod traffic
leaving the IPv6 cluster CIDR in the `ip6 plexus` table, next to the overlay's IPv6 filter.

#### Scenario: The IPv6 table masquerades and filters

- **WHEN** the rules are built with an IPv6 cluster CIDR, with and without Geneve, and
  without masquerade
- **THEN** the `ip6 plexus` table masquerades traffic from the IPv6 cluster CIDR to
  addresses outside it, keeps the Geneve filter with Geneve, and without masquerade or
  Geneve it is removed
