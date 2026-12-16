# agent-settings Specification

## Purpose

How operators tune plexus: the agent settings, their defaults and validation, and the Helm
values and schema that set them.

## Requirements

### Requirement: Settings with defaults

Every agent setting except the cluster CIDR SHALL have a documented default, and invalid
values SHALL stop the agent with an error naming the setting.

#### Scenario: Defaults need only the cluster CIDR

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** masquerade is on, the MTU is the kernel default, metrics are on port 9965, logs
  are text at info and routes resync every 30 seconds

#### Scenario: Invalid settings stop the agent

- **WHEN** a setting has an invalid value, such as an MTU of 100 or a log format of xml
- **THEN** reading the settings fails with an error that names the variable

#### Scenario: Settings reach the datapath

- **WHEN** plexus is installed with an MTU of 1400 and JSON logs
- **THEN** pod interfaces have MTU 1400 and the agent writes JSON log lines

### Requirement: Chart values

The Helm chart SHALL validate values against a schema before rendering anything.

#### Scenario: The chart rejects invalid values

- **WHEN** the chart is rendered with an MTU of 100
- **THEN** rendering fails with a schema error for `mtu`

### Requirement: Flow observer setting

The flow observer SHALL be on unless `flows.enabled` (`PLEXUS_FLOWS`) is false, and any value
other than true or false SHALL stop the agent with an error naming the setting.

#### Scenario: The flow observer is on by default

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** the flow observer is on, `PLEXUS_FLOWS=false` turns it off and `PLEXUS_FLOWS=maybe`
  fails naming the variable

### Requirement: NetworkPolicy setting

NetworkPolicy SHALL be enforced unless `policy.enabled` (`PLEXUS_POLICY`) is false, and any
value other than true or false SHALL stop the agent with an error naming the setting.

#### Scenario: NetworkPolicy is enforced by default

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** policy is enforced, `PLEXUS_POLICY=false` turns it off and `PLEXUS_POLICY=maybe`
  fails naming the variable

### Requirement: Service load balancing setting

Services SHALL be balanced by plexus only when `services.enabled` (`PLEXUS_SERVICES`) is
true, and any value other than true or false SHALL stop the agent with an error naming the
setting. `apiServer.host` and `apiServer.port` SHALL set the API server address the agent
uses in place of the `kubernetes` Service.

#### Scenario: Service load balancing is off by default

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** Services are not balanced, `PLEXUS_SERVICES=true` turns it on and
  `PLEXUS_SERVICES=maybe` fails naming the variable

#### Scenario: Agents reach the API server without kube-proxy

- **WHEN** the chart is rendered with `services.enabled=true`, `apiServer.host` and
  `apiServer.port`
- **THEN** the agent container gets `PLEXUS_SERVICES=true`, `KUBERNETES_SERVICE_HOST` and
  `KUBERNETES_SERVICE_PORT`, mounts the node's cgroup hierarchy read-only and may read
  Services and endpoint slices

### Requirement: Routing setting

Pod CIDRs of other nodes SHALL be routed natively unless `routing.mode` (`PLEXUS_ROUTING`)
is `geneve` or `wireguard`. The Geneve overlay SHALL use UDP port `routing.genevePort`
(`PLEXUS_GENEVE_PORT`, default 6081) and WireGuard SHALL listen on `routing.wireguardPort`
(`PLEXUS_WIREGUARD_PORT`, default 51871). Any other mode, or a port outside 1-65535, SHALL
stop the agent with an error naming the setting, and the chart SHALL reject them before
rendering.

#### Scenario: Native routing is the default

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** routing is native, `PLEXUS_ROUTING=geneve` selects Geneve on 6081 and with
  `PLEXUS_GENEVE_PORT=7081` on 7081, `PLEXUS_ROUTING=wireguard` selects WireGuard on 51871
  and with `PLEXUS_WIREGUARD_PORT=51000` on 51000, and `PLEXUS_ROUTING=vxlan`,
  `PLEXUS_GENEVE_PORT=0` or `PLEXUS_WIREGUARD_PORT=65536` fail naming the variable

