# Bootstrap plexus

## Why

plexus is a Kubernetes CNI written in Rust, built in public to show
cloud-native networking and DevOps work. Before any networking code, the project needs a
place to build and check Rust safely and a real multi-node cluster to test a CNI against.

## What changes

- A pinned development container (`scripts/dev`) with the Rust toolchain and every check:
  rustfmt, clippy (pedantic, warnings are errors), cargo-deny, shellcheck, hadolint,
  markdownlint, OpenSpec and Trivy, wired into the starter's `quality` and `./check`.
- A release-age gate: every locked crate is at least 7 days old (`scripts/crate-age`).
- A disposable test VM without host shares (`scripts/vm`) running a three-node kind cluster
  with no CNI (`scripts/cluster`), and checked image loading into it.
- A Cargo workspace with the first crate, `plexus-cni`, answering the CNI `VERSION` command.

## Who benefits

The owner and anyone reading the repository: one command checks everything, and the
cluster harness is what later changes test pod networking on.

## Out of scope

Pod networking (ADD, DEL, CHECK), the node agent, container images of plexus, CI and
releases. They follow in later changes.
