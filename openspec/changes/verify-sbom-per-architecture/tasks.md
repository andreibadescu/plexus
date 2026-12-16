<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: verify SBOMs per architecture

## 1. Release

- [x] 1.1 `scripts/release-notes`: render `docs/release-notes.md` with every value checked and no placeholder left; `scripts/release` collects the amd64 and arm64 digests and calls it
- [x] 1.2 `docs/release-notes.md`: each architecture's image by digest with its SBOM verification command

## 2. Docs and checks

- [x] 2.1 `docs/installation.md`: SBOM verification per architecture; development guide
- [x] 2.2 `quality`: render the notes with sample values and refuse incomplete ones

## Evidence

- PASS | The documented SBOM verification passes | the installation guide's commands on b6ad0d6 against the published 0.3.0, cosign v3.1.6 in a container | docker buildx imagetools inspect found amd64 sha256:81cb66269baa… and arm64 sha256:deffc8533a51…; cosign verify-attestation --type cyclonedx with the release workflow's identity exited 0 for both, each payload a `https://cyclonedx.org/bom` statement whose subject is that digest (25 components each); the same command on ghcr.io/andreibadescu/plexus:0.3.0 exited 1 with "none of the attestations matched the predicate type: cyclonedx, found: `https://sigstore.dev/cosign/sign/v1`"
- PASS | Release notes name each architecture's image | scripts/release-notes on b6ad0d6 with 0.3.0's index, amd64 and arm64 digests; ./check on b6ad0d6 with sample values | the notes held cosign verify on @sha256:cfc89988…, the table rows linux/amd64 ghcr.io/andreibadescu/plexus@sha256:81cb6626… and linux/arm64 @sha256:deffc853…, and cosign verify-attestation --type cyclonedx on the amd64 digest, which verified as above; no @NAME@ left; ./check rendered sample values and found the same lines
- PASS | Incomplete release notes are refused | scripts/release-notes on b6ad0d6; ./check on b6ad0d6 | an empty ARM64 ("ARM64 is empty"), "latest" ("ARM64 is not a sha256 digest: latest"), the amd64 digest twice ("AMD64 and ARM64 are the same digest"), an image with "|" ("IMAGE has a character outside …") and a template with @DIGEST_RISCV64@ ("placeholders without a value in …: @DIGEST_RISCV64@") each exited 1 and wrote no file; 3 arguments printed the usage and exited 2; with @DIGEST_RISCV64@ appended to docs/release-notes.md, the check's own rendering failed naming it
