# Observability

## ADDED Requirements

### Requirement: Flow observer metrics

Every agent SHALL export whether its flow observer runs, how many interfaces it observes, the
flow events it reported and the events lost because the ring buffer was full.

#### Scenario: Flow metrics are exposed

- **WHEN** the observer runs on a node with pods
- **THEN** its `/metrics` shows the observer up, one observed interface per pod interface and
  a non-zero event count
