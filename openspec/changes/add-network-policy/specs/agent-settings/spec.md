# Agent settings

## ADDED Requirements

### Requirement: NetworkPolicy setting

NetworkPolicy SHALL be enforced unless `policy.enabled` (`PLEXUS_POLICY`) is false, and any
value other than true or false SHALL stop the agent with an error naming the setting.

#### Scenario: NetworkPolicy is enforced by default

- **WHEN** the agent starts with only the node name and cluster CIDR set
- **THEN** policy is enforced, `PLEXUS_POLICY=false` turns it off and `PLEXUS_POLICY=maybe`
  fails naming the variable
