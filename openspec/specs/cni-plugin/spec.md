# cni-plugin Specification

## Purpose

How the `plexus-cni` binary talks to the container runtime: the CNI commands it answers and
how it reports errors.

## Requirements

### Requirement: VERSION command

The `plexus-cni` binary SHALL answer `CNI_COMMAND=VERSION` with the CNI versions it supports,
1.0.0 and 1.1.0.

#### Scenario: Supported versions reported

- **WHEN** the runtime runs the plugin with `CNI_COMMAND=VERSION` and `{"cniVersion":"1.1.0"}`
- **THEN** it prints `supportedVersions` `["1.0.0","1.1.0"]` and exits 0

#### Scenario: Unsupported version refused

- **WHEN** stdin asks for CNI version 0.3.1
- **THEN** it prints a CNI error with code 1 and exits non-zero

### Requirement: CNI errors

The plugin SHALL report failures as CNI error JSON on stdout with a non-zero exit status.

#### Scenario: Missing command

- **WHEN** the plugin runs without `CNI_COMMAND`
- **THEN** it prints a CNI error with code 4 and exits non-zero
