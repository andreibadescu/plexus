# dev-environment Specification

## Purpose

Where and how plexus is built, checked and tested: the pinned development container and the
gates every change passes.

## Requirements

### Requirement: Pinned development container

All builds, checks and tests SHALL run in the pinned development container started by
`scripts/dev`, as a non-root user without network unless `--net` is given.

#### Scenario: Checks pass on a clean checkout

- **WHEN** `scripts/dev ./check` runs on a committed checkout
- **THEN** formatting, lint, build, tests and plan validation pass and it exits 0

#### Scenario: A lint failure fails the check

- **WHEN** a source file is badly formatted and `scripts/dev ./check` runs
- **THEN** it reports the file and exits non-zero

#### Scenario: Git metadata is read-only

- **WHEN** a command in the container writes under `/workspace/.git`
- **THEN** the write fails

#### Scenario: No network without --net

- **WHEN** a command in the container without `--net` opens a connection to crates.io
- **THEN** the connection fails

### Requirement: Dependencies at least 7 days old

`./check security` SHALL fail when any crate in Cargo.lock was published less than 7 days
earlier.

#### Scenario: Locked crates are old enough

- **WHEN** `scripts/dev --net scripts/crate-age` runs
- **THEN** it reports every crate as at least 7 days old and exits 0

#### Scenario: A young crate is refused

- **WHEN** the age limit is longer than the age of a locked crate
- **THEN** `scripts/crate-age` names the crate and exits non-zero
