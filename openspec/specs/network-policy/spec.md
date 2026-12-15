# network-policy Specification

## Purpose

How plexus enforces Kubernetes NetworkPolicy: eBPF programs on every pod interface decide
each new connection by label identities, let replies to allowed connections through, and stay
in force while the agent is away.

## Requirements

### Requirement: Isolation follows the policies that select a pod

With `policy.enabled`, every agent SHALL enforce `networking.k8s.io/v1` NetworkPolicy for
IPv4 on its node's pods: a pod selected by a policy with `Ingress` (or `Egress`) in its
`policyTypes` SHALL accept (or open) only the connections some such policy allows, and a pod
no policy selects for a direction SHALL be unrestricted in it. Traffic between a pod and its
own node SHALL always be allowed.

#### Scenario: Pods no policy selects accept every connection

- **WHEN** a policy denies all ingress to server-a
- **THEN** client-a still connects to server-b, which no policy selects

#### Scenario: A default-deny policy refuses new connections

- **WHEN** a policy selects server-a for ingress and allows nothing
- **THEN** client-a's connection to server-a times out

#### Scenario: The pod's node can always reach it

- **WHEN** a policy denies all ingress to server-a
- **THEN** a connection from server-a's node to server-a succeeds

### Requirement: Peers by labels, addresses and ports

Rules SHALL match peers by pod selector, namespace selector, both together, or address block
with exceptions, and SHALL match ports by protocol (TCP, UDP, SCTP), number, name and range.
A rule without peers SHALL match every peer, and one without ports every port.

#### Scenario: Ingress is allowed by pod and namespace labels

- **WHEN** server-a allows ingress from pods labelled `role=client` in namespaces labelled
  `team=e2e`
- **THEN** client-a (labelled, in such a namespace) connects, while client-b (unlabelled) and
  a `role=client` pod in an unlabelled namespace do not

#### Scenario: Named ports and protocols are honoured

- **WHEN** server-a allows ingress only to its TCP port named `http`
- **THEN** client-a reaches TCP 8080 and gets no answer on UDP 8081

#### Scenario: Port ranges are honoured

- **WHEN** server-a allows ingress on TCP ports 8000 to 8100, and then on 8081 to 8100
- **THEN** client-a reaches port 8080 under the first policy and not under the second

#### Scenario: Address blocks with exceptions are honoured

- **WHEN** client-a allows egress to 10.244.0.0/16 except server-a's address
- **THEN** client-a reaches server-b and not server-a

### Requirement: Egress through Services

For a pod isolated for egress, a connection to a Service's cluster IP and port SHALL be
allowed when the pod's egress rules allow every ready backend of that port, or the backend is
the pod itself.

#### Scenario: Egress through a Service follows its backends

- **WHEN** client-a allows egress to the cluster DNS pods on port 53 and to server-b's pods on
  TCP 8080
- **THEN** client-a reaches `server-b.plexus-e2e:8080` by name, and neither
  `server-a.plexus-e2e:8080` nor server-a's address

#### Scenario: Service backends decide the verdict

- **WHEN** the rules allow every backend of a Service port, only some of them, or the only
  backend is the pod itself
- **THEN** the Service port is allowed in the first and last case and refused in the second

### Requirement: Stateful connections

Replies to an allowed connection, and ICMP errors about it, SHALL pass in both directions
regardless of the other side's isolation.

#### Scenario: Replies to allowed connections pass

- **WHEN** server-a allows ingress from client-a and no egress at all
- **THEN** client-a's request to server-a gets its answer

#### Scenario: Errors about allowed connections pass

- **WHEN** client-a allows no ingress and sends a UDP datagram to a closed port of server-b
- **THEN** server-b's ICMP port-unreachable error reaches client-a

### Requirement: Enforced from the first packet and while the agent is away

A new pod SHALL be isolated before its containers start. The programs and their state SHALL
stay in force while the agent restarts or is missing, and an agent that cannot enforce
policy SHALL not report its node ready.

#### Scenario: A new pod is isolated before it starts

- **WHEN** a pod selected by an egress deny-all policy connects to server-b as its first action
- **THEN** that connection fails, while the same pod without the label connects

#### Scenario: Policy holds while the agent is away

- **WHEN** no agent runs and a deny-all ingress policy selects server-a
- **THEN** client-a still cannot reach server-a and still reaches server-b

#### Scenario: An agent that cannot enforce policy keeps its node NotReady

- **WHEN** the agents run without the `BPF` capability with policy enabled
- **THEN** they do not become ready, the nodes go `NotReady`, and client-a still cannot reach
  server-a

#### Scenario: Turning policy off removes enforcement

- **WHEN** the agents start with `policy.enabled=false` after enforcing a deny-all policy
- **THEN** client-a reaches server-a again

### Requirement: Pods keep their own address

Packets a pod sends with a source address other than its own SHALL be dropped.

#### Scenario: A pod cannot send with another pod's address

- **WHEN** a TCP SYN with server-b's address as its source leaves client-a's interface
- **THEN** `plexus observe` shows it dropped on client-a's node

### Requirement: Updates without gaps

The agent SHALL write a new policy state so that, while it is written, everything both the
old and the new state allow stays allowed.

#### Scenario: A policy update never refuses what both states allow

- **WHEN** the maps change from one state to another
- **THEN** rules and prefixes are added first, identities and endpoint flags changed next and
  stale entries removed last

### Requirement: Label selectors and identities

Selectors SHALL follow Kubernetes label selector rules (`matchLabels`, and `In`, `NotIn`,
`Exists`, `DoesNotExist` expressions; an empty selector matches everything), and pods with
the same labels in the same namespace SHALL share an identity whose number is never reused
while the agent runs.

#### Scenario: Selectors follow Kubernetes rules

- **WHEN** selectors with each operator are matched against labelled pods
- **THEN** each selects exactly the pods Kubernetes would

#### Scenario: Pods with the same labels share an identity

- **WHEN** two pods share their labels and namespace and a third differs, and then the third's
  labels change
- **THEN** the first two have one identity, the third another, and its old number is not
  given to anyone else
