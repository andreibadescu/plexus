# Observability

## ADDED Requirements

### Requirement: Policy metrics

Every agent enforcing policy SHALL export its policy syncs by result, the pods isolated for
each direction, the rules in its map and the packets dropped in each direction.

#### Scenario: Policy metrics are exposed

- **WHEN** a policy isolates server-a for ingress and refuses a connection to it
- **THEN** its node's `/metrics` shows successful policy syncs, one pod isolated for ingress,
  a non-zero rule count and a rise in ingress drops
