# CNI plugin

## ADDED Requirements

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
