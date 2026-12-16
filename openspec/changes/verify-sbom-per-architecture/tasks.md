<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: verify SBOMs per architecture

## 1. Release

- [ ] 1.1 `scripts/release-notes`: render `docs/release-notes.md` with every value checked and no placeholder left; `scripts/release` collects the amd64 and arm64 digests and calls it
- [ ] 1.2 `docs/release-notes.md`: each architecture's image by digest with its SBOM verification command

## 2. Docs and checks

- [ ] 2.1 `docs/installation.md`: SBOM verification per architecture; development guide
- [ ] 2.2 `quality`: render the notes with sample values and refuse incomplete ones

## Evidence
