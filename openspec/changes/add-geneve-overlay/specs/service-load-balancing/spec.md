# Service load balancing

## ADDED Requirements

### Requirement: Flow scans repeat

Besides scanning when the agent starts and when a backend stops being chosen or listed, the
agent SHALL scan flows from outside when its last scan is five minutes old.

#### Scenario: A scan repeats after five minutes

- **WHEN** the agent decides whether to scan, with the same backends as at the last scan
- **THEN** it does not scan within five minutes of the last scan and does after them, and it
  scans at once when it never scanned or a backend left

### Requirement: Refusals that end are logged

The agent SHALL log when the frontends it refuses from outside change, including when none is
refused any more.

#### Scenario: The end of refusals is logged

- **WHEN** the refused frontends go from none to one, stay, and go back to none
- **THEN** the agent logs the refused frontend, then nothing, then that every frontend is
  served again
