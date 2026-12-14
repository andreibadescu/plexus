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
no CNI, and SHALL leave an existing cluster untouched.

#### Scenario: Nodes wait for a CNI

- **WHEN** `scripts/cluster up` creates the cluster
- **THEN** three nodes exist, each `NotReady` because no CNI is initialised, each with a pod CIDR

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
