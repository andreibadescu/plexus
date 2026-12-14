# Design: add the plexus CLI

## Reaching the agents

Three options were considered:

- **An HTTP API on the metrics port.** Every pod on the cluster could read pod names and
  addresses from any node, because agents use the host network.
- **Port-forwarding.** This needs a listening port anyway.
- **Running a command in the agent pod.** Chosen.

The CLI lists the agent pods and runs `plexus-agent inventory` in each ready one through the
Kubernetes exec API (kube's `ws` feature). That command reads the root-only unix socket. Access
is governed by the user's RBAC (`pods/exec` in the plexus namespace), the same permission that
lets them inspect the agent anyway, and the agents open no new port.

## The inventory

`Request::Inventory` is answered from the agent's state: the pool (leases, capacity) and a
snapshot of the routes the main loop last synced, with the time and result. It changes
nothing and takes the pool lock only to copy it.

## Output

Tables are aligned plain text, and `-o json` prints the same rows. Aggregation and rendering
are pure functions with unit tests. Only `gather.rs` talks to the cluster.

## Distribution

The Linux CLIs are static musl binaries built in the image jobs alongside the agent. The macOS
CLIs are built natively on a macOS runner, for Apple silicon and cross-compiled for Intel.
Each binary is signed with `cosign sign-blob` (a keyless bundle next to it) and listed in
`SHA256SUMS`.
