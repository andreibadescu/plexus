# Add the plexus CLI

## Why

Operators can see plexus only through kubectl, node shells and metrics. One command should
answer "is every node served, which address does that pod have, how do nodes reach each
other".

## What changes

- **`plexus`, a CLI** with `status`, `endpoints`, `routes` and `version`, table or JSON
  output. `status` exits 1 when a node has no ready agent or its route sync failed.
- **An agent inventory:** the agent answers a new read-only `inventory` request on its socket
  (pod CIDR, capacity, leases, routes, last route sync, settings). `plexus-agent inventory`
  prints it, and the CLI runs that command inside each agent pod through the Kubernetes API.
  The agents open no port for it.
- **Releases** ship the CLI for Linux and macOS (amd64, arm64), each signed with a cosign
  bundle. The version moves to 0.2.0.
- The interface naming moves to `plexus-api`, so the CLI shows each pod's host interface.

## Who benefits

Operators and readers trying plexus: `plexus status` after the install shows that it works.

## Out of scope

Flows (`plexus observe`) arrive with the flow observer. No write commands.
