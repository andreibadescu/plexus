# distribution Specification

## Purpose

How plexus reaches clusters: the Helm chart and the manifest rendered from it, and releases
with signed multi-architecture images, a signed chart and SBOMs.

## Requirements

### Requirement: Chart and manifest

plexus SHALL be installable with Helm and with one plain manifest rendered from the chart.

#### Scenario: The manifest matches the chart

- **WHEN** the chart changes without the manifest being rendered again
- **THEN** `./check` fails and names the stale manifest

#### Scenario: The chart installs a working cluster

- **WHEN** the chart's rendering is installed on the three-node test cluster
- **THEN** every end-to-end check passes

### Requirement: Releases

A `vX.Y.Z` tag SHALL publish signed multi-architecture images, a signed chart, SBOMs and a
GitHub release, and SHALL refuse versions that don't match the code.

#### Scenario: Release versions must match

- **WHEN** the release checks a tag against Cargo.toml and Chart.yaml
- **THEN** a matching tag passes and a different version fails naming the mismatch

#### Scenario: Images pass the vulnerability gate

- **WHEN** the image archive goes through `./check image`
- **THEN** it has no HIGH or CRITICAL findings and a CycloneDX SBOM is written

#### Scenario: Workflows pass their linters

- **WHEN** `actionlint` and `zizmor --persona auditor` check the workflows
- **THEN** neither reports a finding

### Requirement: CLI downloads

Releases SHALL include the CLI for Linux and macOS on amd64 and arm64, each with a cosign
bundle and a checksum.

#### Scenario: The release workflow builds and signs the CLI

- **WHEN** the release workflow definition is checked
- **THEN** actionlint and zizmor report nothing, and the publish step signs every `plexus-*`
  binary and attaches it
