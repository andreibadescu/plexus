# Verify SBOMs per architecture

## Why

Each release attests the CycloneDX SBOM of every architecture's image to that image's own
digest. The installation guide and the release notes tell users to run
`cosign verify-attestation --type cyclonedx` on the multi-architecture tag, which resolves to
the image index. The index carries a signature but no SBOM, so the documented command fails
with "none of the attestations matched the predicate type: cyclonedx" for 0.3.0, while the
same command on the arm64 image's digest verifies.

## What changes

- **Release notes name each architecture's image** by digest, with the command that
  verifies its SBOM. `scripts/release-notes` renders `docs/release-notes.md` from the
  version, image, index digest, per-architecture digests, chart repository and GitHub
  repository, and fails when a value is missing or a placeholder is left. `scripts/release`
  calls it with the digests it already has.
- **The installation guide** finds an architecture's digest in the tag with
  `docker buildx imagetools inspect` and verifies the SBOM attested to it. That works for
  every published release, 0.3.0 included, without republishing it.
- **`./check`** renders the notes with sample values, so a placeholder without a value fails
  before a release does.

## Who benefits

Users who check what they install: the documented command verifies instead of failing.

## Out of scope

Attesting SBOMs to the image index as well: an SBOM describes one architecture's image, and
an attestation on the index would bind it to a digest whose contents it does not describe.
Changing 0.3.0's published notes, which `gh release edit` can do after this change if wanted.
