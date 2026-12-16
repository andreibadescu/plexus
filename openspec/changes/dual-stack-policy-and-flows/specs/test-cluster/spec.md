# test-cluster delta

## MODIFIED Requirements

### Requirement: Dual-stack test cluster

`scripts/e2e` SHALL also run dual-stack checks in a second kind cluster, `plexus-dual`, of
one control plane and one worker, dual stack with kube-proxy and network policy on, created
after the main checks pass and deleted after its own, leaving the main cluster in place.

#### Scenario: The dual-stack checks run in their own cluster

- **WHEN** `scripts/e2e --fresh` runs
- **THEN** after the main checks it creates `plexus-dual` with an IPv4 and an IPv6 pod CIDR
  per node, runs the dual-stack checks with network policy on, deletes it, and the main
  cluster still exists
