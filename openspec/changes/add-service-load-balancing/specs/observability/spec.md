# Observability

## ADDED Requirements

### Requirement: Service metrics

With `services.enabled`, the agent SHALL export the number of Service frontends and backend
entries in its maps and count its Service syncs by result.

#### Scenario: Service metrics are exposed

- **WHEN** Services exist and plexus balances them
- **THEN** `/metrics` has `plexus_service_frontends`, `plexus_service_backends` above zero and
  `plexus_service_syncs_total{result="ok"}`
