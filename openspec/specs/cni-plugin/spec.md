# cni-plugin Specification

## Purpose

How the `plexus-cni` binary talks to the container runtime: the CNI commands it answers and
how it reports errors.

## Requirements

### Requirement: VERSION command

The `plexus-cni` binary SHALL answer `CNI_COMMAND=VERSION` with the CNI versions it supports,
1.0.0 and 1.1.0.

#### Scenario: Supported versions reported

- **WHEN** the runtime runs the plugin with `CNI_COMMAND=VERSION` and `{"cniVersion":"1.1.0"}`
- **THEN** it prints `supportedVersions` `["1.0.0","1.1.0"]` and exits 0

#### Scenario: Unsupported version refused

- **WHEN** stdin asks for CNI version 0.3.1
- **THEN** it prints a CNI error with code 1 and exits non-zero

### Requirement: CNI errors

The plugin SHALL report failures as CNI error JSON on stdout with a non-zero exit status.

#### Scenario: Missing command

- **WHEN** the plugin runs without `CNI_COMMAND`
- **THEN** it prints a CNI error with code 4 and exits non-zero

### Requirement: Network commands

The plugin SHALL implement ADD, DEL, CHECK, STATUS and GC; DEL and GC SHALL succeed for
unknown attachments, and failures to reach the agent SHALL ask the runtime to retry.

#### Scenario: DEL is idempotent and STATUS reports ready

- **WHEN** DEL runs twice for an unknown container and STATUS runs on a node with an agent
- **THEN** all three exit 0

#### Scenario: STATUS without the agent is code 50

- **WHEN** STATUS runs and nothing listens on the agent's socket
- **THEN** it prints CNI error code 50 and exits non-zero

#### Scenario: ADD and DEL without the agent ask to retry

- **WHEN** ADD or DEL runs and nothing listens on the agent's socket
- **THEN** it prints CNI error code 11 and exits non-zero

### Requirement: ADD result

ADD SHALL print a CNI result naming the host and pod interfaces, the pod's /32 address with
its gateway, and the default route.

#### Scenario: ADD result follows the CNI format

- **WHEN** ADD wires a pod
- **THEN** the result lists both interfaces with MACs and the sandbox path, the /32 address
  on the pod interface and the default route

### Requirement: ADD waits for the pod's datapath

After wiring a pod, ADD SHALL ask the agent to attach the datapath to the pod's interface and
SHALL succeed only once the agent confirms. When the agent cannot, ADD SHALL undo the
wiring, free the address and ask the runtime to retry.

#### Scenario: ADD fails until the datapath is attached

- **WHEN** ADD runs on a node for a pod the Kubernetes API does not know, so the agent cannot
  compute its rules
- **THEN** ADD prints CNI error code 11, and the node keeps no interface and no address for it

### Requirement: Dual-stack ADD result

With an IPv6 address from the agent, ADD SHALL wire it in the pod and list it in the CNI
result after the IPv4 address, with gateway `fe80::1` and an IPv6 default route.

#### Scenario: The ADD result lists both families

- **WHEN** ADD gets an IPv4 and an IPv6 address from the agent
- **THEN** the result lists the IPv4 /32 with gateway `169.254.1.1` and the IPv6 /128 with
  gateway `fe80::1` on the pod interface, and default routes `0.0.0.0/0` and `::/0`
