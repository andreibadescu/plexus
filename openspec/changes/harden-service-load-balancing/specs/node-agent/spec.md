# Node agent

## MODIFIED Requirements

### Requirement: Nodes wait for their Services

With `services.enabled`, STATUS SHALL answer that the node is not ready until the agent has
written the Service maps from complete caches, and while any of the node's interfaces lacks
the Service programs after the last sync, naming those interfaces.

#### Scenario: STATUS waits for the Service maps

- **WHEN** the plugin asks for STATUS before the Service maps are written, and again after
- **THEN** the first answer is `Unavailable` naming Services and the second is ready

#### Scenario: STATUS names interfaces without the Service programs

- **WHEN** the plugin asks for STATUS while the last sync could not attach the Service
  programs to an interface, and again after a sync attached them
- **THEN** the first answer is `Unavailable` naming the interface and the second is ready

#### Scenario: An interface that refuses the Service programs keeps the node unavailable

- **WHEN** an interface with an address appears on plexus-worker while the agent cannot pin
  new links, and the agent can again
- **THEN** STATUS on plexus-worker fails naming the interface, the failure count is one, and
  STATUS succeeds once the agent can pin links again
