# pod-networking delta

## ADDED Requirements

### Requirement: Reserved IPv6 addresses

The IPv6 range SHALL never hand out the reserved subnet anycast addresses of RFC 2526: an
address whose last 64 bits lie in `fdff:ffff:ffff:ff80` to `fdff:ffff:ffff:ffff` or in
`ffff:ffff:ffff:ff80` to `ffff:ffff:ffff:ffff`, and SHALL drop a saved IPv6 address among
them while keeping the lease's IPv4 address.

#### Scenario: Subnet anycast addresses are never handed out

- **WHEN** a pool allocates from an IPv6 range that ends at the top of a /64, from one that
  holds the `fdff:ffff:ffff:ff80` block, and restores saved leases holding such addresses
- **THEN** no reserved address is handed out, the range is exhausted once only the reserved
  addresses are left, and the saved reserved addresses are dropped with their IPv4 addresses
  kept

### Requirement: IPv6 needs an MTU of 1280

In a dual-stack cluster, an agent whose Geneve or WireGuard device would get an MTU below
1280, which IPv6 needs, SHALL stop with a message naming the device's MTU and the node
interface's, so its node stays `NotReady`.

#### Scenario: An overlay MTU below 1280 stops a dual-stack agent

- **WHEN** the node interface's MTU leaves the overlay device less than 1280 bytes in a
  dual-stack cluster, and the same in an IPv4 cluster
- **THEN** the dual-stack agent stops naming both MTUs and its node goes `NotReady` until the
  MTU is back; the IPv4 agent sets the device up
