<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add distribution

## 1. Agent

- [x] 1.1 Settings with defaults and validation (`config.rs`): masquerade, MTU, metrics address, log level and format, resync
- [x] 1.2 Prometheus metrics and `/healthz` (`metrics.rs`), request and pool instrumentation, route and masquerade sync counters
- [x] 1.3 JSON logs, `--version` for agent and plugin, socket directory mode 0700, masquerade removal when turned off
- [x] 1.4 Plugin: MTU on the pod side of the veth

## 2. Distribution

- [x] 2.1 Helm chart with values schema, probes, metrics Service and optional ServiceMonitor
- [x] 2.2 `scripts/manifest` renders and checks the plain manifest; the e2e test installs the chart's rendering with changed settings and checks MTU, JSON logs and metrics
- [x] 2.3 Image on Alpine from static binaries
- [x] 2.4 CI (`verify.yml`) and releases (`release.yml`, `scripts/release`, `scripts/version-check`); local test-host mode for runners; helm, actionlint, zizmor in the dev image and `quality`

## 3. Docs

- [x] 3.1 README presentation; installation, configuration, architecture, observability, troubleshooting, development, release notes template; logo

## Repairs

- [x] R1 On Linux the dev container runs as the calling user (CI can read and write the checkout, no chmod); the image defaults to a non-root user with the DaemonSet opting into root; `docker save` falls back for the classic image store; release digests via `buildx imagetools`; `sha256sum` before `shasum`

## Evidence

- PASS | Defaults need only the cluster CIDR | cargo test: defaults_fill_optional_settings | masquerade on, no MTU, metrics 0.0.0.0:9965, info, text, 30 s
- PASS | Invalid settings stop the agent | cargo test: invalid_settings_are_errors | ten invalid values each fail naming their variable
- PASS | Settings reach the datapath | scripts/e2e --fresh | mtu=1400 gave pods MTU 1400; logging.format=json gave JSON logs
- PASS | The chart rejects invalid values | scripts/dev helm template --set mtu=100 | exit 1, "at '/mtu': minimum: got 100, want 576"
- PASS | Metrics are exposed | scripts/e2e --fresh | plexus-worker /metrics: 2 node routes, 2 of 253 addresses allocated, request counters
- PASS | Requests and pool usage are counted | cargo test: requests_and_pool_usage_are_counted, metrics_render_with_the_plexus_prefix | counters for allocate and status are 1, allocated gauge 1
- PASS | The manifest matches the chart | changed resyncSeconds in values.yaml, scripts/dev ./check style | "deploy/kubernetes/plexus.yaml is out of date with the chart", exit 1
- PASS | The chart installs a working cluster | scripts/e2e --fresh and again on the Mac; scripts/e2e --fresh with PLEXUS_TEST_HOST=local in a Linux clone (the CI job) | All 15 checks passed each time
- PASS | Release versions must match | scripts/version-check v0.1.0 and v0.2.0 | 0.1.0 printed; v0.2.0 does not match Cargo.toml (0.1.0), exit 1
- PASS | Images pass the vulnerability gate | scripts/dev --net ./check image dist/image.tar in a Linux clone (the release job) | exit 0, no HIGH or CRITICAL, SBOM .artifacts/ebb5ccaf2be5....cdx.json
- PASS | Workflows pass their linters | actionlint; zizmor --offline --persona auditor | no findings from either
- PASS | R1 | Linux clone in the test VM (uid 501): the release image steps, then the CI e2e job in local mode | ./check image exit 0; SBOM, image context and build/ owned by the calling user and copied by it; All 15 checks passed, revision not dirty
