# Test cluster

## ADDED Requirements

### Requirement: End-to-end test

`scripts/e2e` SHALL build the image from tracked files, load it through the checked path,
install plexus and check pod networking inside the test VM.

#### Scenario: The e2e test passes on a fresh cluster

- **WHEN** `scripts/e2e --fresh` runs
- **THEN** every check passes and it exits 0

#### Scenario: The e2e test can be repeated

- **WHEN** `scripts/e2e` runs again on the same cluster
- **THEN** every check passes and it exits 0
