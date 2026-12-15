# Design: NetworkPolicy in eBPF

## Where decisions are made

Every pod has a routed veth. The programs on its host side see each packet once in each
direction, before anything else on the node touches it:

| Hook on the host side | Packets | Policy applied |
| --- | --- | --- |
| TCX ingress (`from_pod`) | the pod sends | the pod's egress rules, peer = destination |
| TCX egress (`to_pod`) | the pod receives | the pod's ingress rules, peer = source |

Ingress decisions see the packet after kube-proxy translated it, so a Service connection is
judged on the real client and the backend port. Egress decisions see it before kube-proxy:
a connection to a cluster IP still carries the Service's address. That is handled with
Service identities (below), so no second hook is needed after NAT.

Both programs already parse the packet for the flow observer. One program per hook now
parses once, decides, reports the flow with its verdict and returns `TCX_NEXT` or
`TCX_DROP`. Globals set at load time switch observation and enforcement on or off, and the
verifier removes the code that is off.

## Label identities

An identity is a set of labels: the pod's labels, its namespace's labels and the namespace
name. Pods with the same labels in the same namespace share one. Policies select by labels
only, so every pod of an identity is treated alike, and the rules are written once per
identity instead of once per address.

The agent numbers identities itself. Nothing on the wire carries them: plexus routes pod
addresses unchanged, so each node maps every pod address to an identity (`IDENTITIES`) and
judges the peer by its address. Numbers are local to a node and never reused while an agent
runs. A new agent starts numbering above the largest number in the maps it inherits, so an
old entry can never be read with a new meaning.

| Identity | Holds |
| --- | --- |
| 0, "any" | used in rules only: a rule for every peer |
| 1, "host" | every address of the pod's own node; always allowed |
| one per label set | the addresses of the pods with those labels |
| one per Service | the Service's cluster IP |
| one per address prefix | the addresses that prefix covers (address blocks) |

**Address blocks.** Every `ipBlock` CIDR and exception in any policy is a prefix. Prefixes
either nest or do not overlap, so the longest prefix that contains an address decides which
blocks contain it: an address is in block B and outside its exceptions exactly when its
longest prefix P lies inside B and inside none of them. `CIDRS`, a longest-prefix-match trie,
maps each prefix to its identity, and a rule allowing B lists the identities of every
prefix inside B and outside its exceptions. Pod addresses are looked up in both maps, so an
address block also matches pods, as the upstream conformance tests expect.

