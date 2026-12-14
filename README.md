# plexus

A Kubernetes CNI written in Rust.

plexus gives every pod an IP address, connects pods across nodes and, in later milestones,
moves the datapath into eBPF for network policy, service load balancing and flow visibility.
It is a portfolio project: built in public, tested on real multi-node clusters, and meant to
be read as well as run.

> **Status:** bootstrap. The development environment, checks and test cluster work; the
> plugin answers the CNI `VERSION` command. Pod networking is the next milestone.

## Roadmap

| Milestone | What it adds |
| --- | --- |
| Bootstrap | Pinned dev container, strict checks, share-free test VM with a kind cluster |
| Pod networking | CNI plugin and node agent: IPAM from each node's pod CIDR, routed veth pairs, routes between nodes, masquerade |
| Flow visibility | eBPF programs on each pod's interface report flows to the agent and a small CLI |
| Network policy | Kubernetes NetworkPolicy enforced in eBPF by pod identity |
| kube-proxy replacement | Services load-balanced in eBPF at connect time, NodePort |
| Overlay and encryption | VXLAN or Geneve tunnels between nodes, WireGuard |
| BGP | Pod CIDRs announced to routers |

Plans live in [`openspec/`](openspec/): each milestone is one change with a proposal,
specs with scenarios, tasks and the evidence that each scenario passed.

## Develop

Nothing is installed on the Mac beyond Git and Colima with the Docker CLI. Everything runs
in containers or in the test VM.

```sh
scripts/dev --net cargo fetch --locked   # download crates (the only step with network)
scripts/dev ./check                      # format, lint, build, test, plan validation
scripts/dev cargo test -p plexus-cni     # a focused test
scripts/dev                              # a shell in the dev container
```

`scripts/dev` builds the image from `tools/dev/` the first time (pinned by digest and
checksum) and runs as a non-root user with no network unless `--net` is given. The checkout
is writable, its `.git` read-only.

### Test cluster

A CNI needs privileged containers, so clusters run in a separate Colima VM, `plexus`
(4 CPUs, 8 GiB), with no folders shared from the Mac.

```sh
scripts/vm up                                  # create or start the VM, install kind and kubectl
scripts/cluster up                             # three-node kind cluster without a CNI
scripts/cluster kubectl get nodes              # kubectl inside the VM
scripts/cluster load IMAGE.tar SHA256          # load an image archive into every node
scripts/cluster down && scripts/vm down        # stop
```

Nodes stay `NotReady` until a CNI is installed. `docker save` multi-platform images with
`--platform linux/arm64` (or the VM's architecture) before loading them.

## Verify

Every check runs inside the dev container (`runner=workspace` in `check`).

| When | Command |
| --- | --- |
| Formatting and lint during development | `scripts/dev ./check style` |
| Ordinary change | `scripts/dev ./check` |
| Dependencies, release age and scanners | `scripts/dev --net ./check security` |
| A planned change before merging | `scripts/dev ./flow NAME ready REVIEWED_SHA` |

## License

Apache-2.0, see [LICENSE](LICENSE). eBPF programs, when they arrive, will be dual-licensed
MIT OR GPL-2.0 so the kernel accepts them.
