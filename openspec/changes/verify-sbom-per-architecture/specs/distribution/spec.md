# distribution delta

## ADDED Requirements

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
