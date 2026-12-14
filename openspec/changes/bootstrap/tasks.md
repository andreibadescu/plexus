<!-- markdownlint-disable-file MD013 -- ./flow reads every task and evidence row as one line. -->
# Tasks: bootstrap

## 1. Development environment

- [x] 1.1 Dev image `tools/dev/Dockerfile`: Rust 1.100.1 by digest, snapshot Debian packages, checksummed tools, Node tools from a lockfile
- [x] 1.2 `scripts/dev`: non-root, no capabilities, read-only `.git`, named cache volumes, network only with `--net`
- [x] 1.3 `quality`: rustfmt, clippy pedantic, cargo-deny, shellcheck, hadolint, markdownlint, build and tests
- [x] 1.4 `scripts/crate-age` and the security mode of `quality`
- [x] 1.5 Cargo workspace, toolchain file, lints, `deny.toml`, Apache-2.0 licence

## 2. Test VM and cluster

- [x] 2.1 `scripts/vm`: share-free Colima VM, isolation check, pinned kind and kubectl
- [x] 2.2 `scripts/cluster` and `tests/kind/cluster.yaml`: three nodes without a CNI
- [x] 2.3 `scripts/cluster load` with the expected SHA-256 checked on the Mac and in the VM

## 3. CNI plugin

- [x] 3.1 `plexus-cni` VERSION command and CNI error output, unit and binary tests

## 4. Docs

- [x] 4.1 README (goal, roadmap, commands, checks) and the project section of AGENTS.md

## Evidence

- PASS | Checks pass on a clean checkout | scripts/dev ./check | fmt, clippy, deny, shellcheck, hadolint, markdownlint, openspec and 7 tests pass, exit 0
- PASS | A lint failure fails the check | appended `fn  bad(){}` to main.rs, scripts/dev ./check style | rustfmt diff for main.rs, exit 1
- PASS | Git metadata is read-only | scripts/dev touch /workspace/.git/x | Read-only file system
- PASS | No network without --net | scripts/dev curl `https://crates.io` | Could not resolve host, exit 6
- PASS | Locked crates are old enough | scripts/dev --net scripts/crate-age | All 11 crates are at least 7 days old, exit 0
- PASS | A young crate is refused | MIN_AGE_DAYS=100000 scripts/crate-age | names each crate, exit 1
- PASS | The VM sees no host files | scripts/vm up, then findmnt in the VM | only the VM's own ext4, vfat and cidata mounts; no /Users
- PASS | The Docker context is unchanged | docker context show after scripts/vm up | colima
- PASS | Nodes wait for a CNI | scripts/cluster up, kubectl get nodes | 3 nodes NotReady (cni plugin not initialized), pod CIDRs 10.244.0.0/24, .1.0/24, .2.0/24
- PASS | Repeating up is harmless | scripts/cluster up a second time | Cluster plexus already exists, nodes unchanged
- PASS | A matching archive loads | scripts/cluster load busybox.tar with its sha256 | image listed by crictl on all 3 nodes, /tmp/plexus-image.tar absent
- PASS | A mismatched archive is refused | scripts/cluster load busybox.tar with sha256 of zeros | refused before copying, exit 1
- PASS | Supported versions reported | cargo test: version_command_reports_supported_versions | binary prints supportedVersions ["1.0.0","1.1.0"], exit 0
- PASS | Unsupported version refused | cargo test: version_rejects_unknown_version | CNI error code 1
- PASS | Missing command | cargo test: missing_command_prints_cni_error | CNI error code 4 on stdout, non-zero exit
