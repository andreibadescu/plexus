<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: add the plexus CLI

## 1. Agent

- [x] 1.1 `plexus-api`: `Lease`, `NodeRoute`, `RouteSync`, `Inventory`, `Request::Inventory`; interface names moved from the plugin
- [x] 1.2 Agent answers `inventory` from the pool and the route snapshot the main loop updates; `plexus-agent inventory` prints it

## 2. CLI

- [x] 2.1 `plexus-cli` (binary `plexus`): status, endpoints, routes, version; table and JSON; `--context`, `--namespace`
- [x] 2.2 Pure views with unit tests; gathering through the Kubernetes exec API
- [x] 2.3 From the review's risks: prefer the ready agent pod when a node has two, a 20 s limit per agent, a node counts as served only after a successful route sync, docs on 0.2.0

## 3. Distribution and docs

- [x] 3.1 `scripts/image` builds the Linux CLI; release workflow builds macOS CLIs and signs every binary; version 0.2.0
- [x] 3.2 E2E checks for the CLI; docs/cli.md, README, installation and troubleshooting

## Evidence

- PASS | The CLI reports every node | scripts/e2e --fresh after 2.3 | plexus status: 3 nodes ready, pod CIDRs match, 2 routes each, exit 0
- PASS | The CLI reports missing agents | scripts/e2e --fresh (agents removed) | plexus status exits 1 and shows every agent as missing
- PASS | The CLI lists endpoints | scripts/e2e --fresh | server-a at 10.244.2.2 on plexus-worker through plxa8097768ed2b, which exists on the node
- PASS | The CLI lists routes | scripts/e2e --fresh | 6 routes; plexus-worker reaches 10.244.1.0/24 via 172.18.0.2
- PASS | The endpoint filter is not the install namespace | cargo test: endpoint_filter_does_not_clash_with_the_install_namespace | filter web, agents in plexus; default kube-system
- PASS | The inventory reports leases, routes and settings | cargo test: inventory_reports_leases_routes_and_settings | one lease, one route with sync ok at 7, capacity 253, masquerade on
- PASS | The release workflow builds and signs the CLI | actionlint; zizmor --persona auditor; shellcheck scripts/release | no findings; publish signs each plexus-* with cosign sign-blob and attaches it
