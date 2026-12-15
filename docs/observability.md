# Observability

## Metrics

Every agent serves Prometheus metrics at `http://<node>:9965/metrics` and a health check at
`/healthz` (see `metrics.*` in [configuration.md](configuration.md)). Prometheus pulls: it
fetches `/metrics` on a schedule. The agent only keeps counters in memory and renders them
as text when asked.

| Metric | Type | Labels | Meaning |
| --- | --- | --- | --- |
| `plexus_build_info` | gauge | `version` | Always 1; the running version. |
| `plexus_agent_requests_total` | counter | `op`, `result` | Plugin requests: `op` is `allocate`, `release`, `lookup`, `status` or `gc`; `result` is `ok`, `exhausted`, `invalid` or `internal`. |
| `plexus_agent_request_duration_seconds` | histogram | `op` | Time to answer plugin requests. |
| `plexus_ipam_capacity_addresses` | gauge | | Addresses the node's pod CIDR can hand out. |
| `plexus_ipam_allocated_addresses` | gauge | | Addresses held by pods. |
| `plexus_node_routes` | gauge | | Routes to other nodes' pod CIDRs. |
| `plexus_route_syncs_total` | counter | `result` | Route syncs, `ok` or `error`. |
| `plexus_masquerade_syncs_total` | counter | `result` | Masquerade rule syncs, `ok` or `error`. |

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

A flow observer, with eBPF programs on each pod's interface and a `plexus observe` command
that shows the connections pods make, is the next milestone.
