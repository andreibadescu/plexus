# Observability

## MODIFIED Requirements

### Requirement: Service metrics

With `services.enabled`, the agent SHALL export the number of Service frontends and backend
entries in its maps, count its Service syncs by result, the node interfaces with and without
the Service programs, and the frontends from outside it refuses.

#### Scenario: Service metrics are exposed

- **WHEN** Services exist and plexus balances them
- **THEN** `/metrics` has `plexus_service_frontends`, `plexus_service_backends` and
  `plexus_service_interfaces` above zero, `plexus_service_interfaces_failed` and
  `plexus_service_frontends_refused` at zero, and `plexus_service_syncs_total{result="ok"}`
