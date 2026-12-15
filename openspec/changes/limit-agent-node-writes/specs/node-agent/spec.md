# Node agent

## ADDED Requirements

### Requirement: BGP retries are spread

The agent SHALL wait a random time between half of the current retry step and the whole
step before connecting to a BGP peer again, with steps of 1, 2, 4, 8, 16 and then 30
seconds, so that agents that lost their sessions at the same time do not reconnect
together.

#### Scenario: Retry delays are spread

- **WHEN** the wait is computed for each step with the smallest and largest random values,
  and drawn many times for the 30 s step
- **THEN** each wait lies between half the step and the step, the extremes give exactly
  those bounds, and the draws differ from each other