#### Scenario: The chart sets the routing mode

- **WHEN** the chart is rendered with `routing.mode=geneve` and `routing.genevePort=7081`,
  with `routing.mode=wireguard` and `routing.wireguardPort=51000`, and with
  `routing.mode=vxlan`
- **THEN** the first sets `PLEXUS_ROUTING` "geneve" and `PLEXUS_GENEVE_PORT` "7081", the
  second `PLEXUS_ROUTING` "wireguard" and `PLEXUS_WIREGUARD_PORT` "51000" on the agent, and
  the third fails with a schema error for `routing.mode`

### Requirement: Key publishing permission

The chart SHALL let the agent patch `nodes/status` only with `routing.mode: wireguard`.

#### Scenario: Only WireGuard may patch nodes

- **WHEN** the chart is rendered with its defaults, with `routing.mode=geneve` and with
  `routing.mode=wireguard`
- **THEN** only the last ClusterRole has `patch` on `nodes/status`, and none has any verb
  beyond `get`, `list` and `watch` on `nodes`

### Requirement: BGP settings

The agent SHALL speak BGP as AS `PLEXUS_BGP_ASN` (`bgp.asn`) with the peers in
`PLEXUS_BGP_PEERS` (`bgp.peers`, `ASN@ADDRESS[:PORT][;KEY=VALUE...]`, comma-separated, port
179 by default, with the labels a node needs to peer with it), and SHALL stop with an error
naming the setting on invalid values. The chart SHALL pass them only with `bgp.enabled` and
reject invalid values before rendering.

#### Scenario: BGP is off by default

- **WHEN** the agent starts without `PLEXUS_BGP_PEERS`, with
  `PLEXUS_BGP_ASN=64513` and `PLEXUS_BGP_PEERS=64512@192.0.2.1,4200000000@192.0.2.2:1179`,
  with node selectors, and with invalid values
- **THEN** BGP is off; then on as AS 64513 with peers 192.0.2.1:179 in AS 64512 and
  192.0.2.2:1179 in AS 4200000000, for every node; then with each peer's labels; and peers
  without `PLEXUS_BGP_ASN`, AS 0 or 23456, a peer without an AS, with a bad address or port
  0, a peer listed twice, and a malformed label key or value fail naming the variable

#### Scenario: The chart sets BGP

- **WHEN** the chart is rendered with its defaults, with `bgp.enabled=true`, `bgp.asn=64513`
  and two peers, one with a port and a node selector of two labels, with `bgp.enabled=true`
  and no peers, with `bgp.asn=0`, and with a malformed label key
- **THEN** the defaults set no BGP variable; the second sets `PLEXUS_BGP_ASN` "64513" and
  `PLEXUS_BGP_PEERS` with both peers and the selector; the last three fail with schema
  errors

### Requirement: Admission policy setting

The chart and the manifest SHALL install a ValidatingAdmissionPolicy and its binding that
apply only to the agent's service account, for Nodes and every Node subresource, unless
`admissionPolicy.enabled` is false.

#### Scenario: The chart ships the admission policy

- **WHEN** the chart is rendered with its defaults, in another namespace, with
  `admissionPolicy.enabled=false` and with `admissionPolicy.enabled=yes`
- **THEN** the defaults render the policy, matching `nodes` and `nodes/*`, and its binding
  matching `system:serviceaccount:kube-system:plexus`, the second matches that namespace's
  service account, the third renders neither, and the last fails with a schema error

### Requirement: Agents write only their own node's key

The policy SHALL let the agent's requests only update the Node its token is bound to, and
on it only set the annotation `plexus.andreibadescu.com/wireguard-public-key` to a
well-formed key, never `status.addresses` or any other part of a Node. It SHALL refuse
tokens bound to no node, and SHALL NOT affect other users' requests.

#### Scenario: An agent publishes its own node's key

