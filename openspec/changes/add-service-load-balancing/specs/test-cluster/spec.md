# Test cluster

## MODIFIED Requirements

### Requirement: Cluster without a CNI

`scripts/cluster up` SHALL create a kind cluster of one control plane and two workers with
no CNI and no kube-proxy, and SHALL leave an existing cluster untouched.

#### Scenario: Nodes wait for a CNI

- **WHEN** `scripts/cluster up` creates the cluster
- **THEN** three nodes exist, each `NotReady` because no CNI is initialised, each with a pod
  CIDR, and no kube-proxy runs

#### Scenario: Repeating up is harmless

- **WHEN** `scripts/cluster up` runs while the cluster exists
- **THEN** it reports that the cluster exists and changes nothing
