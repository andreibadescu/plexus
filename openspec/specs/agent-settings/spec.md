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
