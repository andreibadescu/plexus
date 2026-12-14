# Design: bootstrap

## Development container

`scripts/dev` runs any command in an image built from `tools/dev/Dockerfile`: Rust 1.100.1
on Debian trixie by digest, Debian packages from a dated snapshot and every other tool
downloaded at a pinned version and checked against its published SHA-256. Node tools
install from a lockfile with scripts disabled. The image tag is a hash of its inputs, so
changing a pin rebuilds it.

The container runs as a non-root user with all capabilities dropped. The checkout is
mounted writable and its `.git` read-only, as the starter recommends for live editing;
cargo caches and build output live in named volumes. It has no network unless `--net` is
given, which only downloads use (`cargo fetch`, advisory and vulnerability databases).

## Test VM and cluster

A CNI needs privileged containers and kernel networking, so tests run in a separate Colima
VM, `plexus` (4 CPUs, 8 GiB), created with no mounts, no agent forwarding, no port
forwarding and without becoming the active Docker context. `scripts/vm` refuses to use it
if a host share appears. Colima still writes an SSH entry for it in `~/.colima/ssh_config`;
that only lets the Mac reach the VM, not the reverse.

kind and kubectl are installed inside the VM at pinned versions with checked SHA-256. The
cluster (one control plane, two workers, pod subnet 10.244.0.0/16) disables kind's CNI,
so nodes stay `NotReady` until plexus is installed. Image archives go in over the VM's
SSH stdin with the SHA-256 from the build record checked on both sides.

## Choices

- **Release age:** cargo has no stable release-age setting, so `scripts/crate-age` checks
  Cargo.lock against crates.io publish dates in `./check security`.
- **Tools for the agent:** RTK is in the image. Tokrim's releases are all younger than
  7 days, so it is left out until one qualifies.
- **CNI versions:** plexus speaks CNI 1.0.0 and 1.1.0, what containerd 2.x in kind uses.
