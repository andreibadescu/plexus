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

### Requirement: SBOMs verified per architecture

Release notes and the installation guide SHALL tell users how to verify the SBOM of each
architecture's image by that image's digest, the digest the SBOM is attested to, and the
release notes SHALL be rendered with every placeholder filled.

#### Scenario: The documented SBOM verification passes

- **WHEN** a user follows the installation guide's SBOM verification for a published release
- **THEN** `cosign verify-attestation --type cyclonedx` verifies the SBOM attested to the
  chosen architecture's image, where the same command on the multi-architecture tag fails

#### Scenario: Release notes name each architecture's image

- **WHEN** `scripts/release-notes` renders the notes with an index digest and the amd64 and
  arm64 digests
- **THEN** the notes hold each architecture's image by digest in its SBOM verification
  command and no placeholder is left

#### Scenario: Incomplete release notes are refused

- **WHEN** `scripts/release-notes` is missing a value, gets a value that is not a digest, or
  the template holds a placeholder it does not fill
- **THEN** it exits non-zero naming the problem and writes no notes
