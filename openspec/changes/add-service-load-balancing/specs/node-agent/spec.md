# Node agent

## ADDED Requirements

### Requirement: Nodes wait for their Services

With `services.enabled`, STATUS SHALL answer that the node is not ready until the agent has
written the Service maps from complete caches.

#### Scenario: STATUS waits for the Service maps

- **WHEN** the plugin asks for STATUS before the Service maps are written, and again after
- **THEN** the first answer is `Unavailable` naming Services and the second is ready
