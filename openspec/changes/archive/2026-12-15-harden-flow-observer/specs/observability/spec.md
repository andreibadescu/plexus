# Observability

## ADDED Requirements

### Requirement: Lost flow events are counted promptly

The agent SHALL add flow events lost to a full ring buffer to
`plexus_flow_events_lost_total` within 2 seconds, and SHALL log a warning about lost events
at most once every 30 seconds.

#### Scenario: Lost events reach the metric within seconds

- **WHEN** the ring buffer overflows while the agent is paused, and the agent then resumes
- **THEN** `plexus_flow_events_lost_total` rises within 2 seconds

#### Scenario: Warnings about lost events are limited

- **WHEN** events are lost in several consecutive seconds
- **THEN** the metric counts every loss when it is read, the first loss is logged at once,
  and the losses of the following 30 seconds are logged together in one later warning
