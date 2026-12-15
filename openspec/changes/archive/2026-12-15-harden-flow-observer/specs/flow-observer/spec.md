# Flow observer

## ADDED Requirements

### Requirement: Headers the observer reads

The programs SHALL read untagged Ethernet frames carrying IPv4. They SHALL skip a frame that
still carries an 802.1Q or 802.1ad tag when it reaches them, and a TCP segment whose data
offset gives a header shorter than 20 bytes, without reporting either.

#### Scenario: A TCP header shorter than 20 bytes is not reported

- **WHEN** a TCP SYN whose data offset is 4 and a well-formed TCP SYN reach a pod interface
- **THEN** `plexus observe` shows the well-formed SYN and nothing for the short one

#### Scenario: Tagged frames are not reported

- **WHEN** a TCP SYN behind an 802.1Q tag reaches a pod interface
- **THEN** `plexus observe` shows nothing for it

### Requirement: Stalled flow clients are disconnected

The agent SHALL end a flow stream when it cannot write a line to the client within 10
seconds, and SHALL keep serving its other flow clients.

#### Scenario: A stalled follower is disconnected

- **WHEN** one follower stops reading while flows keep arriving and another keeps reading
- **THEN** the agent ends the stalled follower's stream once a write has waited 10 seconds,
  and the other follower still receives new flows
