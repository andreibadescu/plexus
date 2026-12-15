# Troubleshooting

Start with `plexus status` ([CLI](cli.md)): it shows every node's agent, its address pool and
route sync, and exits 1 when a node is not fully served.

## Nodes stay NotReady

`kubectl describe node <node>` shows the runtime's reason.

- **`cni plugin not initialized`**: no agent has written its configuration on that node yet.
  Check `kubectl -n kube-system get pods -o wide -l app.kubernetes.io/name=plexus-agent` and
  the agent's logs. An agent waiting with `waiting for the node's pod CIDR` means the
  controller manager allocates no pod CIDRs (`--allocate-node-cidrs`).
- **`the plexus agent is not available`**: the configuration exists, but the agent is not
  running or not answering on its socket.

## Pods stay in ContainerCreating

`kubectl describe pod <pod>` shows the plugin's error with its CNI code:

| Code | Meaning | What to check |
| --- | --- | --- |
| 11 | The agent is not running on the node | The agent's pod and logs on that node |
| 50 | STATUS: the agent is not available | Same as 11 |
| 100 | No address left in the node's pod CIDR | `plexus_ipam_allocated_addresses`; a bigger node CIDR (`--node-cidr-mask-size`) |
| 101 | Creating or removing interfaces or routes failed | The details in the event; the node's kernel log |
| 102 | The agent refused the request or failed to save its state | The agent's logs; disk space on the node |
| 1, 4, 6, 7 | Version, environment or configuration problems | The CNI configuration in `/etc/cni/net.d` |

## Pods can't reach pods on other nodes

On a node (with kind: `docker exec <node> ...`):

```sh
ip route show proto 112   # one route per other node's pod CIDR, plus unreachable for its own
ip route show proto 113   # one /32 per local pod
```

Missing routes mean the agent can't see the other nodes' pod CIDRs or addresses, or fails to
sync (`plexus_route_syncs_total{result="error"}`). If the routes exist, check that the nodes
can reach each other directly: native routing needs one L2 network.

## Pods can't reach the outside

```sh
nft list table ip plexus  # the masquerade rule for traffic leaving the cluster CIDR
```

The rule's CIDR must contain every pod address. If `clusterCIDR` is wrong, pod traffic to
other nodes gets masqueraded, or traffic to the outside doesn't.

## `plexus observe` shows no flows for a node

`plexus observe` names each node it could not read. "The flow observer is unavailable" carries
the reason, also in the agent's log (`flow observer unavailable`):

- **Linux older than 6.6**: the observer attaches through TCX links, which need 6.6.
- **`Operation not permitted`**: the agent lacks the `BPF` capability, for example because a
  policy removed it.
- **A verifier error**: the kernel rejected the programs; please report it with the kernel
  version.

`plexus_flow_interfaces` should equal the number of `plx…` interfaces on the node. Pod
networking never depends on the observer.

`plexus observe --follow` printing `the agent ended the stream` for a node after the CLI was
suspended or stuck: the agent ends a stream whose client takes no data for 10 seconds, and
logs `the flow client took no data`. Start the command again. Flows missing under load show
up in `plexus_flow_events_lost_total`, and a frame with a VLAN tag is never observed.

## Inspecting a node

```sh
cat /var/lib/plexus/ipam.json          # addresses held, by container and pod
ls -l /opt/cni/bin/plexus /etc/cni/net.d/05-plexus.conflist
ip -d link show type veth              # one plx… interface per pod
curl -s localhost:9965/metrics         # the agent's metrics
```