**Services.** Each Service with an IPv4 cluster IP gets an identity for that address. For a
pod isolated for egress, the agent allows a Service port when its rules allow every ready
backend of that port (the backend's identity, address and target port). A Service whose
backends are all allowed is reachable through its cluster IP; one with a refused backend is
not, because kube-proxy could pick that backend. A pod's own address counts as allowed, since
a pod cannot block access to itself.

## Maps

| Map | Type | Key | Value | Size |
| --- | --- | --- | --- | --- |
| `ENDPOINTS` | hash | host interface index | isolation flags, pod address | 1,024 |
| `IDENTITIES` | hash | IPv4 address | identity | 65,536 |
| `CIDRS` | LPM trie | prefix | identity | 4,096 |
| `POLICY` | LPM trie | interface, identity, direction, protocol, port | allowed | 65,536 |
| `CONNTRACK` | LRU hash | interface and the packet's addresses, ports, protocol | last seen | 65,536 |
| `DROPS` | per-CPU array | direction | dropped packets | 2 |

`POLICY` keys end with the protocol and the port in network order, so one entry covers
every protocol (prefix ends before the protocol), every port of a protocol (prefix ends
before the port) or an aligned block of ports. A port range becomes at most 30 blocks. A
lookup is one trie walk per candidate identity: the peer's pod or Service identity, its
prefix identity and "any".

## The decision for one packet

1. Not IPv4, or a later fragment: pass. plexus routes only IPv4, and a later fragment is
   useless without its first one.
2. No `ENDPOINTS` entry: drop. The agent writes the entry before it attaches the programs,
   so a missing one is a bug or a teardown race, and failing closed is the safe side.
3. From the pod with a source address other than its own: drop.
4. A `CONNTRACK` entry for this packet's tuple or its reverse, at this interface: pass. That
   is a reply, or a later packet of a connection already allowed here.
5. An ICMP error whose embedded packet matches a `CONNTRACK` entry here: pass.
6. The peer is the node itself, or the pod is not isolated in this direction: record, pass.
7. A `POLICY` entry for the peer's identities, the protocol and the destination port:
   record, pass. Otherwise drop and count it.

"Record" writes the tuple to `CONNTRACK` with the time. Entries expire after 6 hours idle for
TCP and 2 minutes for other protocols, and the LRU map drops the oldest when it is full.
Every pod's connections are tracked, not only isolated pods', so a policy applied to a pod
later does not cut its existing connections' replies. A connection allowed once stays
allowed in both directions while it is active, even if a policy change would now refuse it.
Kubernetes leaves that to the implementation; conntrack-based implementations behave the
same way.

## Pods are isolated before they start

Kubernetes requires a new pod to be isolated from its first packet. After the plugin creates
the veth, it sends `attach` to the agent. The agent computes the pod's entry and rules from
its synced caches, writes them, attaches the programs, and only then answers. ADD fails with
"try again later" if the agent cannot, and the runtime retries. Link events and resyncs still
attach to interfaces the agent finds on its own, such as pods created before an upgrade.

## Updates without gaps

The agent recomputes everything from its caches when pods, namespaces, policies, Services
or endpoint slices change, at most every 200 ms, and on every resync. It compares the result
with what the maps hold and writes the difference in this order: new rules and prefixes,
then address identities and endpoint flags, then removals. Between two states the maps allow
the union of both, never less than both allow.

## The datapath outlives the agent

The flow observer's links closed with the agent. Enforcement cannot: a restarting agent
would leave pods open. So with policy on, the policy maps are pinned under
`/sys/fs/bpf/plexus/NODE/v1/` and the TCX links under `/sys/fs/bpf/plexus/NODE/links/`, one
file per interface and hook. While no agent runs, the last programs keep enforcing the last
state. The node's name in the path keeps nodes apart where several share one BPF file
system, as kind's nodes do when the host's is mounted into them.

A starting agent loads its programs against the pinned maps, so the state stays in force,
waits until its caches are synced, writes the difference, and then replaces the program of
every pinned link with `bpf_link_update`, which is atomic: each packet sees either the old or
the new program. Interfaces without a link get a new pinned one. Pins for interfaces that
are gone are removed. The `v1` directory is the maps' layout version. A layout change moves
to `v2`, and the agent removes the old directory once every link runs its programs.

With policy off, nothing is pinned: the observer's links close with the agent as before, and
a starting agent removes the pins an earlier one left. Uninstalling plexus leaves the
programs of running pods in place until those pods are deleted or `/sys/fs/bpf/plexus` is
removed on the node; installation.md says so. The BPF file system must be mounted at
`/sys/fs/bpf`, as systemd does on every common distribution; kind nodes need the host's
mounted there (tests/kind/cluster.yaml and installation.md show how).

## Failing closed

With `policy.enabled`, an agent that cannot load or pin the programs (no `BPF` capability,
a kernel older than 6.6, no BPF file system at `/sys/fs/bpf`) logs why and exits. The socket
stays silent, the plugin's STATUS answers 50, and the node is `NotReady`: no new pod starts
unprotected, and the pinned programs of existing pods keep enforcing. With policy off, the
flow observer keeps its old behaviour: if it cannot load, pods are unaffected and `plexus
observe` says why. Turning policy off removes enforcement at the agent's next start.

## Verdicts in flows

Flow events gain a verdict byte (`forwarded`, `dropped`) in the former padding, so events
stay 40 bytes. The flow table's key includes the verdict, so a flow that changes verdict is
reported again. `plexus observe` shows a `VERDICT` column and filters with `--verdict`.

## Limits

- IPv4 only. IPv6 and other non-IPv4 frames pass, as plexus never routes them.
- Host-network pods are not selected: their traffic is their node's. Traffic from other
  nodes, including NodePort traffic that kube-proxy rewrote to a node address, is matched by
  address blocks or by rules for every peer.
- Egress to NodePorts, external IPs and load-balancer addresses is decided on the address the
  pod used. Egress to a cluster IP is decided by its backends; a backend added with labels
  the rules refuse is refused from the next sync, and kube-proxy may pick it before then.
- Named ports in egress rules resolve per identity: if pods with the same labels name a port
  differently, both numbers are allowed.
- The maps' sizes bound the cluster: a sync that does not fit fails, is counted, and leaves
  the rules that fit.

## Verifying in the cluster

The end-to-end test applies policies in its namespace and connects with `wget` and `agnhost
connect`, and with `tests/e2e/frames.py` run in a pod's network namespace for spoofed source
addresses and ICMP errors. It removes the agents and their `BPF` capability with policies in
place and checks that refused connections stay refused.
