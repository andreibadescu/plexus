# Agent settings

## ADDED Requirements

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
