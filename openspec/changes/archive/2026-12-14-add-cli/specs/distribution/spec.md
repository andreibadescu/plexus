# Distribution

## ADDED Requirements

### Requirement: CLI downloads

Releases SHALL include the CLI for Linux and macOS on amd64 and arm64, each with a cosign
bundle and a checksum.

#### Scenario: The release workflow builds and signs the CLI

- **WHEN** the release workflow definition is checked
- **THEN** actionlint and zizmor report nothing, and the publish step signs every `plexus-*`
  binary and attaches it
