# CLI

## MODIFIED Requirements

### Requirement: Flows

`plexus observe` SHALL show recent flows from every node, newest last, with pod names for
the addresses plexus assigned and each flow's verdict, and SHALL exit 1 if a node's flows
could not be read. `--follow` SHALL print new flows as they arrive until interrupted.
Filters SHALL select flows by a namespace or pod at either end, a protocol, a port and a
verdict.

#### Scenario: Following shows new flows

- **WHEN** `plexus observe --follow` runs and a pod then connects to another pod
- **THEN** the new flow is printed while the command runs

#### Scenario: Filters select flows

- **WHEN** flows are filtered by a pod, a protocol, a port and a verdict
- **THEN** only flows with that pod at either end, that protocol, that port at either end and
  that verdict are shown
