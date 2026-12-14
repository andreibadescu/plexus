# Add distribution

## Why

plexus works, but only from a checkout. To be installable and operable by others it needs
published artifacts, settings with documented defaults, metrics and logs an operator can
use, and documentation.

## What changes

- **Settings with defaults:** cluster CIDR, masquerade, MTU, resync interval, log level and
  format, metrics address. Invalid values stop the agent with a message naming the setting.
- **Metrics and logs:** Prometheus metrics on every node (`/metrics`, `/healthz`): plugin
  requests and latency, address pool usage, routes, sync results, build info. Optional JSON
  logs.
- **Helm chart** with a values schema, an optional ServiceMonitor and probes. The plain
  manifest is rendered from it and checked to match.
- **Release pipeline:** a `vX.Y.Z` tag builds amd64 and arm64 images on native runners,
  gates them on the vulnerability scan, pushes them to GHCR, signs the multi-architecture
  image and the chart with cosign (keyless), attests the SBOMs and creates a GitHub
  release with the manifest pinned by digest.
- **CI:** every push runs all checks, the security checks and the end-to-end test on the
  runner.
- **Docs:** installation, configuration, architecture, observability, troubleshooting and
  development, and a README that presents the project.
- The images move to Alpine (no unfixed HIGH findings, 35 MB). The pod side of the veth now
  gets the configured MTU too.

## Who benefits

Anyone who wants to try or run plexus: one `kubectl apply` or `helm install`, verifiable
artifacts, and the settings and signals to operate it.

## Out of scope

The CLI, the flow observer and NetworkPolicy (the next changes), Grafana dashboards, and the
website.
