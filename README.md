# plexus

A Kubernetes CNI written in Rust.

plexus gives every pod an IP address, connects pods across nodes and, in later milestones,
moves the datapath into eBPF for network policy, service load balancing and flow visibility.
It is a portfolio project: built in public, tested on real multi-node clusters, and meant to
be read as well as run.

> **Status:** pod networking works. On a three-node cluster pods get addresses, reach each
> other on the same node and across nodes, use Services and DNS, and reach the outside world.
> eBPF flow visibility is the next milestone.

## How it works

```text
 pod netns                   node                                        other node
 eth0 10.244.1.5/32          plx3fa9c2e81d04 (veth, no address)
 default via 169.254.1.1 ──► 10.244.1.5/32 dev plx…         (pod route, plugin)
                             10.244.2.0/24 via 172.18.0.4    (node route, agent) ──► 172.18.0.4
                             nftables: masquerade pod traffic leaving 10.244.0.0/16
```

- **`plexus-cni`**, the plugin the container runtime runs for each pod: creates a veth
  pair, gives the pod side a /32 address and a link-local gateway whose neighbour entry is
  the host side's MAC, and routes the address into the host side. No bridge.
- **`plexus-agent`**, a DaemonSet: owns each node's pod addresses (kept on disk), answers the
  plugin over a unix socket, routes every other node's pod CIDR via that node, masquerades
  traffic leaving the cluster, and installs the plugin and its CNI configuration.
- **`plexus-api`**: the small JSON protocol between them.

Design and trade-offs:
[openspec/changes/archive/](openspec/changes/archive/).

## Try it

```sh
scripts/vm up           # test VM without host shares (Colima, 4 CPUs, 8 GiB)
scripts/e2e --fresh     # new 3-node kind cluster, build and install plexus, run every check
scripts/cluster kubectl get pods -A -o wide
```

`scripts/e2e` prints one `PASS` line per scenario, from "Pods on different nodes connect"
to "Pods wait for the agent".

## Roadmap

| Milestone | What it adds |
| --- | --- |
| Bootstrap (done) | Pinned dev container, strict checks, share-free test VM with a kind cluster |
| Pod networking (done) | CNI plugin and node agent: IPAM from each node's pod CIDR, routed veth pairs, routes between nodes, masquerade |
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

Nodes stay `NotReady` until a CNI is installed. `scripts/image TAG` builds the plexus image:
the binaries compile in the dev container (cached between builds) and only they are
packaged. Heavy steps check for free disk space first (`scripts/disk-check`), because
Colima's disks grow on demand and a full Mac disk breaks every VM.

## Verify

Every check runs inside the dev container (`runner=workspace` in `check`).

| When | Command |
| --- | --- |
| Formatting and lint during development | `scripts/dev ./check style` |
| Ordinary change | `scripts/dev ./check` |
| Dependencies, release age, manifest schemas and scanners | `scripts/dev --net ./check security` |
| Pod networking on a real cluster | `scripts/e2e` |
| A planned change before merging | `scripts/dev ./flow NAME ready REVIEWED_SHA` |

## License

Apache-2.0, see [LICENSE](LICENSE). eBPF programs, when they arrive, will be dual-licensed
MIT OR GPL-2.0 so the kernel accepts them.
