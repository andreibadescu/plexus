# Network policy

## ADDED Requirements

### Requirement: Cut-short transport headers

The programs SHALL read transport headers only within the IPv4 packet. They SHALL not report
as a flow a TCP, UDP, SCTP or ICMP packet whose header (20, 8, 12 or 8 bytes) does not fit
within its IPv4 total length, and with policy on SHALL drop it, whatever the pod's isolation,
and count it among the drops.

#### Scenario: A cut-short transport header is dropped

- **WHEN** a UDP packet whose total length ends after 2 bytes of its header, followed in the
  frame by the rest of a header, and a TCP first fragment holding 8 bytes of its header reach
  a pod interface no policy isolates
- **THEN** both are dropped and counted as ingress drops on the pod's node, neither shows in
  `plexus observe`, and a later fragment, which carries no header, passes uncounted

### Requirement: Pods are named before they get an address

With policy on, the agent SHALL refuse an ADD that does not carry the pod's namespace and
name, before it wires anything, and SHALL answer `attach` only for pods its caches hold.

#### Scenario: ADD without the pod's name is refused

- **WHEN** ADD runs with policy on and without `K8S_POD_NAMESPACE` and `K8S_POD_NAME`
- **THEN** ADD prints CNI error code 102 naming the missing arguments, and the node keeps no
  interface and no address for it

### Requirement: SCTP associations

Rules SHALL match SCTP ports as they match TCP and UDP ports, and the rest of an allowed SCTP
association SHALL pass.

#### Scenario: SCTP ports are honoured

- **WHEN** server-a allows ingress only on its TCP port `http`, and then only on SCTP port
  8082
- **THEN** client-a's SCTP association to port 8082 fails under the first policy, and under
  the second it is established while TCP port 8080 gets no answer

### Requirement: Service backends as kube-proxy uses them

A Service port's backends SHALL come only from endpoint slice ports that kube-proxy uses:
those with a name, the Service port's protocol and a number other than 0.

#### Scenario: Endpoint slice ports without a number give no backends

- **WHEN** a Service's endpoint slices list its port without a number, with the number 0 or
  without a name
- **THEN** those slices give the Service port no backends, so egress through it is refused
