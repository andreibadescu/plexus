# test-cluster Specification

## Purpose

The disposable, share-free VM and the multi-node kind cluster that plexus is tested on, and
how images get into it.

## Requirements

### Requirement: Share-free test VM

Privileged tests SHALL run in the `plexus` Colima VM, which has no host shares and is never
the active Docker context.

#### Scenario: The VM sees no host files

- **WHEN** `scripts/vm up` has run
- **THEN** the VM has no virtiofs, 9p or sshfs mounts and no `/Users` directory

#### Scenario: The Docker context is unchanged

- **WHEN** `scripts/vm up` has run
- **THEN** `docker context show` on the Mac still names the default `colima` context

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

### Requirement: Checked image loading

`scripts/cluster load` SHALL load an image archive into every node only if its SHA-256
matches the expected value.

#### Scenario: A matching archive loads

- **WHEN** an archive is loaded with its SHA-256
- **THEN** every node lists the image and no copy remains in the VM's `/tmp`

#### Scenario: A mismatched archive is refused

- **WHEN** an archive is loaded with a different SHA-256
- **THEN** nothing is copied into the VM and the command exits non-zero

### Requirement: End-to-end test

`scripts/e2e` SHALL build the image from tracked files, load it through the checked path,
install plexus and check pod networking inside the test VM.

#### Scenario: The e2e test passes on a fresh cluster

- **WHEN** `scripts/e2e --fresh` runs
- **THEN** every check passes and it exits 0

#### Scenario: The e2e test can be repeated

- **WHEN** `scripts/e2e` runs again on the same cluster
- **THEN** every check passes and it exits 0

### Requirement: Dual-stack test cluster

`scripts/e2e` SHALL also run dual-stack checks in a second kind cluster, `plexus-dual`, of
one control plane and one worker, dual stack with kube-proxy and network policy on, created
after the main checks pass and deleted after its own, leaving the main cluster in place.

#### Scenario: The dual-stack checks run in their own cluster

- **WHEN** `scripts/e2e --fresh` runs
- **THEN** after the main checks it creates `plexus-dual` with an IPv4 and an IPv6 pod CIDR
  per node, runs the dual-stack checks with network policy on, deletes it, and the main
  cluster still exists
