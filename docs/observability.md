# Observability

## Metrics

Every agent serves Prometheus metrics at `http://<node>:9965/metrics` and a health check at
`/healthz` (see `metrics.*` in [configuration.md](configuration.md)). Prometheus pulls: it
fetches `/metrics` on a schedule. The agent only keeps counters in memory and renders them
as text when asked.

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `plexus_build_info` | gauge | `version` | Always 1; the running version. |
| `plexus_agent_requests_total` | counter | `op`, `result` | Requests on the agent's socket: `op` is `allocate`, `release`, `lookup`, `status`, `gc` or `attach` from the plugin, `inventory` or `observe` from the CLI; `result` is `ok`, `exhausted`, `invalid`, `internal` or `unavailable`. |
| `plexus_agent_request_duration_seconds` | histogram | `op` | Time to answer plugin requests. |
| `plexus_ipam_capacity_addresses` | gauge | | Addresses the node's pod CIDR can hand out. |
| `plexus_ipam_allocated_addresses` | gauge | | Addresses held by pods. |
| `plexus_node_routes` | gauge | | Routes to other nodes' pod CIDRs. |
| `plexus_route_syncs_total` | counter | `result` | Route syncs, `ok` or `error`. |
| `plexus_masquerade_syncs_total` | counter | `result` | Masquerade rule syncs, `ok` or `error`. |
| `plexus_flow_observer_up` | gauge | | 1 while the flow observer runs; 0 when it is off or could not load. |
| `plexus_flow_interfaces` | gauge | | Pod interfaces the flow observer is attached to. |
| `plexus_flow_events_total` | counter | | Flow events read from the kernel. |
| `plexus_flow_events_lost_total` | counter | | Flow events the kernel dropped because the ring buffer was full, read every second. |

### Scraping

With the Prometheus Operator (kube-prometheus-stack), set
`metrics.serviceMonitor.enabled=true` and the label your Prometheus selects ServiceMonitors
by. Without it, scrape the headless Service `plexus-agent-metrics` in `kube-system`:

```yaml
scrape_configs:
  - job_name: plexus
    kubernetes_sd_configs: [{role: endpoints, namespaces: {names: [kube-system]}}]
    relabel_configs:
      - source_labels: [__meta_kubernetes_service_name]
        regex: plexus-agent-metrics
        action: keep
```

### Useful queries

```promql
# Address pool usage per node; alert above 0.9
plexus_ipam_allocated_addresses / plexus_ipam_capacity_addresses
# Pods that could not get an address
sum(rate(plexus_agent_requests_total{op="allocate", result!="ok"}[5m]))
# 99th percentile time to wire a pod's address
histogram_quantile(0.99, sum by (le) (rate(plexus_agent_request_duration_seconds_bucket{op="allocate"}[5m])))
# Agents failing to sync routes
sum by (instance) (rate(plexus_route_syncs_total{result="error"}[5m])) > 0
# Nodes whose flow observer is not running
plexus_flow_observer_up == 0
```

## Logs

```sh
kubectl -n kube-system logs ds/plexus-agent
```

Each allocation and release is logged with the pod's namespace, name and container.
`logging.format=json` writes one JSON object per line for log pipelines. `logging.level`
takes a level or per-module filters (`plexus_agent=debug,info`).

The plugin logs nothing: its errors reach the runtime and show up in the pod's events
(`kubectl describe pod`), with a CNI error code.

## Flows

Every agent attaches two small eBPF programs to the host side of each pod's veth: one sees the
packets the pod sends, the other the packets it receives. They keep a table of flows in the
kernel and report:

- a flow's first packet in each direction, and the first after 30 seconds of silence,
- each TCP SYN, FIN or RST the flow has not reported yet, with its packets and bytes so far.

They read headers only, up to the ports and TCP flags, never payloads, and never change or
drop a packet. They read untagged Ethernet frames carrying IPv4: a frame that still carries an
802.1Q or 802.1ad VLAN tag at the pod interface is not observed (plexus never tags pod
traffic), and neither is a TCP segment whose header claims fewer than 20 bytes, which the
receiving kernel drops. The agent keeps the node's last 1,024 flows in memory and names the
addresses of its own pods. [`plexus observe`](cli.md#flows) reads them from every node:

```console
$ plexus observe plexus-e2e --port 8080
TIME (UTC)    NODE            DIRECTION  SOURCE                      DESTINATION                PROTO  EVENT
14:02:11.084  plexus-worker   egress     plexus-e2e/client-a:40312   plexus-e2e/server-b:8080   TCP    SYN
14:02:11.085  plexus-worker2  ingress    plexus-e2e/client-a:40312   plexus-e2e/server-b:8080   TCP    SYN
14:02:11.085  plexus-worker2  egress     plexus-e2e/server-b:8080    plexus-e2e/client-a:40312  TCP    SYN,ACK
14:02:11.086  plexus-worker   egress     plexus-e2e/client-a:40312   plexus-e2e/server-b:8080   TCP    FIN,ACK (5 packets, 412 bytes)
```

`DIRECTION` is seen from the pod whose interface the packet crossed, so a connection between
two pods appears on both nodes: as egress where it leaves the client and as ingress where it
reaches the server. Packets are counted as the kernel handles them, so a segmentation-offloaded
batch counts once, and bytes include the Ethernet header. Times are when the agent read the
event, within milliseconds of the packet.

What it does not show yet: traffic of host-network pods, IPv6, and verdicts other than
forwarded (they come with NetworkPolicy). Flows live in memory, so an agent restart starts
with none, and the next packets of existing connections show up as new flows.

When events arrive faster than the agent reads them, the ring buffer fills and the kernel
drops the excess. The agent reads that count every second and adds it to
`plexus_flow_events_lost_total` within 2 seconds. It logs `the flow ring buffer was full` at
the first loss, then at most every 30 seconds with the count since the last warning. A
follower that cannot take a line for 10 seconds, such as a suspended
`plexus observe --follow`, loses its stream so it cannot hold the agent.

The observer needs Linux 6.6 or later and the agent's `BPF` capability. When it is off
(`flows.enabled=false`) or cannot load, pods are unaffected, `plexus_flow_observer_up` is 0
and `plexus observe` names the reason for that node.
