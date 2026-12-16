# Development

Nothing is installed on the workstation beyond Git and a Docker engine (Colima on macOS).
Everything else runs in containers or in a test VM.

## Build and check

```sh
scripts/dev --net cargo fetch --locked   # download crates (the only step with network)
scripts/dev ./check                      # format, lint, build, tests, chart, workflows, plans
scripts/dev cargo test -p plexus-agent   # a focused test
scripts/dev                              # a shell in the dev container
```

`scripts/dev` builds the dev image from `tools/dev/`, with every tool pinned by digest or
checksum. It runs as a non-root user without network unless `--net` is given. The
checkout is writable and its `.git` read-only.

| When | Command |
| --- | --- |
| Formatting and lint while working | `scripts/dev ./check style` |
| An ordinary change | `scripts/dev ./check` |
| Dependencies, release age, manifest schemas and scanners | `scripts/dev --net ./check security` |
| Pod networking on a real cluster | `scripts/e2e` |
| A planned change before merging | `scripts/dev ./flow NAME ready REVIEWED_SHA` |

The chart is the single source of truth for the manifest: after changing it, run
`scripts/dev scripts/manifest` (the check fails if `deploy/kubernetes/plexus.yaml` is stale).

## Test cluster

A CNI needs privileged containers, so clusters run in a separate Colima VM, `plexus`
(4 CPUs, 6 GiB), with no folders shared from the workstation. Other projects build on the
same Mac, so it stays within that size and is stopped after each test round.

```sh
scripts/vm up                         # create or start the VM, install kind and kubectl
scripts/e2e --fresh                   # new 3-node cluster without kube-proxy, build and install plexus, run every check,
                                      # then the dual-stack checks, policy and flows included, in a 2-node cluster
                                      # (plexus-dual) made and deleted for them
scripts/cluster kubectl get pods -A   # kubectl inside the VM
scripts/cluster down && scripts/vm down
scripts/vm delete                     # remove the VM and its disk
```

`scripts/image TAG` builds the image. The binaries compile in the dev container, with the
build cached between runs, and only they are packaged. Only the image archive and the
test inputs go into the VM, with their SHA-256 checked. Heavy steps check for free disk
space first (`scripts/disk-check`).

In CI the runner is the test host (`PLEXUS_TEST_HOST=local`), and the same `scripts/e2e`
runs there.

## Plans

Every change is an [OpenSpec](https://openspec.dev) change under `openspec/changes/`: a
proposal, specs with scenarios, a design for consequential choices, and tasks with the
evidence that each scenario passed. Archived changes and the living specs are in
`openspec/`.

## Releasing

1. Set the version in `Cargo.toml` and `deploy/helm/plexus/Chart.yaml`, add its section
   to `CHANGELOG.md`, run `scripts/dev scripts/manifest` and commit.
2. Tag `vX.Y.Z` on a commit whose CI passed, and push the tag.
3. `.github/workflows/release.yml` checks the version, builds and scans the amd64 and arm64
   images, pushes them to GHCR, signs the multi-architecture image and the chart with
   cosign, attests each architecture's SBOM to that image's digest and creates the GitHub
   release with the manifest pinned to the image digest. `scripts/release-notes` renders
   the notes from `docs/release-notes.md` and refuses missing values; `./check` renders
   them with sample values.
4. Put the version's `CHANGELOG.md` section above the generated notes on the release page
   (`gh release edit vX.Y.Z --notes-file`).