- **WHEN** a token bound to the agent pod on one node sets that node's key annotation to
  another key
- **THEN** the API accepts it, and the node's agent then puts its own key back

#### Scenario: An agent cannot change another node's key

- **WHEN** the same token sets another node's key annotation, although RBAC allows it
- **THEN** the API refuses it with the policy's message naming both nodes, and the other
  node's key is unchanged

#### Scenario: An agent cannot change node addresses

- **WHEN** the same token replaces `status.addresses` of its own node and of another node
- **THEN** the API refuses both with the policy's message, and the addresses are unchanged

#### Scenario: An agent cannot change anything else on its node

- **WHEN** the same token adds another annotation, adds a label through `nodes/status`, or
  sets a malformed key on its own node
- **THEN** the API refuses each with the policy's message for it, and the node is unchanged

#### Scenario: A token bound to no node is refused

- **WHEN** a token of the agent's service account bound to no object sets any node's key
  annotation
- **THEN** the API refuses it with the policy's message that the token names no node

### Requirement: BGP Service address blocks

The agent SHALL announce Service addresses only inside the blocks of
`PLEXUS_BGP_SERVICE_IPS` (`bgp.serviceIPs`, IPv4 CIDRs, comma-separated, none by default),
and SHALL refuse blocks with host bits, blocks overlapping the cluster CIDR and blocks
without peers. The chart SHALL pass them with `bgp.enabled` and let the agent list and
watch Services and endpoint slices when they are set.

#### Scenario: Service address blocks are checked

- **WHEN** the agent starts with peers and no blocks, with
  `PLEXUS_BGP_SERVICE_IPS=198.51.100.0/24,203.0.113.0/28`, and with invalid blocks
- **THEN** it announces no Service address; then the two blocks; and a block that is not a
  CIDR, one with host bits, one overlapping the cluster CIDR, and blocks without
  `PLEXUS_BGP_PEERS` fail naming the variable

#### Scenario: The chart sets the Service address blocks

- **WHEN** the chart is rendered with `bgp.enabled=true`, a peer, `bgp.serviceIPs` of two
  blocks and `services.enabled=false`, with the same and `policy.enabled=false`, and with a
  block that is not a CIDR
- **THEN** the first sets `PLEXUS_BGP_SERVICE_IPS` to both blocks; the second still lets the
  ClusterRole list and watch Services and endpoint slices; the last fails with a schema
  error

### Requirement: Dual-stack cluster CIDR

`PLEXUS_CLUSTER_CIDR` (`clusterCIDR`) SHALL take an IPv4 CIDR and optionally an IPv6 CIDR,
comma-separated in either order. The agent SHALL refuse a second CIDR of one family, an IPv6
CIDR alone, host bits, an IPv6 prefix longer than /112, and, with an IPv6 CIDR,
`PLEXUS_SERVICES=true` or an MTU below 1280, naming the setting. Network policy SHALL be
allowed with an IPv6 CIDR.

#### Scenario: Dual-stack cluster CIDRs are checked

- **WHEN** the agent starts with `10.244.0.0/16,fd00:10:244::/56`, with
  `fd00:10:244::/56, 10.244.0.0/16`, and with invalid combinations
- **THEN** both give the IPv4 and IPv6 cluster CIDRs, with policy on or off; two IPv4 or two
  IPv6 CIDRs, an IPv6 CIDR alone, `fd00:10:244::1/56`, `fd00::/120`, Services on, and an MTU
  of 1200 with an IPv6 CIDR fail naming the variable

#### Scenario: The chart sets a dual-stack cluster CIDR

- **WHEN** the chart is rendered with `clusterCIDR=10.244.0.0/16,fd00:10:244::/56`, with it
  and `services.enabled=true`, and with `clusterCIDR=10.244.0.0/16;fd00::/56`
- **THEN** the first sets `PLEXUS_CLUSTER_CIDR` to both CIDRs with `PLEXUS_POLICY` true; the
  second and the third fail with a schema error
