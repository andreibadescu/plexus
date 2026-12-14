# The plexus CLI

`plexus` shows what every node's agent knows: readiness, version, pod CIDR, address pool usage,
the pods' addresses and the routes between nodes.

## Install

```sh
os=$(uname -s | tr '[:upper:]' '[:lower:]'); arch=$(uname -m | sed 's/x86_64/amd64/; s/aarch64/arm64/')
curl -fsSLo plexus "https://github.com/andreibadescu/plexus/releases/latest/download/plexus-$os-$arch"
chmod +x plexus && sudo mv plexus /usr/local/bin/
```

Builds exist for Linux and macOS, amd64 and arm64. Each has a cosign bundle next to it:

```sh
cosign verify-blob plexus-linux-amd64 --bundle plexus-linux-amd64.sigstore.json \
  --certificate-identity-regexp '^https://github.com/andreibadescu/plexus/\.github/workflows/release\.yml@refs/tags/v' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com
```

As a kubectl plugin: `ln -s "$(command -v plexus)" /usr/local/bin/kubectl-plexus`, then
`kubectl plexus status`.

## Commands

```console
$ plexus status
NODE                  AGENT  VERSION  POD CIDR       ADDRESSES  ROUTES  LAST SYNC
plexus-control-plane  ready  0.2.0    10.244.0.0/24  3/253      2       ok, 12s ago
plexus-worker         ready  0.2.0    10.244.1.0/24  2/253      2       ok, 12s ago
plexus-worker2        ready  0.2.0    10.244.2.0/24  1/253      2       ok, 12s ago

$ plexus endpoints kube-system
NAMESPACE    POD                       IP          NODE                  INTERFACE
kube-system  coredns-559f6c778d-6k8g6  10.244.0.2  plexus-control-plane  plxc1b2e32f4fb8

$ plexus routes
NODE                  DESTINATION    VIA
plexus-control-plane  10.244.1.0/24  172.18.0.4
```

| Command | Shows |
| --- | --- |
| `plexus status` | Every node's agent. Exits 1 if any node has no ready agent or its routes haven't synced successfully, so scripts and CI can use it. |
| `plexus endpoints [NAMESPACE]` | Pods with their address, node and the host side of their veth (`ip link show <interface>` on the node). |
| `plexus routes` | The routes each node keeps to the other nodes' pod CIDRs. |
| `plexus version` | The CLI's version and every agent's (`--client` for the CLI's only). |

Every command takes `-o json`, `--context` (a kubeconfig context) and `--namespace` (where
plexus is installed, default `kube-system`, or `PLEXUS_NAMESPACE`).

## How it works and what it needs

The CLI uses your kubeconfig, like kubectl. It lists nodes and the agent pods, then runs
`plexus-agent inventory` inside each ready agent pod (as `kubectl exec` would). That command
asks the agent over its root-only socket, so the agents open no port for the CLI.

Permissions needed: `list` on nodes, `list` on pods and `create` on `pods/exec` in the plexus
namespace. Cluster administrators have them.
