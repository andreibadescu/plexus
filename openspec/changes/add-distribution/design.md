# Design: add distribution

## Settings

Settings stay environment variables of the agent: a DaemonSet sets them, Helm renders them
from values, and they need no file or reload. `values.yaml` documents each default, and
`values.schema.json` rejects typos and out-of-range values at install time. The agent checks
again at start: anything invalid stops it with the variable's name, because running with a
guess on a node's network is worse than not running. Empty values count as unset, so a
template can leave a value out.

## Metrics

Prometheus pulls, so the agent serves `/metrics` (OpenMetrics text from the
`prometheus-client` crate) and `/healthz` on `0.0.0.0:9965` through hyper, which is already
in the dependency tree via kube. The server runs before the agent knows its pod CIDR, so a
stuck agent still answers. A headless Service lists the endpoints, and an optional
ServiceMonitor covers the Prometheus Operator. Labels are bounded (operation, result), so
the series count doesn't grow with pods.

## One source for manifests

The chart is the source; `scripts/manifest` renders `deploy/kubernetes/plexus.yaml` from it
and `./check` fails if the committed file is stale. The e2e test installs the chart's
rendering with non-default settings, so it tests what users install.

## Releases

Images build on native amd64 and arm64 runners, which needs no cross-compilers. Each
architecture's job runs the full `./check image` gate (checks, Trivy scan of the archive,
CycloneDX SBOM) before pushing by digest. The publish job joins the digests into one
multi-architecture image, signs it and the chart with cosign using the workflow's OIDC
identity (no keys to keep), attests each SBOM to its image and renders the manifest pinned
to the image digest. `scripts/version-check` refuses a tag that doesn't match Cargo.toml and
Chart.yaml. Release logic lives in `scripts/release`, so it is linted and readable rather
than buried in YAML.

GitHub creates new container packages as private. The first release needs the owner to make
the `plexus` and `charts/plexus` packages public once.

## CI

The runner is a disposable VM, so the e2e test runs on it directly (`PLEXUS_TEST_HOST=local`)
with the same scripts as on the workstation. The disk guard is off there. Actions are pinned
by SHA, permissions are per job and commented, and `actionlint` and `zizmor` (auditor
persona) lint the workflows.

## Image base

Debian slim carried 53 unfixed HIGH findings in packages the agent never uses. Alpine with
only `nftables` has none and is 35 MB. The binaries are static musl, so the base only
provides `nft`.
