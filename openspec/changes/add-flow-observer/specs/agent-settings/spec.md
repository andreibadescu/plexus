# Agent settings

## ADDED Requirements

### Requirement: Flow observer setting

The flow observer SHALL be on unless `flows.enabled` (`PLEXUS_FLOWS`) is false, and any value
other than true or false SHALL stop the agent with an error naming the setting.

#### Scenario: The flow observer is on by default

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** the flow observer is on, `PLEXUS_FLOWS=false` turns it off and `PLEXUS_FLOWS=maybe`
  fails naming the variable
